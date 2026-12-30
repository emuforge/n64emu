//! Headless `wgpu` executor for the literal `WGSL_RDP` and `WGSL_PRESENT` shaders from
//! `apps/n64emu-wasm/n64emu-gpu.mjs`. Mirrors `WebGpuN64Renderer` 1:1 on native Vulkan/Metal/DX12
//! without any browser or windowing.

use std::collections::HashMap;
use std::path::Path;

use n64_rdp_packet::{
    N64R_DRAW_OP_BYTES, N64R_FLAG_FXAA, N64R_FLAG_RESET_TARGETS, N64R_FLAG_VI_32BPP,
    N64R_FLAG_VI_BLANK, N64R_FLAG_VI_FROM_RDRAM, N64R_FLAG_VI_GAMMA, N64R_HEADER_BYTES,
    N64R_TARGET_BYTES, N64R_VERTEX_BYTES, TMEM_CACHE_SLOTS,
};

const TMEM_BYTES: usize = 4096;
const OP_CLEAR_DEPTH: u32 = 1;
const DRAW_FLAG_Z_COMPARE: u32 = 1 << 6;
const DRAW_FLAG_Z_UPDATE: u32 = 1 << 7;
const DRAW_FLAG_Z_DECAL: u32 = 1 << 8;
const DRAW_FLAG_ALPHA_BLEND: u32 = 1 << 10;
const DRAW_FLAG_FB_TEX0: u32 = 1 << 15;

/// Parsed summary + views of an `"N64R"` packet for diagnostics and rendering.
pub(crate) struct ParsedN64r<'a> {
    pub(crate) vi_blank: bool,
    pub(crate) vi_from_rdram: bool,
    pub(crate) vi_32bpp: bool,
    pub(crate) reset_targets: bool,
    pub(crate) fxaa: bool,
    pub(crate) vi_gamma: bool,
    pub(crate) scale: u32,
    pub(crate) vi_origin: u32,
    pub(crate) vi_width: u32,
    pub(crate) vi_height: u32,
    pub(crate) vi_stride: u32,
    pub(crate) out_w: u32,
    pub(crate) out_h: u32,
    pub(crate) vi_x_off: f32,
    pub(crate) tmem_uploads: Vec<(u32, &'a [u8])>,
    pub(crate) targets: Vec<(u32, u32, u32, u32)>,
    pub(crate) draw_op_count: u32,
    pub(crate) draw_ops_bytes: &'a [u8],
    pub(crate) draw_ops_u32: Vec<u32>,
    pub(crate) vertex_count: u32,
    pub(crate) verts_bytes: &'a [u8],
    pub(crate) lod_tiles_bytes: &'a [u8],
    pub(crate) rdram_fb: Option<&'a [u8]>,
}

fn read_u32(src: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(src[off..off + 4].try_into().unwrap())
}

pub(crate) fn parse_n64r(src: &[u8]) -> Result<ParsedN64r<'_>, String> {
    if src.len() < N64R_HEADER_BYTES || &src[0..4] != b"N64R" {
        return Err("invalid N64R packet".into());
    }
    let flags = read_u32(src, 8);
    let scale = read_u32(src, 12).clamp(1, 8);
    let vi_origin = read_u32(src, 16);
    let vi_width = read_u32(src, 20);
    let vi_height = read_u32(src, 24);
    let vi_stride = read_u32(src, 28);
    let out_w = read_u32(src, 32).max(1);
    let out_h = read_u32(src, 36).max(1);
    let tmem_upload_count = read_u32(src, 40) as usize;
    let target_count = read_u32(src, 44) as usize;
    let draw_op_count = read_u32(src, 48);
    let vertex_count = read_u32(src, 52);
    let rdram_fb_bytes = read_u32(src, 56) as usize;
    let vi_x_off = read_u32(src, 64) as f32 / 256.0;
    let lod_tile_set_count = read_u32(src, 68) as usize;

    let mut off = N64R_HEADER_BYTES;
    let mut tmem_uploads = Vec::with_capacity(tmem_upload_count);
    for _ in 0..tmem_upload_count {
        let slot = read_u32(src, off);
        off += 4;
        tmem_uploads.push((slot, &src[off..off + TMEM_BYTES]));
        off += TMEM_BYTES;
    }

    let mut targets = Vec::with_capacity(target_count);
    for _ in 0..target_count {
        targets.push((
            read_u32(src, off),
            read_u32(src, off + 4).max(1),
            read_u32(src, off + 8).max(1),
            read_u32(src, off + 12),
        ));
        off += N64R_TARGET_BYTES;
    }

    let ops_bytes_len = draw_op_count as usize * N64R_DRAW_OP_BYTES;
    let draw_ops_bytes = &src[off..off + ops_bytes_len];
    let mut draw_ops_u32 = Vec::with_capacity(draw_op_count as usize * 28);
    for chunk in draw_ops_bytes.as_chunks::<4>().0 {
        draw_ops_u32.push(u32::from_le_bytes(*chunk));
    }
    off += ops_bytes_len;

    let verts_bytes_len = vertex_count as usize * N64R_VERTEX_BYTES;
    let verts_bytes = &src[off..off + verts_bytes_len];
    off += verts_bytes_len;

    let lod_bytes_len = lod_tile_set_count * 128;
    let lod_tiles_bytes = &src[off..off + lod_bytes_len];
    off += lod_bytes_len;

    let rdram_fb = if rdram_fb_bytes > 0 { Some(&src[off..off + rdram_fb_bytes]) } else { None };

    Ok(ParsedN64r {
        vi_blank: (flags & N64R_FLAG_VI_BLANK) != 0,
        vi_from_rdram: (flags & N64R_FLAG_VI_FROM_RDRAM) != 0,
        vi_32bpp: (flags & N64R_FLAG_VI_32BPP) != 0,
        reset_targets: (flags & N64R_FLAG_RESET_TARGETS) != 0,
        fxaa: (flags & N64R_FLAG_FXAA) != 0,
        vi_gamma: (flags & N64R_FLAG_VI_GAMMA) != 0,
        scale,
        vi_origin,
        vi_width,
        vi_height,
        vi_stride,
        out_w,
        out_h,
        vi_x_off,
        tmem_uploads,
        targets,
        draw_op_count,
        draw_ops_bytes,
        draw_ops_u32,
        vertex_count,
        verts_bytes,
        lod_tiles_bytes,
        rdram_fb,
    })
}

/// Extracts `const WGSL_RDP = /* wgsl */ \`...\`;` and `const WGSL_PRESENT = /* wgsl */ \`...\`;`
/// straight from `n64emu-gpu.mjs` so this runner always tests the literal browser WGSL source.
fn extract_wgsl(mjs_path: &Path) -> Result<(String, String), String> {
    let text = std::fs::read_to_string(mjs_path)
        .map_err(|e| format!("failed to read {}: {e}", mjs_path.display()))?;
    Ok((
        forge_wasm_compare::extract_js_template(&text, "const WGSL_RDP = /* wgsl */ `")?,
        forge_wasm_compare::extract_js_template(&text, "const WGSL_PRESENT = /* wgsl */ `")?,
    ))
}

/// Compact GPU-computed 1x memory + depth comparison summary (32-byte readback, zero image copy).
#[derive(Clone, Copy, Debug, Default)]
#[allow(dead_code)]
pub(crate) struct MemDiffStats {
    pub(crate) total_pixels: u32,
    pub(crate) total_bad_rgb: u32,
    pub(crate) interior_bad_rgb: u32,
    pub(crate) sum_rgb_err: u32,
    pub(crate) max_rgb_err: u32,
    pub(crate) first_interior_xy: Option<(u32, u32)>,
    pub(crate) first_any_xy: Option<(u32, u32)>,
    pub(crate) interior_bad_z: u32,
    pub(crate) first_bad_z_xy: Option<(u32, u32)>,
}

const WGSL_MEM_DIFF: &str = r#"
struct DiffUniforms {
  width: u32,
  height: u32,
  color_size: u32,
  has_z: u32,
  rgb_tol: u32,
  z_stride: u32,
  z_tol_milli: u32,
  _pad: u32,
};

@group(0) @binding(0) var<uniform> u_diff: DiffUniforms;
@group(0) @binding(1) var cand_color: texture_2d<f32>;
@group(0) @binding(2) var cand_depth: texture_depth_2d;
@group(0) @binding(3) var<storage, read> ref_color_u32: array<u32>;
@group(0) @binding(4) var<storage, read> ref_z_u32: array<u32>;
@group(0) @binding(5) var<storage, read_write> stats: array<atomic<u32>, 8>;

fn read_ref_color_u8(byte_off: u32) -> u32 {
  let w = ref_color_u32[byte_off >> 2u];
  return (w >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn read_ref_z_u8(byte_off: u32) -> u32 {
  let w = ref_z_u32[byte_off >> 2u];
  return (w >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn ref_rgb(x: u32, y: u32) -> vec3<i32> {
  if (u_diff.color_size == 3u) {
    let off = (y * u_diff.width + x) * 4u;
    return vec3<i32>(
      i32(read_ref_color_u8(off)),
      i32(read_ref_color_u8(off + 1u)),
      i32(read_ref_color_u8(off + 2u)),
    );
  } else if (u_diff.color_size == 1u) {
    let v = i32(read_ref_color_u8(y * u_diff.width + x));
    return vec3<i32>(v, v, v);
  }
  let off = (y * u_diff.width + x) * 2u;
  let px = (read_ref_color_u8(off) << 8u) | read_ref_color_u8(off + 1u);
  let r5 = (px >> 11u) & 31u;
  let g5 = (px >> 6u) & 31u;
  let b5 = (px >> 1u) & 31u;
  return vec3<i32>(
    i32((r5 << 3u) | (r5 >> 2u)),
    i32((g5 << 3u) | (g5 >> 2u)),
    i32((b5 << 3u) | (b5 >> 2u)),
  );
}

fn ref_z_norm(x: u32, y: u32) -> f32 {
  let off = (y * u_diff.z_stride + x) * 2u;
  let zw = (read_ref_z_u8(off) << 8u) | read_ref_z_u8(off + 1u);
  let exp_v = (zw >> 13u) & 7u;
  let mant = (zw >> 2u) & 0x7FFu;
  let base = 0x40000u - (0x40000u >> exp_v);
  let shift = select(6u - exp_v, 0u, exp_v >= 6u);
  let z18 = base + (mant << shift);
  return f32(z18) / 262144.0;
}

fn rgb_err(a: vec3<i32>, b: vec3<i32>) -> u32 {
  let d = abs(a - b);
  return u32(max(d.x, max(d.y, d.z)));
}

@compute @workgroup_size(8, 8, 1)
fn cs_mem_diff(@builtin(global_invocation_id) gid: vec3<u32>) {
  let x = gid.x;
  let y = gid.y;
  if (x >= u_diff.width || y >= u_diff.height) {
    return;
  }
  let c = textureLoad(cand_color, vec2<i32>(i32(x), i32(y)), 0);
  let cand_rgb = vec3<i32>(
    i32(clamp(round(c.r * 255.0), 0.0, 255.0)),
    i32(clamp(round(c.g * 255.0), 0.0, 255.0)),
    i32(clamp(round(c.b * 255.0), 0.0, 255.0)),
  );
  let r_rgb = ref_rgb(x, y);
  let err = rgb_err(cand_rgb, r_rgb);
  let packed_xy = (y << 16u) | x;

  if (err > u_diff.rgb_tol) {
    atomicAdd(&stats[0], 1u);
    atomicAdd(&stats[2], err);
    atomicMax(&stats[3], err);
    atomicMin(&stats[5], packed_xy);

    // 3x3 neighborhood check: ignore 1px triangle-edge rasterization jitter, count genuine interior mismatches.
    var min_nb = err;
    let x0 = select(0u, x - 1u, x > 0u);
    let y0 = select(0u, y - 1u, y > 0u);
    let x1 = min(x + 1u, u_diff.width - 1u);
    let y1 = min(y + 1u, u_diff.height - 1u);
    for (var ny = y0; ny <= y1; ny++) {
      for (var nx = x0; nx <= x1; nx++) {
        let nb_err = rgb_err(cand_rgb, ref_rgb(nx, ny));
        if (nb_err < min_nb) {
          min_nb = nb_err;
        }
      }
    }
    if (min_nb > u_diff.rgb_tol) {
      atomicAdd(&stats[1], 1u);
      atomicMin(&stats[4], packed_xy);
    }
  }

  if (u_diff.has_z != 0u) {
    let cand_z = textureLoad(cand_depth, vec2<i32>(i32(x), i32(y)), 0);
    let z_tol = f32(u_diff.z_tol_milli) / 10000.0;
    let dz = abs(cand_z - ref_z_norm(x, y));
    if (dz > z_tol) {
      var min_dz = dz;
      let x0 = select(0u, x - 1u, x > 0u);
      let y0 = select(0u, y - 1u, y > 0u);
      let x1 = min(x + 1u, u_diff.width - 1u);
      let y1 = min(y + 1u, u_diff.height - 1u);
      for (var ny = y0; ny <= y1; ny++) {
        for (var nx = x0; nx <= x1; nx++) {
          let ndz = abs(cand_z - ref_z_norm(nx, ny));
          if (ndz < min_dz) {
            min_dz = ndz;
          }
        }
      }
      if (min_dz > z_tol) {
        atomicAdd(&stats[6], 1u);
        atomicMin(&stats[7], packed_xy);
      }
    }
  }
}
"#;

struct TargetEntry {
    dram_addr: u32,
    w1x: u32,
    h1x: u32,
    pw: u32,
    ph: u32,
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    depth_tex: wgpu::Texture,
    depth_view: wgpu::TextureView,
    cleared: bool,
    depth_cleared: bool,
}

pub(crate) struct WgpuN64Runner {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    rdp_bgl: wgpu::BindGroupLayout,
    pres_bgl: wgpu::BindGroupLayout,
    diff_bgl: wgpu::BindGroupLayout,
    pipelines: [wgpu::RenderPipeline; 16],
    clear_depth_pipeline: wgpu::RenderPipeline,
    pres_pipeline: wgpu::RenderPipeline,
    diff_pipeline: wgpu::ComputePipeline,
    frame_uniform_buf: wgpu::Buffer,
    tmem_buf: wgpu::Buffer,
    draw_ops_buf: wgpu::Buffer,
    draw_ops_cap: usize,
    verts_buf: wgpu::Buffer,
    verts_cap: usize,
    lod_tiles_buf: wgpu::Buffer,
    lod_tiles_cap: usize,
    pres_uniform_buf: wgpu::Buffer,
    rdram_fb_buf: wgpu::Buffer,
    rdram_fb_cap: usize,
    diff_uniform_buf: wgpu::Buffer,
    ref_color_buf: wgpu::Buffer,
    ref_color_cap: usize,
    ref_z_buf: wgpu::Buffer,
    ref_z_cap: usize,
    diff_stats_buf: wgpu::Buffer,
    diff_readback_buf: wgpu::Buffer,
    sampler: wgpu::Sampler,
    dummy_view: wgpu::TextureView,
    dummy_depth_view: wgpu::TextureView,
    fb_copy_tex: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
    depth_copy_tex: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
    out_tex: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
    targets: HashMap<u32, TargetEntry>,
    scale: u32,
}

impl WgpuN64Runner {
    pub(crate) fn new(mjs_path: &Path, gpu_filter: Option<&str>) -> Result<Self, String> {
        let (wgsl_rdp, wgsl_pres) = extract_wgsl(mjs_path)?;
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = if let Some(filter) = gpu_filter {
            let needle = filter.to_ascii_lowercase();
            instance
                .enumerate_adapters(wgpu::Backends::all())
                .into_iter()
                .find(|a| a.get_info().name.to_ascii_lowercase().contains(&needle))
                .ok_or_else(|| format!("no wgpu adapter matching {filter:?}"))?
        } else {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            }))
            .map_err(|e| format!("wgpu request_adapter failed: {e}"))?
        };
        let adapter_name = adapter.get_info().name;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|e| format!("wgpu request_device failed: {e}"))?;

        let rdp_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("n64r-rdp"),
            source: wgpu::ShaderSource::Wgsl(wgsl_rdp.into()),
        });
        let pres_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("n64r-present"),
            source: wgpu::ShaderSource::Wgsl(wgsl_pres.into()),
        });

        let frame_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame-uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tmem_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tmem-cache"),
            size: (TMEM_CACHE_SLOTS * TMEM_BYTES) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let draw_ops_cap = 256 * N64R_DRAW_OP_BYTES;
        let draw_ops_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("draw-ops"),
            size: draw_ops_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let verts_cap = 4096 * N64R_VERTEX_BYTES;
        let verts_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("verts"),
            size: verts_cap as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let lod_tiles_cap = 64 * 128;
        let lod_tiles_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lod-tiles"),
            size: lod_tiles_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pres_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pres-uniforms"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let rdram_fb_cap = 640 * 480 * 4;
        let rdram_fb_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rdram-fb"),
            size: rdram_fb_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy-depth"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let dummy_depth_view = dummy_depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let rdp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rdp-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let rdp_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rdp-layout"),
            bind_group_layouts: &[&rdp_bgl],
            push_constant_ranges: &[],
        });

        let attrs = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 16,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: 32,
                shader_location: 2,
            },
        ];
        let vbl = wgpu::VertexBufferLayout {
            array_stride: N64R_VERTEX_BYTES as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &attrs,
        };

        let make_pipe = |key: usize| -> wgpu::RenderPipeline {
            let z_compare = (key & 1) != 0;
            let z_update = (key & 2) != 0;
            let blend = (key & 4) != 0;
            let decal = (key & 8) != 0;
            let blend_state = blend.then_some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("rdp-pipe"),
                layout: Some(&rdp_layout),
                vertex: wgpu::VertexState {
                    module: &rdp_mod,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: std::slice::from_ref(&vbl),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &rdp_mod,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: blend_state,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth24Plus,
                    depth_write_enabled: z_update,
                    depth_compare: if decal || !z_compare {
                        wgpu::CompareFunction::Always
                    } else {
                        wgpu::CompareFunction::LessEqual
                    },
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            })
        };
        let pipelines = std::array::from_fn(make_pipe);

        let clear_depth_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("clear-depth-pipe"),
            layout: Some(&rdp_layout),
            vertex: wgpu::VertexState {
                module: &rdp_mod,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: std::slice::from_ref(&vbl),
            },
            fragment: Some(wgpu::FragmentState {
                module: &rdp_mod,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let pres_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pres-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pres_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pres-layout"),
            bind_group_layouts: &[&pres_bgl],
            push_constant_ranges: &[],
        });
        let pres_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pres-pipe"),
            layout: Some(&pres_layout),
            vertex: wgpu::VertexState {
                module: &pres_mod,
                entry_point: Some("vs_present"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &pres_mod,
                entry_point: Some("fs_present"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let diff_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("n64r-mem-diff"),
            source: wgpu::ShaderSource::Wgsl(WGSL_MEM_DIFF.into()),
        });
        let diff_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diff-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let diff_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("diff-layout"),
            bind_group_layouts: &[&diff_bgl],
            push_constant_ranges: &[],
        });
        let diff_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("diff-pipe"),
            layout: Some(&diff_layout),
            module: &diff_mod,
            entry_point: Some("cs_mem_diff"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let diff_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diff-uniforms"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ref_color_cap = 640 * 480 * 4;
        let ref_color_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ref-color"),
            size: ref_color_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ref_z_cap = 640 * 480 * 2;
        let ref_z_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ref-z"),
            size: ref_z_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let diff_stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diff-stats"),
            size: 32,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let diff_readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diff-readback"),
            size: 32,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        Ok(Self {
            device,
            queue,
            adapter_name,
            rdp_bgl,
            pres_bgl,
            diff_bgl,
            pipelines,
            clear_depth_pipeline,
            pres_pipeline,
            diff_pipeline,
            frame_uniform_buf,
            tmem_buf,
            draw_ops_buf,
            draw_ops_cap,
            verts_buf,
            verts_cap,
            lod_tiles_buf,
            lod_tiles_cap,
            pres_uniform_buf,
            rdram_fb_buf,
            rdram_fb_cap,
            diff_uniform_buf,
            ref_color_buf,
            ref_color_cap,
            ref_z_buf,
            ref_z_cap,
            diff_stats_buf,
            diff_readback_buf,
            sampler,
            dummy_view,
            dummy_depth_view,
            fb_copy_tex: None,
            depth_copy_tex: None,
            out_tex: None,
            targets: HashMap::new(),
            scale: 1,
        })
    }

    pub(crate) fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub(crate) fn reset(&mut self) {
        self.targets.clear();
        self.scale = 1;
    }

    fn make_rdp_bg(
        &self,
        fb_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rdp-bg"),
            layout: &self.rdp_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.frame_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry { binding: 1, resource: self.tmem_buf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.draw_ops_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(fb_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: self.lod_tiles_buf.as_entire_binding(),
                },
            ],
        })
    }

    fn ensure_depth_copy(&mut self, pw: u32, ph: u32) {
        if let Some((w, h, _, _)) = &self.depth_copy_tex
            && *w == pw
            && *h == ph
        {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("n64-depth-copy"),
            size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.depth_copy_tex = Some((pw, ph, tex, view));
    }

    fn ensure_target(&mut self, addr: u32, w1x: u32, h1x: u32, scale: u32) {
        let pw = (w1x * scale).max(1);
        let ph = (h1x * scale).max(1);
        if let Some(t) = self.targets.get(&addr)
            && t.pw == pw
            && t.ph == ph
        {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("n64-target"),
            size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("n64-depth"),
            size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.targets.insert(
            addr,
            TargetEntry {
                dram_addr: addr,
                w1x,
                h1x,
                pw,
                ph,
                tex,
                view,
                depth_tex,
                depth_view,
                cleared: false,
                depth_cleared: false,
            },
        );
    }

    fn ensure_fb_copy(&mut self, pw: u32, ph: u32) {
        if let Some((w, h, _, _)) = &self.fb_copy_tex
            && *w == pw
            && *h == ph
        {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("n64-fb-copy"),
            size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.fb_copy_tex = Some((pw, ph, tex, view));
    }

    fn ensure_out_tex(&mut self, w: u32, h: u32) {
        if let Some((ow, oh, _, _)) = &self.out_tex
            && *ow == w
            && *oh == h
        {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("n64-out"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.out_tex = Some((w, h, tex, view));
    }

    fn find_vi_target_addr(&self, vi_origin: u32, vi_stride: u32) -> Option<u32> {
        if self.targets.contains_key(&vi_origin) {
            return Some(vi_origin);
        }
        let mut best = None;
        let mut best_diff = vi_stride.saturating_mul(8).saturating_add(1);
        for &addr in self.targets.keys() {
            if vi_origin >= addr && vi_origin - addr < best_diff {
                best_diff = vi_origin - addr;
                best = Some(addr);
            }
        }
        best
    }

    /// Executes an `"N64R"` packet on `wgpu`. When `readback` is true, also runs the VI present
    /// pass and returns the rendered RGBA8 pixels (`out_w * out_h * 4`).
    pub(crate) fn run_packet(
        &mut self,
        p: &ParsedN64r<'_>,
        readback: bool,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if p.reset_targets || p.scale != self.scale {
            self.targets.clear();
            self.scale = p.scale;
        }

        for &(slot, data) in &p.tmem_uploads {
            if (slot as usize) < TMEM_CACHE_SLOTS {
                self.queue.write_buffer(&self.tmem_buf, (slot as usize * TMEM_BYTES) as u64, data);
            }
        }

        if p.draw_ops_bytes.len() > self.draw_ops_cap {
            self.draw_ops_cap = (self.draw_ops_cap * 2).max(p.draw_ops_bytes.len());
            self.draw_ops_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("draw-ops"),
                size: self.draw_ops_cap as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !p.draw_ops_bytes.is_empty() {
            self.queue.write_buffer(&self.draw_ops_buf, 0, p.draw_ops_bytes);
        }

        if p.verts_bytes.len() > self.verts_cap {
            self.verts_cap = (self.verts_cap * 2).max(p.verts_bytes.len());
            self.verts_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("verts"),
                size: self.verts_cap as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !p.verts_bytes.is_empty() {
            self.queue.write_buffer(&self.verts_buf, 0, p.verts_bytes);
        }

        if p.lod_tiles_bytes.len() > self.lod_tiles_cap {
            self.lod_tiles_cap = (self.lod_tiles_cap * 2).max(p.lod_tiles_bytes.len());
            self.lod_tiles_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lod-tiles"),
                size: self.lod_tiles_cap as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !p.lod_tiles_bytes.is_empty() {
            self.queue.write_buffer(&self.lod_tiles_buf, 0, p.lod_tiles_bytes);
        }

        let target_addrs: Vec<u32> = p.targets.iter().map(|t| t.0).collect();
        for &(addr, w, h, _) in &p.targets {
            self.ensure_target(addr, w, h, p.scale);
        }

        let ops = &p.draw_ops_u32;
        let mut active_color_addr = target_addrs.first().copied();

        // Execute draw ops; flush per target dimension or self-copy transition cleanly.
        let mut i = 0usize;
        while i < p.draw_op_count as usize {
            let base = i * 28;
            let op_kind = ops[base];
            let target_idx = ops[base + 1] as usize;
            let flags = ops[base + 5];
            let fb_tex_idx = ops[base + 26] as usize;

            let target_addr = if op_kind == OP_CLEAR_DEPTH {
                let mut found = None;
                for j in (i + 1)..p.draw_op_count as usize {
                    if ops[j * 28] != OP_CLEAR_DEPTH {
                        found = target_addrs.get(ops[j * 28 + 1] as usize).copied();
                        break;
                    }
                }
                let Some(a) = found.or(active_color_addr) else {
                    i += 1;
                    continue;
                };
                for &ta in &target_addrs {
                    if ta != a
                        && let Some(te) = self.targets.get_mut(&ta)
                    {
                        te.depth_cleared = false;
                    }
                }
                a
            } else {
                let Some(&a) = target_addrs.get(target_idx) else {
                    i += 1;
                    continue;
                };
                active_color_addr = Some(a);
                a
            };

            let (tw1x, th1x, tpw, tph) = {
                let te = &self.targets[&target_addr];
                (te.w1x, te.h1x, te.pw, te.ph)
            };

            // Determine consecutive run of ops targeting the same `target_addr` & same FB-tex/decal mode.
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("rdp") });
            let use_fb = op_kind != OP_CLEAR_DEPTH && (flags & DRAW_FLAG_FB_TEX0) != 0;
            let use_decal = op_kind != OP_CLEAR_DEPTH && (flags & DRAW_FLAG_Z_DECAL) != 0;
            let mut run_end = i + 1;
            if !use_fb && !use_decal {
                while run_end < p.draw_op_count as usize {
                    let nb = run_end * 28;
                    let nk = ops[nb];
                    let nf = ops[nb + 5];
                    if nk == OP_CLEAR_DEPTH {
                        break;
                    }
                    if (nf & (DRAW_FLAG_FB_TEX0 | DRAW_FLAG_Z_DECAL)) != 0 {
                        break;
                    }
                    if target_addrs.get(ops[nb + 1] as usize).copied() != Some(target_addr) {
                        break;
                    }
                    run_end += 1;
                }
            }

            if use_decal {
                let need_clear = !self.targets[&target_addr].depth_cleared;
                if need_clear {
                    let (cl, dl) = {
                        let te = self.targets.get_mut(&target_addr).unwrap();
                        let cl = if te.cleared {
                            wgpu::LoadOp::Load
                        } else {
                            wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
                        };
                        te.cleared = true;
                        te.depth_cleared = true;
                        (cl, wgpu::LoadOp::Clear(1.0))
                    };
                    let te = &self.targets[&target_addr];
                    let _clr = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("n64-decal-clear"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &te.view,
                            resolve_target: None,
                            ops: wgpu::Operations { load: cl, store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &te.depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: dl,
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                }
                self.ensure_depth_copy(tpw, tph);
                let src_d = &self.targets[&target_addr].depth_tex;
                let dst_d = &self.depth_copy_tex.as_ref().unwrap().2;
                enc.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: src_d,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::DepthOnly,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: dst_d,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::DepthOnly,
                    },
                    wgpu::Extent3d { width: tpw, height: tph, depth_or_array_layers: 1 },
                );
            }

            let mut fb_self_copied = false;
            if use_fb
                && let Some(&src_addr) = target_addrs.get(fb_tex_idx)
                && src_addr == target_addr
            {
                self.ensure_fb_copy(tpw, tph);
                let src_tex = &self.targets[&src_addr].tex;
                let dst_tex = &self.fb_copy_tex.as_ref().unwrap().2;
                enc.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: src_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: dst_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d { width: tpw, height: tph, depth_or_array_layers: 1 },
                );
                fb_self_copied = true;
            }
            let fb_view = if use_fb {
                if fb_self_copied {
                    &self.fb_copy_tex.as_ref().unwrap().3
                } else if let Some(&src_addr) = target_addrs.get(fb_tex_idx) {
                    &self.targets[&src_addr].view
                } else {
                    &self.dummy_view
                }
            } else {
                &self.dummy_view
            };
            let depth_view_bind = if use_decal {
                &self.depth_copy_tex.as_ref().unwrap().3
            } else {
                &self.dummy_depth_view
            };
            let bg = self.make_rdp_bg(fb_view, depth_view_bind);

            let u_data: [f32; 4] = [tw1x as f32, th1x as f32, p.scale as f32, 0.0];
            let mut u_bytes = [0u8; 16];
            for (k, f) in u_data.iter().enumerate() {
                u_bytes[k * 4..k * 4 + 4].copy_from_slice(&f.to_le_bytes());
            }
            self.queue.write_buffer(&self.frame_uniform_buf, 0, &u_bytes);

            let (color_load, depth_load) = {
                let te = self.targets.get_mut(&target_addr).unwrap();
                let cl = if te.cleared {
                    wgpu::LoadOp::Load
                } else {
                    wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 })
                };
                let dl =
                    if te.depth_cleared { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(1.0) };
                te.cleared = true;
                te.depth_cleared = true;
                (cl, dl)
            };

            {
                let te = &self.targets[&target_addr];
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("n64-rdp-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &te.view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: color_load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &te.depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: depth_load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_bind_group(0, &bg, &[]);
                pass.set_vertex_buffer(0, self.verts_buf.slice(..));
                pass.set_viewport(0.0, 0.0, tpw as f32, tph as f32, 0.0, 1.0);

                for idx in i..run_end {
                    let b = idx * 28;
                    let k = ops[b];
                    let fv = ops[b + 2];
                    let vc = ops[b + 3];
                    let fl = ops[b + 5];
                    let sc0 = ops[b + 6];
                    let sc1 = ops[b + 7];
                    let sx0 = ((sc0 & 0xFFFF) * p.scale).min(tpw);
                    let sy0 = ((sc0 >> 16) * p.scale).min(tph);
                    let sx1 = ((sc1 & 0xFFFF) * p.scale).clamp(sx0, tpw);
                    let sy1 = ((sc1 >> 16) * p.scale).clamp(sy0, tph);
                    if sx1 <= sx0 || sy1 <= sy0 {
                        continue;
                    }
                    pass.set_scissor_rect(sx0, sy0, sx1 - sx0, sy1 - sy0);
                    if k == OP_CLEAR_DEPTH {
                        pass.set_pipeline(&self.clear_depth_pipeline);
                    } else {
                        let key = usize::from((fl & DRAW_FLAG_Z_COMPARE) != 0)
                            | (usize::from((fl & DRAW_FLAG_Z_UPDATE) != 0) << 1)
                            | (usize::from((fl & DRAW_FLAG_ALPHA_BLEND) != 0) << 2)
                            | (usize::from((fl & DRAW_FLAG_Z_DECAL) != 0) << 3);
                        pass.set_pipeline(&self.pipelines[key]);
                    }
                    pass.draw(fv..fv + vc, idx as u32..idx as u32 + 1);
                }
            }

            self.queue.submit([enc.finish()]);
            i = run_end;
        }

        if !readback {
            return None;
        }

        // Present pass + synchronous readback to RGBA8.
        let (out_w, out_h) = (p.out_w, p.out_h);
        self.ensure_out_tex(out_w, out_h);

        let mut pres_mode = 0u32;
        let mut vi_target_addr = None;
        let mut uv_scale_x = 1.0f32;
        let mut uv_scale_y = 1.0f32;
        let mut uv_off_x = 0.0f32;
        let mut uv_off_y = 0.0f32;

        if !p.vi_blank {
            if p.vi_from_rdram
                && let Some(fb) = p.rdram_fb
                && !fb.is_empty()
            {
                pres_mode = if p.vi_32bpp { 3 } else { 2 };
                uv_off_x = p.vi_x_off;
                if fb.len() > self.rdram_fb_cap {
                    self.rdram_fb_cap = (self.rdram_fb_cap * 2).max(fb.len());
                    self.rdram_fb_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("rdram-fb"),
                        size: self.rdram_fb_cap as u64,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                }
                self.queue.write_buffer(&self.rdram_fb_buf, 0, fb);
            } else if let Some(addr) = self.find_vi_target_addr(p.vi_origin, p.vi_stride) {
                let te = &self.targets[&addr];
                pres_mode = 1;
                vi_target_addr = Some(addr);
                let bpp = if p.vi_32bpp { 4u32 } else { 2u32 };
                let fb_row_bytes = (te.w1x * bpp).max(1);
                let row_step = ((p.vi_stride as f32 / te.w1x.max(1) as f32).round() as u32).max(1);
                let y_off = p.vi_origin.saturating_sub(te.dram_addr) / fb_row_bytes;
                uv_off_x = (p.vi_x_off / te.w1x.max(1) as f32).min(0.25);
                uv_off_y = (y_off as f32 / te.h1x.max(1) as f32).min(0.25);
                uv_scale_x = (p.vi_width as f32 / te.w1x.max(1) as f32).min(1.0 - uv_off_x);
                uv_scale_y =
                    ((p.vi_height * row_step) as f32 / te.h1x.max(1) as f32).min(1.0 - uv_off_y);
            }
        }

        let mut pres_bytes = [0u8; 48];
        let u32s = [
            pres_mode,
            p.vi_width,
            p.vi_height,
            p.vi_stride,
            out_w,
            out_h,
            u32::from(p.fxaa),
            u32::from(p.vi_gamma),
        ];
        for (k, w) in u32s.iter().enumerate() {
            pres_bytes[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        for (k, f) in [uv_scale_x, uv_scale_y, uv_off_x, uv_off_y].iter().enumerate() {
            pres_bytes[32 + k * 4..36 + k * 4].copy_from_slice(&f.to_le_bytes());
        }
        self.queue.write_buffer(&self.pres_uniform_buf, 0, &pres_bytes);

        let src_view = vi_target_addr.map(|a| &self.targets[&a].view).unwrap_or(&self.dummy_view);
        let pres_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pres-bg"),
            layout: &self.pres_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.pres_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.rdram_fb_buf.as_entire_binding(),
                },
            ],
        });

        let row_pitch = (out_w * 4).div_ceil(256) * 256;
        let readback_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(row_pitch) * u64::from(out_h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("present") });
        {
            let out_view = &self.out_tex.as_ref().unwrap().3;
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("n64-pres-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pres_pipeline);
            pass.set_bind_group(0, &pres_bg, &[]);
            pass.set_viewport(0.0, 0.0, out_w as f32, out_h as f32, 0.0, 1.0);
            pass.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.out_tex.as_ref().unwrap().2,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_pitch),
                    rows_per_image: Some(out_h),
                },
            },
            wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);

        let slice = readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv().ok()?.ok()?;

        let mapped = slice.get_mapped_range();
        let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];
        for y in 0..out_h as usize {
            let src_row = y * row_pitch as usize;
            let dst_row = y * out_w as usize * 4;
            rgba[dst_row..dst_row + out_w as usize * 4]
                .copy_from_slice(&mapped[src_row..src_row + out_w as usize * 4]);
        }
        drop(mapped);
        readback_buf.unmap();
        Some((out_w, out_h, rgba))
    }

    /// Reads back the last main GPU color target (`w1x >= 160 && h1x >= 120`) rendered by `p` as a
    /// linear 1x `"N64F"` feedback payload (16-byte LE header `[dram_addr, w, h, bpp]` + big-endian
    /// RGBA5551/RGBA8888 pixels), matching `WebGpuN64Renderer`'s async readback in `n64emu-gpu.mjs`.
    pub(crate) fn readback_n64f(&mut self, p: &ParsedN64r<'_>) -> Option<Vec<u8>> {
        if p.vi_blank || p.vi_from_rdram {
            return None;
        }
        let mut chosen = None;
        for &(dram_addr, w1x, h1x, fmt_sz) in &p.targets {
            if w1x >= 160 && h1x >= 120 && self.targets.contains_key(&dram_addr) {
                let bpp = if ((fmt_sz >> 4) & 3) == 3 { 4u32 } else { 2u32 };
                chosen = Some((dram_addr, w1x, h1x, bpp));
            }
        }
        let (dram_addr, rw, rh, bpp) = chosen?;
        self.ensure_out_tex(rw, rh);

        let mut pres_bytes = [0u8; 48];
        for (k, w) in [1u32, rw, rh, rw, rw, rh, 0, 0].iter().enumerate() {
            pres_bytes[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        for (k, f) in [1.0f32, 1.0f32, 0.0f32, 0.0f32].iter().enumerate() {
            pres_bytes[32 + k * 4..36 + k * 4].copy_from_slice(&f.to_le_bytes());
        }
        self.queue.write_buffer(&self.pres_uniform_buf, 0, &pres_bytes);

        let src_view = &self.targets[&dram_addr].view;
        let pres_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("n64f-rb-bg"),
            layout: &self.pres_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.pres_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.rdram_fb_buf.as_entire_binding(),
                },
            ],
        });

        let row_pitch = (rw * 4).div_ceil(256) * 256;
        let readback_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("n64f-rb-buf"),
            size: u64::from(row_pitch) * u64::from(rh),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("n64f-rb") });
        {
            let out_view = &self.out_tex.as_ref().unwrap().3;
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("n64f-rb-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pres_pipeline);
            pass.set_bind_group(0, &pres_bg, &[]);
            pass.set_viewport(0.0, 0.0, rw as f32, rh as f32, 0.0, 1.0);
            pass.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.out_tex.as_ref().unwrap().2,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_pitch),
                    rows_per_image: Some(rh),
                },
            },
            wgpu::Extent3d { width: rw, height: rh, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);

        let slice = readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv().ok()?.ok()?;

        let mapped = slice.get_mapped_range();
        let mut payload = Vec::with_capacity(16 + (rw * rh * bpp) as usize);
        for w in [dram_addr, rw, rh, bpp] {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        for y in 0..rh as usize {
            let src = y * row_pitch as usize;
            if bpp == 4 {
                payload.extend_from_slice(&mapped[src..src + rw as usize * 4]);
            } else {
                for x in 0..rw as usize {
                    let s = src + x * 4;
                    let r5 = u16::from(mapped[s] >> 3);
                    let g5 = u16::from(mapped[s + 1] >> 3);
                    let b5 = u16::from(mapped[s + 2] >> 3);
                    let px = (r5 << 11) | (g5 << 6) | (b5 << 1) | 1;
                    payload.extend_from_slice(&px.to_be_bytes());
                }
            }
        }
        drop(mapped);
        readback_buf.unmap();
        Some(payload)
    }

    /// Runs the 1x GPU-side memory & depth comparator (`WGSL_MEM_DIFF`) against exact `n64-rdp`
    /// RDRAM color and Z-buffer bytes, reading back only a 32-byte atomic summary.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mem_diff_1x(
        &mut self,
        target_addr: u32,
        ref_rdram: &[u8],
        color_addr: u32,
        width: u32,
        height: u32,
        color_size: u32,
        z_addr: Option<u32>,
        rgb_tol: u32,
        z_tol_milli: u32,
    ) -> Option<MemDiffStats> {
        let te = self.targets.get(&target_addr)?;
        let cmp_w = width.min(te.pw);
        let cmp_h = height.min(te.ph);
        if cmp_w == 0 || cmp_h == 0 {
            return None;
        }
        let bpp = match color_size {
            3 => 4usize,
            1 => 1usize,
            _ => 2usize,
        };
        let color_start = (color_addr & 0x00FF_FFFF) as usize;
        let color_bytes = cmp_w as usize * cmp_h as usize * bpp;
        if color_start + color_bytes > ref_rdram.len() {
            return None;
        }
        let color_aligned = (color_bytes + 3) & !3;
        if color_aligned > self.ref_color_cap {
            self.ref_color_cap = (self.ref_color_cap * 2).max(color_aligned);
            self.ref_color_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ref-color"),
                size: self.ref_color_cap as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if color_aligned == color_bytes {
            self.queue.write_buffer(
                &self.ref_color_buf,
                0,
                &ref_rdram[color_start..color_start + color_bytes],
            );
        } else {
            let mut padded = vec![0u8; color_aligned];
            padded[..color_bytes]
                .copy_from_slice(&ref_rdram[color_start..color_start + color_bytes]);
            self.queue.write_buffer(&self.ref_color_buf, 0, &padded);
        }

        let mut has_z = 0u32;
        if let Some(za) = z_addr {
            let z_start = (za & 0x00FF_FFFF) as usize;
            let z_bytes = cmp_w as usize * cmp_h as usize * 2;
            if z_start + z_bytes <= ref_rdram.len() {
                let z_aligned = (z_bytes + 3) & !3;
                if z_aligned > self.ref_z_cap {
                    self.ref_z_cap = (self.ref_z_cap * 2).max(z_aligned);
                    self.ref_z_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("ref-z"),
                        size: self.ref_z_cap as u64,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                }
                if z_aligned == z_bytes {
                    self.queue.write_buffer(
                        &self.ref_z_buf,
                        0,
                        &ref_rdram[z_start..z_start + z_bytes],
                    );
                } else {
                    let mut padded = vec![0u8; z_aligned];
                    padded[..z_bytes].copy_from_slice(&ref_rdram[z_start..z_start + z_bytes]);
                    self.queue.write_buffer(&self.ref_z_buf, 0, &padded);
                }
                has_z = 1;
            }
        }

        let u_words = [cmp_w, cmp_h, color_size, has_z, rgb_tol, cmp_w, z_tol_milli, 0u32];
        let mut u_bytes = [0u8; 32];
        for (k, w) in u_words.iter().enumerate() {
            u_bytes[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        self.queue.write_buffer(&self.diff_uniform_buf, 0, &u_bytes);

        let init_stats = [0u32, 0, 0, 0, u32::MAX, u32::MAX, 0, u32::MAX];
        let mut init_bytes = [0u8; 32];
        for (k, w) in init_stats.iter().enumerate() {
            init_bytes[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        self.queue.write_buffer(&self.diff_stats_buf, 0, &init_bytes);

        let te = &self.targets[&target_addr];
        let diff_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("diff-bg"),
            layout: &self.diff_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.diff_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&te.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&te.depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.ref_color_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry { binding: 4, resource: self.ref_z_buf.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: self.diff_stats_buf.as_entire_binding(),
                },
            ],
        });

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("mem-diff") });
        {
            let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("mem-diff-pass"),
                timestamp_writes: None,
            });
            cpass.set_pipeline(&self.diff_pipeline);
            cpass.set_bind_group(0, &diff_bg, &[]);
            cpass.dispatch_workgroups(cmp_w.div_ceil(8), cmp_h.div_ceil(8), 1);
        }
        enc.copy_buffer_to_buffer(&self.diff_stats_buf, 0, &self.diff_readback_buf, 0, 32);
        self.queue.submit([enc.finish()]);

        let slice = self.diff_readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv().ok()?.ok()?;

        let mapped = slice.get_mapped_range();
        let mut out = [0u32; 8];
        for (k, slot) in out.iter_mut().enumerate() {
            *slot = u32::from_le_bytes(mapped[k * 4..k * 4 + 4].try_into().unwrap());
        }
        drop(mapped);
        self.diff_readback_buf.unmap();

        let unpack_xy = |v: u32| (v != u32::MAX).then_some((v & 0xFFFF, v >> 16));
        Some(MemDiffStats {
            total_pixels: cmp_w * cmp_h,
            total_bad_rgb: out[0],
            interior_bad_rgb: out[1],
            sum_rgb_err: out[2],
            max_rgb_err: out[3],
            first_interior_xy: unpack_xy(out[4]),
            first_any_xy: unpack_xy(out[5]),
            interior_bad_z: out[6],
            first_bad_z_xy: unpack_xy(out[7]),
        })
    }

    /// Reads back a single RGBA8 pixel `(x, y)` from a rendered 1x GPU target for bisect diagnostics.
    pub(crate) fn read_pixel_1x(&self, target_addr: u32, x: u32, y: u32) -> Option<[u8; 4]> {
        let te = self.targets.get(&target_addr)?;
        if x >= te.pw || y >= te.ph {
            return None;
        }
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("px-readback"),
            size: 256,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("px-rb") });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &te.tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv().ok()?.ok()?;
        let mapped = slice.get_mapped_range();
        let px = [mapped[0], mapped[1], mapped[2], mapped[3]];
        drop(mapped);
        buf.unmap();
        Some(px)
    }

    /// Reads the entire 1x RGBA8 target texture back for visual triptych inspection.
    pub(crate) fn read_target_rgba_1x(&self, target_addr: u32, w: u32, h: u32) -> Option<Vec<u8>> {
        let te = self.targets.get(&target_addr)?;
        let rw = w.min(te.pw);
        let rh = h.min(te.ph);
        if rw == 0 || rh == 0 {
            return None;
        }
        let bpr = (rw * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("target-1x-rb"),
            size: u64::from(bpr) * u64::from(rh),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("t1x-rb") });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &te.tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: Some(rh),
                },
            },
            wgpu::Extent3d { width: rw, height: rh, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv().ok()?.ok()?;
        let mapped = slice.get_mapped_range();
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..rh as usize {
            let src = y * bpr as usize;
            let dst = y * (w as usize) * 4;
            out[dst..dst + (rw as usize) * 4]
                .copy_from_slice(&mapped[src..src + (rw as usize) * 4]);
        }
        drop(mapped);
        buf.unmap();
        Some(out)
    }
}
