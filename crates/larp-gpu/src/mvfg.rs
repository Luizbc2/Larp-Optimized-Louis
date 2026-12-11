//! The layer's own frame generation from the title's motion vectors and depth: the third of [`crate::dlssfg`]'s
//! generators, beside NVIDIA's and AMD's. It needs neither vendor's runtime, so it runs on any card, and it generates
//! one, two or three frames to each of the title's (2x to 4x).
//!
//! Ported from the frame generator written for the PS5 version of the same title (`mvfg.hlsl` says where from). Its
//! rules were tuned there against real frames: B's texels are carried to the time being generated (the nearest wins a
//! place), the gaps that leaves get their motion from a pyramid fill checked against A's own motion, and each pixel of
//! the generated frame is taken from A and B where both see it, from the one that does where only one does, and from
//! the same place in both where the title's motion does not describe what is shown (shading that stays in place on
//! screen, text outside the interface plane).
//!
//! It is given what FSR's generation is given ([`Frame`]) and keeps the rest itself: the frame before's picture,
//! depth and motion vectors, copied at the end of each generation into textures of its own. The first frame after it
//! is made, or after a reset, has no frame before: the generated frames are the title's picture.
//!
//! The passes are recorded on [`crate::dlssfg`]'s list, with a root signature, pipelines and a shader-visible heap of
//! their own; the shaders are compiled by `D3DCompile` when the first context is made (`crate::host::compile`,
//! cs_5_1). A failure there makes no context, and [`crate::dlssfg`] says why.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

const SOURCE: &str = include_str!("mvfg.hlsl");

/// The most frames generated to one of the title's.
pub(crate) const MOST: u32 = 3;

/// Pyramid levels below the render size (7 textures in all).
const LEVELS: usize = 6;

/// Descriptors in one generated frame's table: t0-t5, then u0 (dilated motion), u1 (keys), u2-u8 (the levels),
/// u9 (the output).
const TABLE: u32 = 16;
const SRVS: u32 = 6;

/// Tables in our heap, used as a ring: each lasts until its list has run.
const TABLES: u32 = 96;

/// The constants' 32-bit values (`Constants` in the shader).
const CONSTANTS: u32 = 20;

/// The passes, by the shader's PASS number.
const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
const GATHER: usize = 7;
const PASSES: usize = 8;

// The shader's flags.
const F_DEPTH_INVERTED: u32 = 1;
const F_HDR: u32 = 2;
const F_SHOW_B: u32 = 4;
const F_REFINE: u32 = 512;
const F_PACKED: u32 = 1024;
const PACKED_MAX_PIXELS: u64 = 0x001f_ffff;

pub(crate) fn prototype() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("LARP_MVFG_PROTOTYPE").is_ok_and(|v| v.trim() == "1"))
}

/// The rules turned off for comparing, as the shader's flag bits: `LARP_MVFG_OFF`, names separated by commas
/// (nogap, noedge, noshade, nocore, noboth, nofringe), and `mvflip` for vectors that point the other way.
fn switches() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let Ok(list) = std::env::var("LARP_MVFG_OFF") else { return 0 };
        let mut flags = 0;
        for name in list.split(',').map(str::trim) {
            flags |= match name {
                "nogap" => 8,
                "noedge" => 16,
                "noshade" => 32,
                "nocore" => 64,
                "noboth" => 128,
                "mvflip" => 256,
                "nofringe" => 0x8000_0000,
                _ => 0,
            };
        }
        if flags != 0 {
            tracing::info!(flags = format_args!("{flags:#x}"), "MVFG frame generation: rules off by LARP_MVFG_OFF={list}");
        }
        flags
    })
}

/// `Constants` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rsz: [u32; 2],
    rsz_a: [u32; 2],
    osz: [u32; 2],
    vscale: [f32; 2],
    vscale_a: [f32; 2],
    t: f32,
    level: u32,
    flags: u32,
    near: f32,
    far: f32,
    pad: u32,
    vsz: [u32; 2],
    vsz_a: [u32; 2],
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// Our copies of the frame's depth and motion vectors, in the state of a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated ones' textures, in the state of unordered access.
    /// Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    /// The part of the depth and motion vectors in use, and the vectors' scale to its pixels.
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// The two plane distances, in the title's order.
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
}

/// The root signature, the pipelines and the heap, made once for the run.
struct Shared {
    root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - SRVS, SRVS),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the description points at the live parameters, ranges and sampler; the blob's bytes are used
        // before it is dropped; plain heap creation and queries.
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: TABLE * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let started = std::time::Instant::now();
        let mut pipelines = Vec::with_capacity(PASSES);
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .map_err(|e| format!("its pass {pass} did not compile ({e})"))?;
            // SAFETY: the description points at the live code and root signature through the call.
            let pso = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))?;
            pipelines.push(pso);
        }
        tracing::info!(ms = started.elapsed().as_millis() as u64, "MVFG frame generation: {PASSES} passes compiled");
        // SAFETY: plain queries of a live heap and device.
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                next: AtomicU32::new(0),
            })
        }
    }
}

/// The frame before: our copies of its picture, depth and motion vectors, the part of the latter in use and their
/// scale; `valid` once a generation has copied them.
struct History {
    picture: ID3D12Resource,
    depth: Option<ID3D12Resource>,
    vectors: Option<ID3D12Resource>,
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    valid: bool,
}

/// A frame generation context: for pictures of one size and format, and inputs of one render size at most.
pub(crate) struct Context {
    size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    history: Mutex<History>,
    /// The card memory it took, in bytes.
    pub(crate) memory: u64,
}

// SAFETY: D3D12 objects are free-threaded; the history is behind its lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

fn heap_default() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
}

fn make_resource(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES, what: &str) -> Result<ID3D12Resource, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let heap = heap_default();
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource.
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }
        .map_err(|e| format!("{what} could not be made ({e})"))?;
    let made = made.ok_or_else(|| format!("{what} could not be made"))?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &made);
    crate::residency::set_resource(&host.device, &made, crate::residency::Priority::Critical);
    Ok(made)
}

fn texture_desc(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

/// The state our history copies rest in: a shader's read outside the pixel stage, as the inputs.
const HISTORY_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// A format a shader can read a texture of `format` through: depth formats and typeless ones by their data.
fn read_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        other => other,
    }
}

/// A format the generated pictures can be written through (no sRGB storage).
fn write_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match read_format(format) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

/// The active render rectangle can shrink during a dynamic resolution change.
fn level_sizes(render: [u32; 2]) -> [[u32; 2]; LEVELS + 1] {
    std::array::from_fn(|level| render.map(|dim| dim.max(1).div_ceil(1 << level)))
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of `render` at most.
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2]) -> Result<Context, String> {
        let host = crate::host::host().ok_or("no host device")?;
        shared(&host.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dilated = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "the dilated motion")?;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let keys_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: elements * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: uav,
            ..Default::default()
        };
        let keys = make_resource(&keys_desc, state, "the scatter keys")?;
        let mut levels = Vec::with_capacity(LEVELS + 1);
        for size in level_sizes(render) {
            levels.push(make_resource(&texture_desc(size, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "a motion level")?);
        }
        let picture = make_resource(&texture_desc(size, format, D3D12_RESOURCE_FLAG_NONE), HISTORY_REST, "the picture before")?;
        let memory = 8 * u64::from(render[0]) * u64::from(render[1]) * 2 + elements * 8 + 4 * u64::from(size[0]) * u64::from(size[1]);
        Ok(Context {
            size,
            format,
            render,
            dilated,
            keys,
            levels,
            history: Mutex::new(History {
                picture,
                depth: None,
                vectors: None,
                render: [0, 0],
                vectors_size: [0, 0],
                vectors_scale: [0.0, 0.0],
                valid: false,
            }),
            memory,
        })
    }

    /// Records the generation of `f.outputs.len()` frames between the frame before and `f`'s picture on `list`,
    /// at even steps. Replaced inputs must be retained through the fence guarding earlier lists.
    pub(crate) fn generate(
        &self,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
    ) -> Result<Option<[Option<ID3D12Resource>; 2]>, String> {
        let host = crate::host::host().ok_or("no host device")?;
        let device = &host.device;
        let shared = shared(device)?;
        if f.size != self.size || f.format != self.format || f.render[0] > self.render[0] || f.render[1] > self.render[1] {
            return Err(format!(
                "the frame ({}x{} format {}, render {}x{}) does not fit the context",
                f.size[0], f.size[1], f.format.0, f.render[0], f.render[1]
            ));
        }
        let count = f.outputs.len().min(MOST as usize);
        if count == 0 {
            return Ok(None);
        }
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        // Our copies of the frame's depth and motion vectors for the next generation: like the inputs, made again
        // when theirs change.
        let like = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            let mut d = unsafe { r.GetDesc() };
            d.Alignment = 0;
            d.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            d
        };
        let fits = |ours: &Option<ID3D12Resource>, theirs: &ID3D12Resource| {
            ours.as_ref().is_some_and(|o| {
                // SAFETY: live resources.
                let (a, b) = unsafe { (o.GetDesc(), theirs.GetDesc()) };
                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
            })
        };
        let replaced = if !fits(&history.depth, f.depth) || !fits(&history.vectors, f.vectors) {
            let depth = make_resource(&like(f.depth), HISTORY_REST, "the depth before")?;
            let vectors = make_resource(&like(f.vectors), HISTORY_REST, "the motion vectors before")?;
            history.valid = false;
            Some([history.depth.replace(depth), history.vectors.replace(vectors)])
        } else {
            None
        };
        let (Some(depth_a), Some(vectors_a)) = (history.depth.as_ref(), history.vectors.as_ref()) else {
            return Err("no copies of the frame before".to_owned());
        };
        let show_b = !history.valid || f.reset;
        let mut flags = switches();
        let packed = prototype() && u64::from(f.render[0].max(1)) * u64::from(f.render[1].max(1)) <= PACKED_MAX_PIXELS;
        if prototype() {
            flags |= F_REFINE;
        }
        if packed {
            flags |= F_PACKED;
        }
        if f.depth_inverted {
            flags |= F_DEPTH_INVERTED;
        }
        if read_format(f.format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
            flags |= F_HDR;
        }
        if show_b {
            flags |= F_SHOW_B;
        }
        let a_render = if history.valid { history.render } else { f.render };
        let a_scale = if history.valid { history.vectors_scale } else { f.vectors_scale };
        let base = Constants {
            rsz: [f.render[0].max(1), f.render[1].max(1)],
            rsz_a: [a_render[0].max(1), a_render[1].max(1)],
            osz: f.size,
            vscale: f.vectors_scale,
            vscale_a: a_scale,
            t: 0.5,
            level: 0,
            flags,
            near: f.planes[0],
            far: f.planes[1],
            pad: 0,
            vsz: f.vectors_size.map(|n| n.max(1)),
            vsz_a: if history.valid { history.vectors_size } else { f.vectors_size }.map(|n| n.max(1)),
        };

        // The tables: one per generated frame, alike but for the output.
        let first = shared.next.fetch_add(count as u32, Relaxed);
        let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), at) };
        };
        let uav_tex = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), at) };
        };
        let format_of = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            unsafe { r.GetDesc() }.Format
        };
        let input_formats = [format_of(f.depth), format_of(f.vectors), format_of(depth_a), format_of(vectors_a)];
        let output_format = write_format(f.format);
        let mut tables = [D3D12_GPU_DESCRIPTOR_HANDLE::default(); MOST as usize];
        for k in 0..count {
            let slot = first.wrapping_add(k as u32) % TABLES * TABLE;
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
            srv(&history.picture, f.format, cpu(0));
            srv(f.picture, f.format, cpu(1));
            srv(f.depth, input_formats[0], cpu(2));
            srv(f.vectors, input_formats[1], cpu(3));
            srv(depth_a, input_formats[2], cpu(4));
            srv(vectors_a, input_formats[3], cpu(5));
            uav_tex(&self.dilated, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(6));
            let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 2 * self.render[0].max(1) * self.render[1].max(1),
                        ..Default::default()
                    },
                },
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), cpu(7)) };
            for (l, level) in self.levels.iter().enumerate() {
                uav_tex(level, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(8 + l as u32));
            }
            uav_tex(&f.outputs[k], output_format, cpu(15));
            tables[k] = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) };
        }

        let groups = |s: [u32; 2]| (s[0].div_ceil(8), s[1].div_ceil(8));
        let all_uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        };
        let sizes = level_sizes(f.render);
        let histories = [(f.picture, &history.picture), (f.depth, depth_a), (f.vectors, vectors_a)];
        const TIME_WORD: u32 = (std::mem::offset_of!(Constants, t) / size_of::<u32>()) as u32;
        const LEVEL_WORD: u32 = (std::mem::offset_of!(Constants, level) / size_of::<u32>()) as u32;
        // SAFETY: an open list; our heap, root signature and pipelines live for the run. The context and
        // the caller keep their resources alive until the list has run.
        unsafe {
            let dispatch = |pass: usize, size: [u32; 2]| {
                list.SetPipelineState(&shared.pipelines[pass]);
                let (x, y) = groups(size);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(std::slice::from_ref(&all_uav));
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&base as *const Constants).cast(), 0);
            for (k, &table) in tables[..count].iter().enumerate() {
                list.SetComputeRootDescriptorTable(1, table);
                if !show_b {
                    if k == 0 {
                        dispatch(PREP, sizes[0]);
                    } else {
                        dispatch(CLEAR, sizes[0]);
                    }
                    let time = (k + 1) as f32 / (count + 1) as f32;
                    list.SetComputeRoot32BitConstant(0, time.to_bits(), TIME_WORD);
                    dispatch(KEYS, sizes[0]);
                    if !packed {
                        dispatch(SCATTER, sizes[0]);
                    }
                    dispatch(GATHER, sizes[0]);
                    for (l, &size) in sizes[1..].iter().enumerate() {
                        list.SetComputeRoot32BitConstant(0, l as u32, LEVEL_WORD);
                        dispatch(DOWN, size);
                    }
                    for (l, &size) in sizes[..LEVELS].iter().enumerate().rev() {
                        list.SetComputeRoot32BitConstant(0, l as u32, LEVEL_WORD);
                        dispatch(UP, size);
                    }
                }
                dispatch(RESOLVE, f.size);
            }
            // This frame becomes the frame before. Batch the barriers for the three independent copies.
            let [c0, c1, c2] = histories.map(|(from, _)| transition(from, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_SOURCE));
            let [h0, h1, h2] = histories.map(|(_, to)| transition(to, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST));
            list.ResourceBarrier(&[c0, c1, c2, h0, h1, h2]);
            for (from, to) in histories {
                list.CopyResource(to, from);
            }
            let [c0, c1, c2] = histories.map(|(from, _)| transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, HISTORY_REST));
            let [h0, h1, h2] = histories.map(|(_, to)| transition(to, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST));
            list.ResourceBarrier(&[c0, c1, c2, h0, h1, h2]);
        }
        history.render = f.render;
        history.vectors_size = f.vectors_size;
        history.vectors_scale = f.vectors_scale;
        history.valid = true;
        Ok(replaced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, RECT, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    #[test]
    fn pyramid_keeps_odd_and_single_pixel_edges() {
        assert_eq!(level_sizes([97, 65]), [[97, 65], [49, 33], [25, 17], [13, 9], [7, 5], [4, 3], [2, 2]]);
        assert_eq!(level_sizes([1, 1]), [[1, 1]; LEVELS + 1]);
        assert_eq!(level_sizes([0, 0]), [[1, 1]; LEVELS + 1]);
    }

    #[test]
    #[ignore = "requires a physical D3D12 GPU"]
    fn generates_three_outputs_on_rdna2_with_an_active_rectangle_change() {
        exercise_generator([97, 65], [97, 65], false);
    }

    #[test]
    #[ignore = "requires a physical D3D12 GPU"]
    fn moving_three_x_at_1080p() {
        exercise_generator([1920, 1080], [1280, 720], true);
    }

    fn exercise_generator(size: [u32; 2], render: [u32; 2], benchmark: bool) {
        const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
        const UAV: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let host = crate::host::host().unwrap();
        let device = &host.device;
        let context = Context::make(size, FORMAT, render).unwrap();
        let formats = [FORMAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32_FLOAT];
        let inputs: [ID3D12Resource; 3] = std::array::from_fn(|i| {
            let extent = if i == 0 { size } else { render };
            make_resource(&texture_desc(extent, formats[i], D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), UAV, "test input").unwrap()
        });
        let outputs: Vec<_> = (0..if benchmark { 2 } else { 3 }).map(|_| {
            make_resource(&texture_desc(size, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), UAV, "test output").unwrap()
        }).collect();
        // SAFETY: the fixture holds every resource, descriptor heap and the list until the queue completes.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            }).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            let mut desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: 3, ..Default::default() };
            let cpu_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).unwrap();
            desc.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
            let gpu_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).unwrap();
            list.SetDescriptorHeaps(&[Some(gpu_heap.clone())]);
            let stride = device.GetDescriptorHandleIncrementSize(kind);
            let cpu = cpu_heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu_cpu = gpu_heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu = gpu_heap.GetGPUDescriptorHandleForHeapStart().ptr;
            let exact = [64, 128, 192, 255];
            let values = [exact.map(|channel| channel as f32 / 255.0), [0.75, 0.0, 0.0, 0.0], [0.0; 4]];
            for (i, input) in inputs.iter().enumerate() {
                let offset = i as u32 * stride;
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + offset as usize };
                device.CreateUnorderedAccessView(input, None::<&ID3D12Resource>, None, handle);
                device.CopyDescriptorsSimple(
                    1, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: gpu_cpu + offset as usize }, handle, kind,
                );
                list.ClearUnorderedAccessViewFloat(
                    D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu + u64::from(offset) }, handle, input, &values[i], &[],
                );
                list.ResourceBarrier(&[transition(input, UAV, HISTORY_REST)]);
            }
            let mut readbacks = Vec::new();
            let steps = if benchmark { 12 } else { 4 };
            let queries = steps * 2;
            let mut stamp_heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: queries, NodeMask: 0,
            }, &mut stamp_heap).unwrap();
            let stamp_heap = stamp_heap.unwrap();
            let mut stamps: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: u64::from(queries) * 8, Height: 1,
                    DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST, None, &mut stamps,
            ).unwrap();
            let stamps = stamps.unwrap();
            for step in 0..steps {
                let active = if !benchmark && step == 2 { [53, 31] } else { render };
                if benchmark {
                    list.SetDescriptorHeaps(&[Some(gpu_heap.clone())]);
                    for (i, input) in inputs.iter().enumerate() {
                        let extent = if i == 0 { size } else { active };
                        let shift = extent[0] as i32 / 8;
                        let x = extent[0] as i32 / 4 + (step % 2) as i32 * shift;
                        let rect = RECT { left: x, right: x + shift, top: extent[1] as i32 / 4, bottom: extent[1] as i32 * 3 / 4 };
                        let values = match i {
                            0 => [exact.map(|channel| channel as f32 / 255.0), [0.92, 0.12, 0.10, 1.0]],
                            1 => [[0.25, 0.0, 0.0, 0.0], [0.8, 0.0, 0.0, 0.0]],
                            _ => [[0.0; 4], [if step % 2 == 0 { shift as f32 } else { -(shift as f32) }, 0.0, 0.0, 0.0]],
                        };
                        let offset = i as u32 * stride;
                        let cpu_handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + offset as usize };
                        let gpu_handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu + u64::from(offset) };
                        list.ResourceBarrier(&[transition(input, HISTORY_REST, UAV)]);
                        list.ClearUnorderedAccessViewFloat(gpu_handle, cpu_handle, input, &values[0], &[]);
                        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            ..Default::default()
                        }]);
                        list.ClearUnorderedAccessViewFloat(gpu_handle, cpu_handle, input, &values[1], &[rect]);
                        list.ResourceBarrier(&[transition(input, UAV, HISTORY_REST)]);
                    }
                }
                let frame = Frame {
                    depth: &inputs[1], vectors: &inputs[2], picture: &inputs[0],
                    outputs: &outputs, size, format: FORMAT, render: active, vectors_size: render, vectors_scale: [1.0, 1.0],
                    planes: [0.1, 1000.0], depth_inverted: true, reset: step == 0,
                };
                list.EndQuery(&stamp_heap, D3D12_QUERY_TYPE_TIMESTAMP, step * 2);
                let replaced = context.generate(&list, &frame).unwrap();
                list.EndQuery(&stamp_heap, D3D12_QUERY_TYPE_TIMESTAMP, step * 2 + 1);
                assert_eq!(replaced.is_some(), step == 0);
                for output in outputs.iter().filter(|_| !benchmark || step == steps - 1) {
                    list.ResourceBarrier(&[transition(output, UAV, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    readbacks.push(crate::capture::read_back(device, &list, output).unwrap());
                    list.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_COPY_SOURCE, UAV)]);
                }
            }
            list.ResolveQueryData(&stamp_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, queries, &stamps, 0);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            let status = WaitForSingleObject(event, 15_000);
            CloseHandle(event).unwrap();
            assert_eq!(status, WAIT_OBJECT_0);
            device.GetDeviceRemovedReason().unwrap();
            if benchmark {
                let mut mapped = std::ptr::null_mut();
                stamps.Map(0, None, Some(&mut mapped)).unwrap();
                let raw = std::slice::from_raw_parts(mapped.cast::<u64>(), queries as usize);
                let mut cost: Vec<_> = raw.chunks_exact(2).skip(2).map(|pair| pair[1] - pair[0]).collect();
                stamps.Unmap(0, None);
                cost.sort_unstable();
                let frequency = queue.GetTimestampFrequency().unwrap() as f64;
                eprintln!("MVFG 3x 720p -> 1080p: {:.2} ms median GPU for the two generated frames",
                    cost[cost.len() / 2] as f64 * 1000.0 / frequency);
            }
            let mut samples = Vec::new();
            for (i, (buffer, footprint)) in readbacks.iter().enumerate() {
                let mut mapped = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut mapped)).unwrap();
                if benchmark {
                    let row = mapped.cast::<u8>().add((size[1] / 2 * footprint.Footprint.RowPitch) as usize);
                    // Among the two generated positions, the second is closer to B on the right.
                    samples.push([*row.add(4 * (size[0] as usize * 5 / 16)), *row.add(4 * (size[0] as usize * 7 / 16))]);
                    buffer.Unmap(0, None);
                    continue;
                }
                for y in 0..size[1] {
                    let row = mapped.cast::<u8>().add((y * footprint.Footprint.RowPitch) as usize);
                    let pixels = std::slice::from_raw_parts(row, (size[0] * 4) as usize).chunks_exact(4);
                    for (x, pixel) in pixels.enumerate() {
                        assert!(pixel.iter().zip(exact).all(|(&a, b)| a.abs_diff(b) <= 1), "frame {i}, ({x}, {y}): {pixel:?}");
                    }
                }
                buffer.Unmap(0, None);
            }
            if benchmark {
                assert_eq!(samples.len(), 2);
                assert!(samples[0][0] > samples[1][0] && samples[0][1] < samples[1][1], "two distinct positions: {samples:?}");
                eprintln!("MVFG 3x moving foreground positions verified: {samples:?}");
            } else {
                eprintln!("MVFG: 12 generated textures verified on D3D12, including 4x interpolation and a smaller active rectangle");
            }
        }
    }
}
