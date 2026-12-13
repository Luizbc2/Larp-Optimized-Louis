//! Plans a mip drain's copies while preserving their resource dependencies.

use super::{FastMap, transition};
use crate::mips::Op;
use crate::texevents::{Hosted, Maker};
use smallvec::SmallVec;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

#[derive(Clone, Copy)]
enum Command<'a> {
    Detile {
        into: usize,
        subresource: u32,
        prepared: &'a crate::detile_gpu::Prepared,
    },
    Upload {
        into: usize,
        buffer: &'a ID3D12Resource,
        copies: &'a [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    },
    Copy {
        from: usize,
        into: usize,
        subresources: &'a [(u32, u32)],
    },
}

type States = D3D12_RESOURCE_STATES;

impl Command<'_> {
    fn access(&self) -> [(usize, States); 2] {
        match *self {
            Self::Upload { into, .. } | Self::Detile { into, .. } => [
                (into, D3D12_RESOURCE_STATE_COPY_DEST),
                (into, D3D12_RESOURCE_STATE_COPY_DEST),
            ],
            Self::Copy { from, into, .. } => [
                (from, D3D12_RESOURCE_STATE_COPY_SOURCE),
                (into, D3D12_RESOURCE_STATE_COPY_DEST),
            ],
        }
    }
}

struct Image<'a> {
    rest: States,
    texture: &'a ID3D12Resource,
    access: Access,
}

/// The planned state and the last batch that uses the resource. A transition
/// can be moved to the start of a batch until it would precede an earlier copy
/// in that batch that used the resource in another state.
#[derive(Clone, Copy)]
struct Access {
    state: States,
    batch: Option<usize>,
}

impl Access {
    fn conflicts(self, state: States, batch: usize) -> bool {
        self.batch == Some(batch) && self.state != state
    }

    fn transition(&mut self, state: States) -> Option<States> {
        let before = std::mem::replace(&mut self.state, state);
        (before != state).then_some(before)
    }
}

pub(super) struct Prepared<'a> {
    images: SmallVec<[Image<'a>; 16]>,
    hosts: SmallVec<[&'a Hosted; 16]>,
    commands: SmallVec<[Command<'a>; 16]>,
}

#[derive(Default)]
pub(super) struct Recorded {
    barrier_calls: u64,
    unbatched_calls: u64,
    transitions: u64,
}

impl Prepared<'_> {
    fn find<'a>(
        images: &mut SmallVec<[Image<'a>; 16]>,
        hosts: &mut SmallVec<[&'a Hosted; 16]>,
        by_image: &mut FastMap<usize, Option<usize>>,
        hosted: &'a Arc<Hosted>,
    ) -> Option<usize> {
        let key = Arc::as_ptr(hosted) as usize;
        // Tiny drains can stay entirely on the stack. Once we switch to
        // the map, seed it with every previously resolved image.
        let small = images.len() < 8;
        if small {
            if let Some(index) = hosts.iter().position(|h| std::ptr::eq(*h, hosted.as_ref())) {
                return Some(index);
            }
        } else {
            if by_image.is_empty() {
                by_image.reserve(16);
                for (index, h) in hosts.iter().enumerate() {
                    by_image.insert(std::ptr::from_ref(*h) as usize, Some(index));
                }
            }
            if let Some(index) = by_image.get(&key) { return *index; }
        }
        let result = (|| {
            // A texture the host had no memory for has no copy or state.
            let texture = hosted.texture(Maker::Drain)?;
            let state = if hosted.ready() {
                hosted.rest()
            } else {
                D3D12_RESOURCE_STATE_COPY_DEST
            };
            let index = images.len();
            images.push(Image {
                rest: hosted.rest(),
                texture,
                access: Access { state, batch: None },
            });
            hosts.push(hosted);
            Some(index)
        })();
        if !small {
            by_image.insert(key, result);
        }
        result
    }
}

impl<'a> Prepared<'a> {
    pub(super) fn new(ops: &'a [Op]) -> Self {
        let mut images = SmallVec::new();
        let mut hosts = SmallVec::new();
        let mut commands = SmallVec::new();
        let mut by_image = FastMap::default();
        for op in ops {
            let mut find = |hosted| Self::find(&mut images, &mut hosts, &mut by_image, hosted);
            match op {
                Op::GpuUpload { into, subresource, prepared } => {
                    if let Some(into) = find(into) {
                        commands.push(Command::Detile { into, subresource: *subresource, prepared });
                    }
                }
                Op::Upload {
                    into,
                    buffer,
                    copies,
                } => {
                    if let Some(into) = find(into) {
                        commands.push(Command::Upload {
                            into,
                            buffer,
                            copies,
                        });
                    }
                }
                Op::Copy {
                    from,
                    into,
                    subresources,
                } => {
                    let source = find(from);
                    let destination = find(into);
                    if let (Some(from), Some(into)) = (source, destination) {
                        commands.push(Command::Copy {
                            from,
                            into,
                            subresources,
                        });
                    }
                }
                Op::Shows { hosted, .. } => {
                    let _ = find(hosted);
                }
            }
        }
        Self {
            images,
            hosts,
            commands,
        }
    }

    /// Reusing an already ready texture can publish a new handle without
    /// submitting an empty list or adding dependencies to the graphics queue.
    pub(super) fn needs_list(&self) -> bool {
        !self.commands.is_empty()
            || self
                .images
                .iter()
                .any(|image| image.access.state != image.rest)
    }

    /// Caller keeps the images and upload buffers alive through execution.
    pub(super) fn record(&mut self, list: &ID3D12GraphicsCommandList) -> Recorded {
        record(list, &mut self.images, &self.commands)
    }

    pub(super) fn drained(&self) {
        for hosted in &self.hosts {
            hosted.drained();
        }
    }
}

#[cfg(test)]
pub(crate) fn record_test_detile(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    prepared: &crate::detile_gpu::Prepared,
) {
    let mut images = [Image {
        texture,
        rest: D3D12_RESOURCE_STATE_COPY_SOURCE,
        access: Access { state: D3D12_RESOURCE_STATE_COPY_DEST, batch: None },
    }];
    let commands = [Command::Detile { into: 0, subresource: 0, prepared }];
    let stats = record(list, &mut images, &commands);
    assert_eq!(stats.transitions, 4);
}

fn record(
    list: &ID3D12GraphicsCommandList,
    images: &mut [Image<'_>],
    commands: &[Command<'_>],
) -> Recorded {
    let mut stats = Recorded::default();
    let mut barriers: SmallVec<[D3D12_RESOURCE_BARRIER; 16]> = SmallVec::new();
    let mut start = 0;
    for (index, command) in commands.iter().enumerate() {
        let access = command.access();
        if access
            .iter()
            .any(|&(image, state)| images[image].access.conflicts(state, start))
        {
            record_copies(list, images, &commands[start..index], &barriers, &mut stats);
            barriers.clear();
            start = index;
        }
        let before = barriers.len();
        for (image, state) in access {
            let image = &mut images[image];
            if let Some(before) = image.access.transition(state) {
                barriers.push(transition(image.texture, before, state));
            }
            image.access.batch = Some(start);
        }
        stats.unbatched_calls += u64::from(barriers.len() > before);
    }
    record_copies(list, images, &commands[start..], &barriers, &mut stats);
    barriers.clear();

    for image in images {
        let rest = image.rest;
        if let Some(before) = image.access.transition(rest) {
            barriers.push(transition(image.texture, before, rest));
        }
    }
    stats.unbatched_calls += u64::from(!barriers.is_empty());
    record_barriers(list, &barriers, &mut stats);
    stats
}

fn record_barriers(
    list: &ID3D12GraphicsCommandList,
    barriers: &[D3D12_RESOURCE_BARRIER],
    stats: &mut Recorded,
) {
    if !barriers.is_empty() {
        // SAFETY: each borrowed resource lives until the caller retires it.
        unsafe { list.ResourceBarrier(barriers) };
        stats.barrier_calls += 1;
        stats.transitions += barriers.len() as u64;
    }
}

fn record_copies(
    list: &ID3D12GraphicsCommandList,
    images: &[Image<'_>],
    commands: &[Command<'_>],
    barriers: &[D3D12_RESOURCE_BARRIER],
    stats: &mut Recorded,
) {
    record_barriers(list, barriers, stats);
    for command in commands {
        match *command {
            Command::Detile { into, subresource, prepared } => {
                let destination = subresource_location(images[into].texture, subresource);
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: the command borrows the buffer until mips_send retires the lease.
                    pResource: unsafe { std::mem::transmute_copy(&prepared.output) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: prepared.footprint },
                };
                // SAFETY: the dedicated DIRECT list has the destination in COPY_DEST.
                // Restore the scratch state before the next command uses another range.
                unsafe {
                    crate::detile_gpu::record(list, prepared);
                    list.CopyTextureRegion(&destination, 0, 0, 0, &source, None);
                    list.ResourceBarrier(&[transition(
                        &prepared.output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON,
                    )]);
                }
                stats.transitions += 3;
                stats.barrier_calls += 3;
                stats.unbatched_calls += 3;
            }
            Command::Upload {
                into,
                buffer,
                copies,
            } => {
                for &(subresource, footprint) in copies {
                    let into = subresource_location(images[into].texture, subresource);
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        // SAFETY: the location borrows the buffer for this call.
                        pResource: unsafe { std::mem::transmute_copy(buffer) },
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: footprint,
                        },
                    };
                    // SAFETY: locations are live and describe subresources in copy state.
                    unsafe { list.CopyTextureRegion(&into, 0, 0, 0, &from, None) };
                }
            }
            Command::Copy {
                from,
                into,
                subresources,
            } => {
                for &(source, destination) in subresources {
                    let from = subresource_location(images[from].texture, source);
                    let into = subresource_location(images[into].texture, destination);
                    // SAFETY: locations are live and describe subresources in copy state.
                    unsafe { list.CopyTextureRegion(&into, 0, 0, 0, &from, None) };
                }
            }
        }
    }
}

fn subresource_location(texture: &ID3D12Resource, subresource: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the location borrows the texture for its CopyTextureRegion call.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: subresource,
        },
    }
}

static LISTS: AtomicU64 = AtomicU64::new(0);
static NO_LIST: AtomicU64 = AtomicU64::new(0);
static BARRIER_CALLS: AtomicU64 = AtomicU64::new(0);
static SAVED_CALLS: AtomicU64 = AtomicU64::new(0);
static TRANSITIONS: AtomicU64 = AtomicU64::new(0);

pub(super) fn note(recorded: Option<&Recorded>) {
    if let Some(recorded) = recorded {
        LISTS.fetch_add(1, Relaxed);
        BARRIER_CALLS.fetch_add(recorded.barrier_calls, Relaxed);
        SAVED_CALLS.fetch_add(
            recorded
                .unbatched_calls
                .saturating_sub(recorded.barrier_calls),
            Relaxed,
        );
        TRANSITIONS.fetch_add(recorded.transitions, Relaxed);
    } else {
        NO_LIST.fetch_add(1, Relaxed);
    }
}

pub(super) fn report() {
    tracing::info!(
        lists = LISTS.load(Relaxed),
        drains_without_list = NO_LIST.load(Relaxed),
        barrier_calls = BARRIER_CALLS.load(Relaxed),
        barrier_calls_saved = SAVED_CALLS.load(Relaxed),
        transitions = TRANSITIONS.load(Relaxed),
        "mip submission totals (since launch)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated D3D12 device"]
    fn tiny_and_large_batches_share_each_texture_once() {
        let _host = crate::host::host().unwrap();
        let hosts: Vec<_> = (0..32).map(|_| Hosted::test_bc7()).collect();
        for count in [1, 7, 8, 9, 16, 32] {
            let ops: Vec<_> = hosts[..count].iter().chain(hosts[..count].iter().rev())
                .map(|h| Op::Shows { handle: 0, hosted: h.clone() }).collect();
            let batch = Prepared::new(&ops);
            assert_eq!(batch.images.len(), count);
            assert_eq!(batch.hosts.len(), count);
            for (got, expected) in batch.hosts.iter().zip(&hosts) {
                assert!(std::ptr::eq(*got, expected.as_ref()));
            }
        }
    }

    #[test]
    fn a_copy_source_transition_waits_for_the_earlier_upload() {
        let mut image = Access {
            state: D3D12_RESOURCE_STATE_COMMON,
            batch: None,
        };
        assert!(!image.conflicts(D3D12_RESOURCE_STATE_COPY_DEST, 0));
        assert_eq!(
            image.transition(D3D12_RESOURCE_STATE_COPY_DEST),
            Some(D3D12_RESOURCE_STATE_COMMON)
        );
        image.batch = Some(0);
        assert!(!image.conflicts(D3D12_RESOURCE_STATE_COPY_DEST, 0));
        assert!(image.conflicts(D3D12_RESOURCE_STATE_COPY_SOURCE, 0));
        assert!(!image.conflicts(D3D12_RESOURCE_STATE_COPY_SOURCE, 2));
        assert_eq!(
            image.transition(D3D12_RESOURCE_STATE_COPY_SOURCE),
            Some(D3D12_RESOURCE_STATE_COPY_DEST)
        );
        image.batch = Some(2);
        assert!(image.conflicts(D3D12_RESOURCE_STATE_COPY_DEST, 2));
    }

    #[test]
    fn an_independent_texture_can_transition_before_copies_in_the_same_batch() {
        let texture = Access {
            state: D3D12_RESOURCE_STATE_COPY_SOURCE,
            batch: Some(0),
        };
        let mut other = Access {
            state: D3D12_RESOURCE_STATE_COMMON,
            batch: None,
        };
        assert!(!texture.conflicts(D3D12_RESOURCE_STATE_COPY_SOURCE, 0));
        assert!(!other.conflicts(D3D12_RESOURCE_STATE_COPY_DEST, 0));
        assert_eq!(
            other.transition(D3D12_RESOURCE_STATE_COPY_DEST),
            Some(D3D12_RESOURCE_STATE_COMMON)
        );
        assert_eq!(other.transition(D3D12_RESOURCE_STATE_COPY_DEST), None);
    }

    #[test]
    #[ignore = "requires a D3D12 GPU"]
    fn batches_independent_mips_and_copies_the_latest_bytes_on_dx12() {
        use crate::host::host;
        use crate::hostmem::Pool;
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        let host = host().expect("native DX12 device");
        let list = host.new_list().expect("graphics list");
        let queue = &host.queues[crate::queues::GRAPHICS];
        let (upload, mapped) = host.upload_buffer(Pool::Bind, 1024).expect("upload buffer");
        let readback = host
            .read_back_buffer(Pool::Bind, 2048)
            .expect("readback buffer");
        let mut textures = Vec::new();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 4,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let rest = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        for _ in 0..4 {
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: these are private 4x1 textures, initially in their resting state.
            unsafe {
                host.device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    rest,
                    None,
                    &mut texture,
                )
            }
            .unwrap();
            textures.push(texture.unwrap());
        }
        let mut images: Vec<_> = textures
            .iter()
            .map(|texture| Image {
                rest,
                texture,
                access: Access {
                    state: rest,
                    batch: None,
                },
            })
            .collect();
        let footprint = |offset| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8_UNORM,
                Width: 4,
                Height: 1,
                Depth: 1,
                RowPitch: 256,
            },
        };
        let upload_a = [(0, footprint(0))];
        let upload_b = [(0, footprint(512))];
        let commands = [
            Command::Upload {
                into: 0,
                buffer: &upload,
                copies: &upload_a,
            },
            Command::Upload {
                into: 1,
                buffer: &upload,
                copies: &upload_b,
            },
            Command::Copy {
                from: 0,
                into: 2,
                subresources: &[(0, 0)],
            },
            Command::Copy {
                from: 1,
                into: 3,
                subresources: &[(0, 0)],
            },
            Command::Copy {
                from: 3,
                into: 0,
                subresources: &[(0, 0)],
            },
        ];
        // SAFETY: upload and readback buffers are private, their footprints
        // fit, and the completed fence precedes the CPU's reads.
        unsafe {
            mapped.write_bytes(0x2a, 4);
            mapped.add(512).write_bytes(0xb7, 4);
            let stats = record(&list.list, &mut images, &commands);
            assert_eq!((stats.barrier_calls, stats.unbatched_calls), (4, 6));
            for (index, texture) in textures.iter().enumerate() {
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: footprint(index as u64 * 512),
                    },
                };
                let from = subresource_location(texture, 0);
                list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            }
            list.close();
            queue.ExecuteCommandLists(&[Some(list.list.cast().unwrap())]);
            let done: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            queue.Signal(&done, 1).unwrap();
            done.SetEventOnCompletion(1, event).unwrap();
            let result = WaitForSingleObject(event, 10_000);
            CloseHandle(event).unwrap();
            assert_eq!(result, WAIT_OBJECT_0);
            let mut bytes = std::ptr::null_mut();
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: 1540,
                    }),
                    Some(&mut bytes),
                )
                .unwrap();
            for (index, expected) in [0xb7, 0xb7, 0x2a, 0xb7].into_iter().enumerate() {
                let first = bytes.cast::<u8>().add(index * 512);
                assert_eq!(std::slice::from_raw_parts(first, 4), &[expected; 4]);
            }
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}
