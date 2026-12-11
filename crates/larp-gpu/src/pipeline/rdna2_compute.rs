//! Offline-optimized compute bytecode for the Navi 22 build. A variant is
//! applicable only to the exact translated DXIL it was made from. The
//! original code and all of its resource bindings remain available to
//! the pipeline builder.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

const MAX_BINARY: u64 = 512 * 1024;
const EXPECTED_ADAPTER: (u32, u32) = (0x1002, 0x73df);

struct Variant {
    from: blake3::Hash,
    bytes: Vec<u8>,
}

type Variants = HashMap<String, Vec<Variant>>;
static TUNED: OnceLock<Variants> = OnceLock::new();

#[cfg(all(test, feature = "test-agility-sdk"))]
pub(super) static SUCCESSFUL_BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The manifest pins both the original and optimized containers. Program
/// names alone cannot distinguish descriptor-heap limits, translator
/// choices and other options that affect a translation.
fn load(path: &Path) -> Variants {
    let mut variants = Variants::new();
    for line in include_str!("rdna2_compute.txt").lines() {
        let mut words = line.split_ascii_whitespace();
        let (Some(program), Some(from), Some(to), None) = (words.next(), words.next(), words.next(), words.next()) else {
            continue;
        };
        let (Ok(from), Ok(to)) = (blake3::Hash::from_hex(from), blake3::Hash::from_hex(to)) else {
            continue;
        };
        let file = path.join(format!("{to}.dxil"));
        let data = file.metadata().ok().filter(|m| m.is_file() && m.len() <= MAX_BINARY)
            .and_then(|_| std::fs::read(&file).ok());
        let Some(data) = data.filter(|bytes| verified_binary(bytes, to)) else {
            tracing::warn!(program, "RDNA2 compute bytecode missing or invalid; using the original translation");
            continue;
        };
        variants.entry(program.to_owned()).or_default().push(Variant { from, bytes: data });
    }
    variants
}

fn verified_binary(bytes: &[u8], digest: blake3::Hash) -> bool {
    if !bytes.starts_with(b"DXBC") {
        return false;
    }
    let Some(length) = bytes.get(24..28).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else {
        return false;
    };
    length as usize == bytes.len() && blake3::hash(bytes) == digest
}

pub(super) fn code(
    adapter: impl FnOnce() -> Option<(u32, u32)>,
    program: &str,
    original: &[u8],
) -> Option<&'static [u8]> {
    let variants = TUNED.get_or_init(|| {
        let Some(path) = std::env::var_os("LARP_RDNA2_COMPUTE_PATH") else { return Variants::new() };
        if adapter() != Some(EXPECTED_ADAPTER) {
            return Variants::new();
        }
        load(Path::new(&path))
    });
    let available = variants.get(program)?;
    let source = blake3::hash(original);
    available.iter().find(|variant| variant.from == source).map(|v| v.bytes.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Make the test process select the same runtime as larp.exe.
    #[cfg(feature = "test-agility-sdk")]
    #[used]
    #[unsafe(no_mangle)]
    static D3D12SDKVersion: u32 = 620;

    #[cfg(feature = "test-agility-sdk")]
    #[repr(transparent)]
    struct SdkPath(*const u8);
    // SAFETY: the string is immutable and has static storage.
    #[cfg(feature = "test-agility-sdk")]
    unsafe impl Sync for SdkPath {}

    #[cfg(feature = "test-agility-sdk")]
    #[used]
    #[unsafe(no_mangle)]
    static D3D12SDKPath: SdkPath = SdkPath(c".\\D3D12\\".as_ptr().cast());

    #[cfg(feature = "test-agility-sdk")]
    const SDK_EXPORTS: &[u8; 56] = b" /EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA ";
    #[cfg(feature = "test-agility-sdk")]
    #[used]
    #[unsafe(link_section = ".drectve")]
    static DIRECTIVES: [u8; SDK_EXPORTS.len()] = *SDK_EXPORTS;

    #[cfg(feature = "test-agility-sdk")]
    fn prepare_native_cache() {
        let cache = std::env::var_os("LARP_CHECK_PIPELINE_CACHE").expect("isolated pipeline cache");
        let host = crate::host::host().expect("native device");
        assert_eq!(host.adapter_ids(), Some(EXPECTED_ADAPTER));
        crate::shader_replace::open().expect("the launcher's replacement shader directory");

        let (heap, title) = crate::descriptor::host::portable_view_limits();
        larp_shader::emit::set_view_heap_limit(heap);
        larp_shader::emit::set_view_title_limit(title);
        crate::pipeline::use_pipeline_cache(cache.into());
    }

    #[cfg(feature = "test-agility-sdk")]
    #[test]
    #[ignore = "requires a native Navi 22 device, the local shader corpus and the pinned variants"]
    fn warm_pack_on_native_dx12() {
        use std::sync::atomic::Ordering::Relaxed;

        prepare_native_cache();
        let containers = super::super::created::container_bytes();
        let mut corpus = super::super::created::ListedShaders::new(&containers);
        let mut programs: Vec<_> = include_str!("rdna2_compute.txt")
            .lines()
            .filter_map(|line| line.split_ascii_whitespace().next())
            .filter(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect();
        programs.sort_unstable();
        programs.dedup();
        assert!(!programs.is_empty(), "no variants selected");
        for id in programs {
            let shader = corpus.resolve("compute", id).expect("known container");
            let before = SUCCESSFUL_BUILDS.load(Relaxed);
            let started = std::time::Instant::now();
            let pipeline = super::super::host::HostPipeline::new(&[shader], None, false).expect("native compute pipeline");
            assert_eq!(SUCCESSFUL_BUILDS.load(Relaxed), before + 1, "{id}: the optimized bytecode was not used");
            println!("native tuned compute pipeline {id} accepted in {:.2}s", started.elapsed().as_secs_f64());
            drop(pipeline);
        }
        crate::pipeline::save_pipeline_cache();
    }

    #[cfg(feature = "test-agility-sdk")]
    #[test]
    #[ignore = "requires the native device and an isolated copy of a pipeline catalog"]
    fn warm_observed_pipelines_on_native_dx12() {
        use std::collections::BTreeSet;
        use super::super::{created, host::HostPipeline};

        prepare_native_cache();
        let keys = std::env::var("LARP_CHECK_PIPELINE_KEYS").expect("pipeline and shader keys");
        let requested: BTreeSet<_> = keys.split_ascii_whitespace().collect();
        assert!(!requested.is_empty(), "no pipeline or shader keys were given");
        let recipes: Vec<_> = created::list()
            .into_iter()
            .filter_map(|recipe| {
                let key = recipe.key();
                let selected = requested.contains(key.as_str()) ||
                    recipe.shaders.iter().any(|(_, shader)| requested.contains(shader.as_str()));
                selected.then_some((key, recipe))
            })
            .collect();
        assert!(!recipes.is_empty() && recipes.len() <= 128, "expected up to 128 matching pipelines, found {}", recipes.len());

        let containers = created::container_bytes();
        let mut shaders = created::ListedShaders::new(&containers);
        let quads = created::quads();
        for (key, recipe) in recipes {
            let shaders: Vec<_> = recipe.shaders.iter().map(|(stage, id)| {
                shaders.resolve(stage, id).expect("known container")
            }).collect();
            let graphics = recipe.graphics();
            let started = std::time::Instant::now();
            let base = HostPipeline::new(&shaders, graphics.as_deref(), false);
            assert!(base.is_some(), "native pipeline {key} did not build");
            let quad = quads.contains(&key) && graphics.is_some();
            if quad {
                assert!(HostPipeline::new(&shaders, graphics.as_deref(), true).is_some(), "quad pipeline {key} did not build");
            }
            println!("native pipeline {key} accepted in {:.2}s (quad={quad})", started.elapsed().as_secs_f64());
        }
        crate::pipeline::save_pipeline_cache();
    }

    #[test]
    fn a_variant_requires_the_exact_validated_container() {
        let mut data = [0; 32];
        data[..4].copy_from_slice(b"DXBC");
        data[24..28].copy_from_slice(&32u32.to_le_bytes());
        let digest = blake3::hash(&data);
        assert!(verified_binary(&data, digest));
        data[31] = 1;
        assert!(!verified_binary(&data, digest));
        data[24] = 31;
        assert!(!verified_binary(&data, blake3::hash(&data)));
    }
}
