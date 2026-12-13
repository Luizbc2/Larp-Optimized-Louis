//! Streamed texture creation during reads (LARP AMD 9fc9808, LarpCity #3092/#5698).
//! A miss leaves the cell empty for the drain. Workers cannot allocate new heaps.
use super::{Hosted, Maker};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, Weak, mpsc};

const LIMIT: u64 = 32 << 20;
static RESERVED: AtomicU64 = AtomicU64::new(0);
static CREATED: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);
type Lane = OnceLock<Option<mpsc::SyncSender<Weak<Hosted>>>>;

fn reserve(total: &AtomicU64, size: u64) -> bool {
    size != 0
        && total
            .fetch_update(Relaxed, Relaxed, |cur| {
                cur.checked_add(size).filter(|&sum| sum <= LIMIT)
            })
            .is_ok()
}

fn worker(name: &str, limit: usize) -> Option<mpsc::SyncSender<Weak<Hosted>>> {
    let (tx, rx) = mpsc::sync_channel::<Weak<Hosted>>(limit);
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            crate::host::frame_thread();
            for item in rx {
                if let Some(h) = item.upgrade() {
                    h.try_ahead();
                }
            }
        })
        .ok()?;
    Some(tx)
}

impl Hosted {
    pub(crate) fn ahead(self: &Arc<Self>, burst: bool) {
        static ON: OnceLock<bool> = OnceLock::new();
        static NORMAL: Lane = OnceLock::new();
        static BURST: Lane = OnceLock::new();
        if self.made.get().is_some()
            || self.desc.Flags.0 != 0
            || !*ON.get_or_init(|| std::env::var_os("LARP_MIP_AHEAD").is_none_or(|v| v != "0"))
        {
            return;
        }
        let lane = if burst {
            BURST.get_or_init(|| worker("larp-mips-burst", 64))
        } else {
            NORMAL.get_or_init(|| worker("larp-mips-textures", 256))
        };
        if let Some(tx) = lane
            && tx.try_send(Arc::downgrade(self)).is_err()
        {
            FULL.fetch_add(1, Relaxed);
        }
    }

    fn try_ahead(&self) {
        if self.made.get().is_some() || crate::cardmem::severe_texture_pressure() {
            return;
        }
        let Some(host) = crate::host::host() else {
            return;
        };
        // Never call into the handle registry or hold a queue lock here.
        // On allocation failure get_or_try_init leaves demand creation possible.
        let result = self.made.get_or_try_init(|| {
            // SAFETY: this is exactly the host description used by placed_host_texture.
            let size = unsafe {
                host.device
                    .GetResourceAllocationInfo(0, &[self.desc])
                    .SizeInBytes
            };
            if !reserve(&RESERVED, size) {
                return Err(());
            }
            let Some(tex) = crate::texheap::existing_space(host, &self.desc) else {
                RESERVED.fetch_sub(size, Relaxed);
                return Err(());
            };
            crate::host::note_texture("placed texture", &tex);
            let value = self.account_texture(host, tex, Maker::Thread);
            self.ahead_bytes.store(size, Relaxed);
            CREATED.fetch_add(1, Relaxed);
            Ok(Some(value))
        });
        if result.is_err() {
            MISSED.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn claim_ahead(&self) {
        if self.ahead_bytes.load(Relaxed) != 0 {
            RESERVED.fetch_sub(self.ahead_bytes.swap(0, Relaxed), Relaxed);
        }
    }
}

pub(crate) fn report() {
    tracing::info!(
        ahead = CREATED.load(Relaxed),
        missed = MISSED.load(Relaxed),
        queue_full = FULL.load(Relaxed),
        pending_kib = RESERVED.load(Relaxed) >> 10,
        "mip placements before demand (since launch)"
    );
}

#[cfg(test)]
mod tests {
    use super::super::MIP_HANDLE;
    use super::*;
    #[test]
    fn outstanding_placements_are_bounded() {
        let n = AtomicU64::new(0);
        assert!(!reserve(&n, u64::MAX));
        assert!(!reserve(&n, 0));
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..64 {
                        reserve(&n, 1 << 20);
                    }
                });
            }
        });
        assert_eq!(n.load(Relaxed), LIMIT);
        assert!(!reserve(&n, 1));
    }

    #[test]
    #[ignore = "isolated D3D12 allocation, runs without the game"]
    fn mip_placement_overlap() {
        use std::time::{Duration, Instant};
        use windows::core::Interface;
        let host = crate::host::host().expect("D3D12");
        let make = || {
            let title = [3, 0, 0, 0, 128, 0, 128, 65537, 98, 1, 0, 0, 0, 0];
            Arc::new(Hosted::from_title(title, MIP_HANDLE).unwrap())
        };
        let first = make();
        first.try_ahead();
        assert!(
            first.made.get().is_none(),
            "empty pool cannot grow speculatively"
        );
        first.texture(Maker::Drain).expect("retry inline");
        let initial = crate::texheap::bytes().unwrap()[0];
        let mut times = [Vec::new(), Vec::new()];
        let mut costs = [Vec::new(), Vec::new()];
        let mut count = 0;
        for turn in 0..14 {
            for path in [turn % 2, 1 - turn % 2] {
                let set: Vec<_> = (0..128).map(|_| make()).collect();
                let queue = Instant::now();
                if path == 1 {
                    for h in &set {
                        h.ahead(false);
                    }
                }
                let enqueue = queue.elapsed().as_nanos();
                std::thread::sleep(Duration::from_millis(5));
                let before = crate::texheap::bytes().unwrap()[0];
                assert_eq!(initial, before);
                let ready = set.iter().filter(|h| h.made().is_some()).count();
                let t = Instant::now();
                for h in &set {
                    std::hint::black_box(h.texture(Maker::Drain).unwrap());
                }
                let elapsed = t.elapsed().as_nanos();
                for h in &set {
                    assert_eq!(
                        h.texture(Maker::Slot).unwrap().as_raw(),
                        h.made().unwrap().as_raw()
                    );
                }
                if turn >= 2 {
                    times[path].push(elapsed);
                    costs[path].push(enqueue);
                    count += ready;
                }
            }
        }
        assert!(count > 0);
        assert_eq!(RESERVED.load(Relaxed), 0);
        for v in times.iter_mut().chain(costs.iter_mut()) {
            v.sort_unstable();
        }
        println!(
            "128 BC7, 5 ms lead, 12 rounds, drain ns {} -> {}, enqueue ns {}, ready {count}/1536, heap bytes {initial}",
            times[0][6], times[1][6], costs[1][6]
        );
        // SAFETY: query only.
        unsafe { host.device.GetDeviceRemovedReason().unwrap() };
    }
}
