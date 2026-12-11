//! Reuse device-local root signatures and their serialized PSO cache keys.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq, Hash)]
enum Parameter {
    Constants {
        visibility: i32,
        register: u32,
        space: u32,
        count: u32,
    },
    Descriptor {
        kind: i32,
        visibility: i32,
        register: u32,
        space: u32,
        flags: i32,
    },
    Table {
        visibility: i32,
        ranges: Box<[[u32; 6]]>,
    },
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Layout {
    compute: bool,
    params: Box<[Parameter]>,
    samplers: Box<[[u32; 13]]>,
}

impl Layout {
    /// The translated shader layouts are the source of the key. Ignore union
    /// padding and table pointer addresses, which vary between compilations.
    ///
    /// SAFETY: Each parameter's active member must match its type, and every
    /// nonempty table must point into a live array of initialized ranges.
    pub(super) unsafe fn capture(
        params: &[D3D12_ROOT_PARAMETER1],
        samplers: &[D3D12_STATIC_SAMPLER_DESC],
        compute: bool,
    ) -> Option<Self> {
        let mut parameters = Vec::with_capacity(params.len());
        for param in params {
            let visibility = param.ShaderVisibility.0;
            let kind = param.ParameterType;
            parameters.push(match kind {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                    let value = unsafe { param.Anonymous.Constants };
                    Parameter::Constants {
                        visibility,
                        register: value.ShaderRegister,
                        space: value.RegisterSpace,
                        count: value.Num32BitValues,
                    }
                }
                D3D12_ROOT_PARAMETER_TYPE_CBV
                | D3D12_ROOT_PARAMETER_TYPE_SRV
                | D3D12_ROOT_PARAMETER_TYPE_UAV => {
                    let value = unsafe { param.Anonymous.Descriptor };
                    Parameter::Descriptor {
                        kind: kind.0,
                        visibility,
                        register: value.ShaderRegister,
                        space: value.RegisterSpace,
                        flags: value.Flags.0,
                    }
                }
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                    let table = unsafe { param.Anonymous.DescriptorTable };
                    let ranges = if table.NumDescriptorRanges == 0 {
                        &[]
                    } else {
                        unsafe {
                            std::slice::from_raw_parts(
                                table.pDescriptorRanges,
                                table.NumDescriptorRanges as usize,
                            )
                        }
                    };
                    Parameter::Table {
                        visibility,
                        ranges: ranges
                            .iter()
                            .map(|r| {
                                [
                                    r.RangeType.0 as u32,
                                    r.NumDescriptors,
                                    r.BaseShaderRegister,
                                    r.RegisterSpace,
                                    r.Flags.0 as u32,
                                    r.OffsetInDescriptorsFromTableStart,
                                ]
                            })
                            .collect(),
                    }
                }
                _ => return None,
            });
        }
        Some(Self {
            compute,
            params: parameters.into_boxed_slice(),
            samplers: samplers
                .iter()
                .map(|s| {
                    [
                        s.Filter.0 as u32,
                        s.AddressU.0 as u32,
                        s.AddressV.0 as u32,
                        s.AddressW.0 as u32,
                        s.MipLODBias.to_bits(),
                        s.MaxAnisotropy,
                        s.ComparisonFunc.0 as u32,
                        s.BorderColor.0 as u32,
                        s.MinLOD.to_bits(),
                        s.MaxLOD.to_bits(),
                        s.ShaderRegister,
                        s.RegisterSpace,
                        s.ShaderVisibility.0 as u32,
                    ]
                })
                .collect(),
        })
    }
}

pub(crate) type Root = (ID3D12RootSignature, Arc<[u8]>);

struct Entry<T> {
    value: Mutex<Option<T>>,
}

impl<T> Default for Entry<T> {
    fn default() -> Self {
        Self {
            value: Mutex::new(None),
        }
    }
}

struct Entries<T> {
    map: HashMap<Arc<Layout>, Arc<Entry<T>>>,
    insertion_order: VecDeque<Arc<Layout>>,
}

pub(crate) struct Cache<T = Root> {
    entries: Mutex<Entries<T>>,
    capacity: usize,
    created: AtomicU64,
    hits: AtomicU64,
    evicted: AtomicU64,
    uncached: AtomicU64,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl<T> Cache<T> {
    fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(Entries {
                map: HashMap::new(),
                insertion_order: VecDeque::new(),
            }),
            capacity,
            created: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
            uncached: AtomicU64::new(0),
        }
    }

    fn entry(&self, key: Layout) -> Option<Arc<Entry<T>>> {
        let evicted;
        let result = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.map.get(&key) {
                return Some(entry.clone());
            }
            evicted = if entries.map.len() >= self.capacity {
                // In-progress creations stay findable by other workers. A
                // failed attempt is also reclaimable and can be retried.
                let index = entries
                    .insertion_order
                    .iter()
                    .position(|key| Arc::strong_count(&entries.map[key]) == 1)?;
                let old = entries.insertion_order.remove(index).unwrap();
                self.evicted.fetch_add(1, Ordering::Relaxed);
                entries.map.remove(&old)
            } else {
                None
            };
            let key = Arc::new(key);
            let entry = Arc::new(Entry::default());
            entries.insertion_order.push_back(key.clone());
            entries.map.insert(key, entry.clone());
            entry
        };
        // Releasing a native D3D object can call the driver.
        drop(evicted);
        Some(result)
    }

    pub(super) fn get_or_create<E>(
        &self,
        key: Layout,
        create: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        T: Clone,
    {
        let Some(entry) = self.entry(key) else {
            self.uncached.fetch_add(1, Ordering::Relaxed);
            return create();
        };
        let mut value = entry.value.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = value.as_ref() {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(value.clone());
        }
        let made = create();
        if let Ok(root) = &made {
            *value = Some(root.clone());
            self.created.fetch_add(1, Ordering::Relaxed);
        }
        made
    }

    pub(crate) fn stats(&self) -> (u64, u64, u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.created.load(Ordering::Relaxed),
            self.evicted.load(Ordering::Relaxed),
            self.uncached.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: u32) -> Layout {
        Layout {
            compute: false,
            params: Box::new([Parameter::Constants {
                visibility: 0,
                register: id,
                space: 0,
                count: 1,
            }]),
            samplers: Box::new([]),
        }
    }

    #[test]
    fn compares_table_contents_and_sampler_bits() {
        let range = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 2,
            ..Default::default()
        };
        let a = [range];
        let b = [range];
        let different_range = [D3D12_DESCRIPTOR_RANGE1 {
            RegisterSpace: 5,
            ..range
        }];
        let sampler = D3D12_STATIC_SAMPLER_DESC::default();
        let different_sampler = D3D12_STATIC_SAMPLER_DESC {
            MipLODBias: -0.0,
            ..sampler
        };
        let capture = |ranges: &[D3D12_DESCRIPTOR_RANGE1], sampler, compute| unsafe {
            Layout::capture(
                &[D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                            NumDescriptorRanges: ranges.len() as u32,
                            pDescriptorRanges: ranges.as_ptr(),
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                }],
                &[sampler],
                compute,
            )
        };
        assert_eq!(capture(&a, sampler, false), capture(&b, sampler, false));
        assert_ne!(
            capture(&a, sampler, false),
            capture(&different_range, sampler, false)
        );
        assert_ne!(
            capture(&a, sampler, false),
            capture(&b, different_sampler, false)
        );
        assert_ne!(capture(&a, sampler, false), capture(&b, sampler, true));
    }

    #[test]
    fn evicts_oldest_ready_entry_and_retries_failures() {
        let cache = Cache::new(2);
        assert_eq!(cache.get_or_create(key(1), || Err("failed")), Err("failed"));
        assert_eq!(cache.get_or_create(key(1), || Ok::<_, ()>(10)), Ok(10));
        assert_eq!(cache.get_or_create(key(2), || Ok::<_, ()>(20)), Ok(20));
        assert_eq!(cache.get_or_create(key(3), || Ok::<_, ()>(30)), Ok(30));
        assert_eq!(cache.get_or_create(key(2), || Ok::<_, ()>(21)), Ok(20));
        assert_eq!(cache.get_or_create(key(1), || Ok::<_, ()>(11)), Ok(11));
        assert_eq!(cache.stats(), (1, 4, 2, 0));
    }

    #[test]
    fn coalesces_parallel_requests_for_same_signature() {
        let cache = Cache::new(4);
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    assert_eq!(cache.get_or_create(key(1), || Ok::<_, ()>(99)), Ok(99));
                });
            }
        });
        assert_eq!(cache.stats(), (7, 1, 0, 0));
    }

    #[test]
    fn unrelated_creations_proceed_when_cache_is_busy() {
        let cache = Cache::new(1);
        let ready = std::sync::Barrier::new(2);
        let finish = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                cache
                    .get_or_create(key(1), || {
                        ready.wait();
                        finish.wait();
                        Ok::<_, ()>(1)
                    })
                    .unwrap();
            });
            ready.wait();
            assert_eq!(cache.get_or_create(key(2), || Ok::<_, ()>(2)), Ok(2));
            finish.wait();
        });
        assert_eq!(cache.get_or_create(key(1), || Ok::<_, ()>(0)), Ok(1));
        assert_eq!(cache.stats(), (1, 1, 0, 1));
    }
}
