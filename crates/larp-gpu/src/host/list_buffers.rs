//! Buffers returned by a command list once all its submissions have completed.
//! Keep the most common sizes available across lists and let idle buffers go
//! so a busy area does not permanently raise the renderer's VRAM usage.

use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const MIB: u64 = 1 << 20;
const CARD_CONSTANTS_LIMIT: Limits = Limits {
    bytes: 32 * MIB,
    entries: 32,
};
const INDIRECT_LIMIT: Limits = Limits {
    bytes: 32 * MIB,
    entries: 64,
};
const IDLE_MS: u64 = 8_000;
const INDIRECT_MIN: u64 = 64 << 10;

#[derive(Clone, Copy)]
struct Limits {
    bytes: u64,
    entries: usize,
}

struct Buffer<T> {
    resource: T,
    capacity: u64,
    returned_at: u64,
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Stats {
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) rejected: u64,
    pub(super) expired: u64,
    pub(super) bytes: u64,
}

struct Spares<T> {
    limits: Limits,
    buffers: Vec<Buffer<T>>,
    stats: Stats,
}

impl<T> Spares<T> {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            buffers: Vec::new(),
            stats: Stats::default(),
        }
    }

    fn take(&mut self, needed: u64, extra: u64, now: u64) -> Option<(T, u64)> {
        let upper = needed.saturating_add(extra);
        let best = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, buffer)| {
                (needed..=upper).contains(&buffer.capacity)
                    && now.saturating_sub(buffer.returned_at) < IDLE_MS
            })
            .min_by_key(|(_, buffer)| (buffer.capacity, std::cmp::Reverse(buffer.returned_at)))
            .map(|(index, _)| index);
        let Some(best) = best else {
            self.stats.misses += 1;
            return None;
        };
        let spare = self.buffers.swap_remove(best);
        self.stats.hits += 1;
        self.stats.bytes -= spare.capacity;
        Some((spare.resource, spare.capacity))
    }

    /// Pass rejected resources back so their destructors run without the lock.
    fn give(&mut self, resource: T, capacity: u64, now: u64) -> Option<T> {
        if capacity == 0
            || self.buffers.len() >= self.limits.entries
            || capacity > self.limits.bytes - self.stats.bytes
        {
            self.stats.rejected += 1;
            return Some(resource);
        }
        self.buffers.push(Buffer {
            resource,
            capacity,
            returned_at: now,
        });
        self.stats.bytes += capacity;
        None
    }

    fn expire(&mut self, now: u64, released: &mut Vec<T>) {
        let mut index = 0;
        while index < self.buffers.len() {
            if now.saturating_sub(self.buffers[index].returned_at) < IDLE_MS {
                index += 1;
                continue;
            }
            let old = self.buffers.swap_remove(index);
            self.stats.bytes -= old.capacity;
            self.stats.expired += 1;
            released.push(old.resource);
        }
    }
}

pub(super) struct ListBuffers {
    constants: Mutex<Spares<ID3D12Resource>>,
    indirect: Mutex<Spares<ID3D12Resource>>,
}

impl Default for ListBuffers {
    fn default() -> Self {
        Self {
            constants: Mutex::new(Spares::new(CARD_CONSTANTS_LIMIT)),
            indirect: Mutex::new(Spares::new(INDIRECT_LIMIT)),
        }
    }
}

impl ListBuffers {
    pub(super) const CONSTANT_BYTES: u64 = MIB;

    pub(super) fn constants(&self) -> Option<ID3D12Resource> {
        let mut pool = self.constants.lock().unwrap_or_else(|e| e.into_inner());
        pool.take(Self::CONSTANT_BYTES, 0, super::now_ms())
            .map(|(resource, _)| resource)
    }

    pub(super) fn indirect(&self, size: u64) -> Option<(ID3D12Resource, u64)> {
        let mut pool = self.indirect.lock().unwrap_or_else(|e| e.into_inner());
        pool.take(size, size, super::now_ms())
    }

    /// Available for transfer only after the owning list's last GPU fence.
    pub(super) fn return_constants(&self, resource: ID3D12Resource) {
        let leftover = self
            .constants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .give(resource, Self::CONSTANT_BYTES, super::now_ms());
        drop(leftover);
    }

    /// Same fence requirement as `return_constants`. The two pools don't
    /// exchange resources because their creation paths have different heaps.
    pub(super) fn return_indirect(&self, resource: ID3D12Resource, capacity: u64) {
        let leftover = self
            .indirect
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .give(resource, capacity, super::now_ms());
        drop(leftover);
    }

    pub(super) fn trim(&self, now: u64) {
        let mut released = Vec::new();
        self.constants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expire(now, &mut released);
        self.indirect
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expire(now, &mut released);
    }

    pub(super) fn stats(&self) -> (Stats, Stats) {
        let constants = self
            .constants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats;
        let indirect = self
            .indirect
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats;
        (constants, indirect)
    }
}

pub(super) fn indirect_capacity(needed: u64) -> Option<u64> {
    // Power-of-two sizes keep the common requests interchangeable. Large
    // one-off allocations round to heap alignment to limit VRAM overhead.
    if needed <= 4 * MIB {
        Some(needed.max(INDIRECT_MIN).next_power_of_two())
    } else {
        Some(needed.checked_add(INDIRECT_MIN - 1)? & !(INDIRECT_MIN - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{host, transition};
    use crate::hostmem::Pool;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    #[test]
    #[ignore = "requires a D3D12 GPU"]
    fn reuses_indirect_buffer_across_completed_gpu_submissions() {
        let host = host().unwrap();
        let first_list = host.new_list().unwrap();
        let first = first_list.indirect_scratch(64 << 10).unwrap();
        let (upload, data) = host.upload_buffer(Pool::Bind, 256).unwrap();
        let readback = host.read_back_buffer(Pool::Bind, 256).unwrap();
        let queue = &host.queues[crate::queues::GRAPHICS];
        let gate: ID3D12Fence =
            unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        let done: ID3D12Fence =
            unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        let event = unsafe { CreateEventW(None, false, false, None) }.unwrap();
        // The buffers stay live until their submitted copies complete. The
        // second list copies different data through the exact same resource.
        let submit = |list: &crate::host::HostList, buffer: &ID3D12Resource, value: u8, at: u64| unsafe {
            data.write(value);
            list.list.CopyBufferRegion(buffer, 0, &upload, 0, 1);
            list.list.ResourceBarrier(&[transition(
                buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.list.CopyBufferRegion(&readback, 0, buffer, 0, 1);
            list.list.ResourceBarrier(&[transition(
                buffer,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
            list.close();
            queue.ExecuteCommandLists(&[Some(list.list.cast::<ID3D12CommandList>().unwrap())]);
            queue.Signal(&done, at).unwrap();
        };
        let finish = |at| unsafe {
            done.SetEventOnCompletion(at, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 10_000), WAIT_OBJECT_0);
        };
        let read = || unsafe {
            let mut mapped = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: 1 };
            readback.Map(0, Some(&range), Some(&mut mapped)).unwrap();
            let byte = mapped.cast::<u8>().read();
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            byte
        };
        unsafe { queue.Wait(&gate, 1) }.unwrap();
        submit(&first_list, &first, 37, 1);
        let in_flight = unsafe { done.GetCompletedValue() } == 0;
        let unavailable_while_pending = host.list_buffers.indirect(64 << 10).is_none();
        unsafe { gate.Signal(1) }.unwrap();
        finish(1);
        assert!(in_flight && unavailable_while_pending);
        assert_eq!(read(), 37);
        first_list.release();

        let second_list = host.new_list().unwrap();
        let second = second_list.indirect_scratch(64 << 10).unwrap();
        assert_eq!(first.as_raw(), second.as_raw());
        submit(&second_list, &second, 113, 2);
        finish(2);
        assert_eq!(read(), 113);
        second_list.release();
        unsafe { CloseHandle(event) }.unwrap();
    }

    #[test]
    #[ignore = "requires a D3D12 GPU"]
    fn measures_card_buffer_allocation_and_reuse() {
        let host = host().unwrap();
        let pool = ListBuffers::default();
        let bytes = ListBuffers::CONSTANT_BYTES;
        pool.return_constants(host.uav_buffer(Pool::Bind, bytes).unwrap());
        let mut created = [0; 7];
        let mut reused = [0; 7];
        for index in 0..created.len() {
            let start = std::time::Instant::now();
            for _ in 0..100 {
                std::hint::black_box(host.uav_buffer(Pool::Bind, bytes).unwrap());
            }
            created[index] = start.elapsed().as_nanos() / 100;
            let start = std::time::Instant::now();
            for _ in 0..100 {
                pool.return_constants(pool.constants().unwrap());
            }
            reused[index] = start.elapsed().as_nanos() / 100;
        }
        created.sort_unstable();
        reused.sort_unstable();
        assert_eq!(pool.stats().0.hits, 700);
        println!(
            "card buffer median: allocation {} ns, reuse {} ns",
            created[3], reused[3]
        );
    }

    #[test]
    fn reuses_best_fit_and_counters_track_bytes() {
        let mut pool = Spares::new(Limits {
            bytes: 64,
            entries: 8,
        });
        assert_eq!(pool.give("large", 32, 10), None);
        assert_eq!(pool.give("older small", 16, 11), None);
        assert_eq!(pool.give("newer small", 16, 12), None);
        assert_eq!(pool.take(10, 10, 20), Some(("newer small", 16)));
        assert_eq!(pool.take(10, 10, 21), Some(("older small", 16)));
        assert_eq!(pool.take(10, 10, 22), None);
        assert_eq!(
            (pool.stats.hits, pool.stats.misses, pool.stats.bytes),
            (2, 1, 32)
        );
        assert_eq!(pool.take(32, 0, 23), Some(("large", 32)));
        assert_eq!(pool.stats.bytes, 0);
    }

    #[test]
    fn respects_resource_and_byte_limits() {
        let mut pool = Spares::new(Limits {
            bytes: 64,
            entries: 2,
        });
        assert_eq!(pool.give("oversized", 65, 0), Some("oversized"));
        assert_eq!(pool.give("first", 16, 1), None);
        assert_eq!(pool.give("second", 16, 2), None);
        assert_eq!(pool.give("third", 16, 3), Some("third"));
        assert_eq!(pool.take(16, 0, 4), Some(("second", 16)));
        assert_eq!(pool.give("over byte limit", 49, 5), Some("over byte limit"));
        assert_eq!(pool.stats.rejected, 3);
    }

    #[test]
    fn expiry_never_returns_a_stale_resource() {
        let mut pool = Spares::new(Limits {
            bytes: 64,
            entries: 4,
        });
        pool.give("old", 16, 20);
        pool.give("new", 16, 21);
        pool.give("newest", 16, 22);
        let mut released = Vec::new();
        pool.expire(IDLE_MS + 20, &mut released);
        assert_eq!(released, ["old"]);
        assert_eq!(pool.take(16, 0, IDLE_MS + 22), None);
        pool.expire(IDLE_MS + 22, &mut released);
        assert_eq!(pool.stats.bytes, 0);
        assert_eq!(pool.stats.expired, 3);
    }

    #[test]
    fn indirect_capacities_are_aligned_and_checked() {
        assert_eq!(indirect_capacity(0), Some(64 << 10));
        assert_eq!(indirect_capacity((64 << 10) + 1), Some(128 << 10));
        assert_eq!(indirect_capacity(4 * MIB), Some(4 * MIB));
        assert_eq!(indirect_capacity(4 * MIB + 1), Some(4 * MIB + (64 << 10)));
        assert_eq!(indirect_capacity(u64::MAX), None);
    }
}
