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
    pub(crate) tmem_uploads: Vec<(u32, &'a [u8])>,
    pub(crate) targets: Vec<(u32, u32, u32, u32)>,
    pub(crate) draw_op_count: u32,
    pub(crate) draw_ops_bytes: &'a [u8],
    pub(crate) draw_ops_u32: Vec<u32>,
    pub(crate) vertex_count: u32,
    pub(crate) verts_bytes: &'a [u8],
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
        tmem_uploads,
        targets,
        draw_op_count,
        draw_ops_bytes,
        draw_ops_u32,
        vertex_count,
        verts_bytes,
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

struct TargetEntry {
    dram_addr: u32,
    w1x: u32,
    h1x: u32,
    pw: u32,
    ph: u32,
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    _depth_tex: wgpu::Texture,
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
    pipelines: [wgpu::RenderPipeline; 8],
    clear_depth_pipeline: wgpu::RenderPipeline,
    pres_pipeline: wgpu::RenderPipeline,
    frame_uniform_buf: wgpu::Buffer,
    tmem_buf: wgpu::Buffer,
    draw_ops_buf: wgpu::Buffer,
    draw_ops_cap: usize,
    verts_buf: wgpu::Buffer,
    verts_cap: usize,
    pres_uniform_buf: wgpu::Buffer,
    rdram_fb_buf: wgpu::Buffer,
    rdram_fb_cap: usize,
    sampler: wgpu::Sampler,
    dummy_view: wgpu::TextureView,
    fb_copy_tex: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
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
                    depth_compare: if z_compare {
                        wgpu::CompareFunction::LessEqual
                    } else {
                        wgpu::CompareFunction::Always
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

        Ok(Self {
            device,
            queue,
            adapter_name,
            rdp_bgl,
            pres_bgl,
            pipelines,
            clear_depth_pipeline,
            pres_pipeline,
            frame_uniform_buf,
            tmem_buf,
            draw_ops_buf,
            draw_ops_cap,
            verts_buf,
            verts_cap,
            pres_uniform_buf,
            rdram_fb_buf,
            rdram_fb_cap,
            sampler,
            dummy_view,
            fb_copy_tex: None,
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

    fn make_rdp_bg(&self, fb_view: &wgpu::TextureView) -> wgpu::BindGroup {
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
            ],
        })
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
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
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
                _depth_tex: depth_tex,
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

            // Determine consecutive run of ops targeting the same `target_addr` & same FB-tex mode.
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("rdp") });
            let use_fb = op_kind != OP_CLEAR_DEPTH && (flags & DRAW_FLAG_FB_TEX0) != 0;
            let mut run_end = i + 1;
            if !use_fb {
                while run_end < p.draw_op_count as usize {
                    let nb = run_end * 28;
                    let nk = ops[nb];
                    let nf = ops[nb + 5];
                    if nk == OP_CLEAR_DEPTH {
                        break;
                    }
                    if (nf & DRAW_FLAG_FB_TEX0) != 0 {
                        break;
                    }
                    if target_addrs.get(ops[nb + 1] as usize).copied() != Some(target_addr) {
                        break;
                    }
                    run_end += 1;
                }
            }

            let bg = if use_fb {
                if let Some(&src_addr) = target_addrs.get(fb_tex_idx) {
                    if src_addr == target_addr {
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
                        self.make_rdp_bg(&self.fb_copy_tex.as_ref().unwrap().3)
                    } else {
                        self.make_rdp_bg(&self.targets[&src_addr].view)
                    }
                } else {
                    self.make_rdp_bg(&self.dummy_view)
                }
            } else {
                self.make_rdp_bg(&self.dummy_view)
            };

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
                            | (usize::from((fl & DRAW_FLAG_ALPHA_BLEND) != 0) << 2);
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
        let mut uv_off_y = 0.0f32;

        if !p.vi_blank {
            if p.vi_from_rdram
                && let Some(fb) = p.rdram_fb
                && !fb.is_empty()
            {
                pres_mode = if p.vi_32bpp { 3 } else { 2 };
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
                uv_off_y = (y_off as f32 / te.h1x.max(1) as f32).min(0.25);
                uv_scale_x = (p.vi_width as f32 / te.w1x.max(1) as f32).min(1.0);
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
        for (k, f) in [uv_scale_x, uv_scale_y, 0.0f32, uv_off_y].iter().enumerate() {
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
}
