//! Shaders and pipelines: one large shader that can draw every state, and one made for each state, which takes over when it is compiled.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `render/rt64_raster_shader.cpp`, `render/rt64_raster_shader_cache.cpp` and
//! `render/rt64_shader_library.cpp`.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use ash::vk;

use super::vk::{Context, Device, error};
use crate::Error;
use crate::modes::{Combine, Cycle, Flags, Modes};
use crate::workload::Vertex;

macro_rules! shader {
    ($name:literal) => {
        include_bytes!(concat!("../../shaders/spv/", $name, ".spv"))
    };
}

/// Every compiled shader, by its file's name.
pub(crate) const SHADERS: [(&str, &[u8]); 15] = [
    ("raster_vert", shader!("raster_vert")),
    ("raster_frag", shader!("raster_frag")),
    ("raster_spec_vert", shader!("raster_spec_vert")),
    ("raster_spec_frag", shader!("raster_spec_frag")),
    ("noise_frag", shader!("noise_frag")),
    ("screen_vert", shader!("screen_vert")),
    ("memory_color_frag", shader!("memory_color_frag")),
    ("memory_depth_frag", shader!("memory_depth_frag")),
    ("copy_color_frag", shader!("copy_color_frag")),
    ("copy_depth_frag", shader!("copy_depth_frag")),
    ("color_to_depth_frag", shader!("color_to_depth_frag")),
    ("depth_to_color_frag", shader!("depth_to_color_frag")),
    ("reinterpret_frag", shader!("reinterpret_frag")),
    ("video_frag", shader!("video_frag")),
    ("decode_comp", shader!("decode_comp")),
];

/// Constants that a pipeline can be pushed: 32 bytes and more fit in every one of our shaders, and 128 are always there.
const PUSH_BYTES: u32 = 64;

/// What the fixed parts of the GPU do for a draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Fixed {
    compare: bool,
    write: bool,
    alpha_blend: bool,
    coverage_adds: bool,
}

/// All that a shader for one state is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub modes: Modes,
    pub combine: Combine,
    pub flags: u32,
}

impl Key {
    pub fn new(modes: Modes, combine: Combine, flags: Flags) -> Key {
        Key { modes, combine, flags: flags.bits() }
    }

    fn fixed(&self) -> Fixed {
        let draws = self.modes.cycle() != Cycle::Copy;
        Fixed {
            // A decal is compared in the shader, and its depth is there already.
            compare: draws && self.modes.depth_compare() && !self.modes.decal(),
            write: draws && self.modes.depth_update() && !self.modes.decal(),
            alpha_blend: draws && self.modes.uses_alpha_blend(),
            coverage_adds: self.modes.coverage_adds(),
        }
    }
}

/// A step over a whole image or a part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    MemoryColor,
    MemoryDepth,
    CopyColor,
    CopyDepth,
    ColorToDepth,
    DepthToColor,
    Reinterpret,
    Video,
}

const EFFECTS: [(Effect, &str); 8] = [
    (Effect::MemoryColor, "memory_color_frag"),
    (Effect::MemoryDepth, "memory_depth_frag"),
    (Effect::CopyColor, "copy_color_frag"),
    (Effect::CopyDepth, "copy_depth_frag"),
    (Effect::ColorToDepth, "color_to_depth_frag"),
    (Effect::DepthToColor, "depth_to_color_frag"),
    (Effect::Reinterpret, "reinterpret_frag"),
    (Effect::Video, "video_frag"),
];

/// What pipelines are made from. It outlives the threads that make them.
#[derive(Debug)]
struct Parts {
    device: Arc<Device>,
    shaders: HashMap<&'static str, vk::ShaderModule>,
    samplers: Vec<vk::Sampler>,
    set_layouts: Vec<vk::DescriptorSetLayout>,
    layouts: Vec<vk::PipelineLayout>,
    passes: Vec<vk::RenderPass>,
    cache: vk::PipelineCache,
    /// Every pipeline that was made.
    made: Mutex<Vec<vk::Pipeline>>,
}

impl Drop for Parts {
    fn drop(&mut self) {
        let raw = &self.device.raw;
        let made = self.made.get_mut().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the renderer waited for the GPU, and no thread makes pipelines any more.
        unsafe {
            made.drain(..).for_each(|p| raw.destroy_pipeline(p, None));
            raw.destroy_pipeline_cache(self.cache, None);
            self.passes.drain(..).for_each(|p| raw.destroy_render_pass(p, None));
            self.layouts.drain(..).for_each(|l| raw.destroy_pipeline_layout(l, None));
            self.set_layouts.drain(..).for_each(|l| raw.destroy_descriptor_set_layout(l, None));
            self.samplers.drain(..).for_each(|s| raw.destroy_sampler(s, None));
            self.shaders.drain().for_each(|(_, s)| raw.destroy_shader_module(s, None));
        }
    }
}

/// How a pipeline blends: nothing, or factors for the color and the alpha.
#[derive(Clone, Copy)]
enum Blend {
    Raster(Fixed),
    Add,
    Subtract,
    Copy,
}

impl Blend {
    fn state(self) -> vk::PipelineColorBlendAttachmentState {
        use vk::BlendFactor as F;
        let blend = |color: [F; 2], alpha: [F; 2], op| {
            vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(color[0])
                .dst_color_blend_factor(color[1])
                .color_blend_op(op)
                .src_alpha_blend_factor(alpha[0])
                .dst_alpha_blend_factor(alpha[1])
                .alpha_blend_op(op)
        };
        let state = match self {
            Blend::Copy => vk::PipelineColorBlendAttachmentState::default(),
            Blend::Add => blend([F::ONE; 2], [F::ONE; 2], vk::BlendOp::ADD),
            Blend::Subtract => blend([F::ONE; 2], [F::ONE; 2], vk::BlendOp::REVERSE_SUBTRACT),
            Blend::Raster(f) if !f.alpha_blend && !f.coverage_adds => {
                vk::PipelineColorBlendAttachmentState::default()
            }
            Blend::Raster(f) => blend(
                if f.alpha_blend {
                    [F::SRC1_ALPHA, F::ONE_MINUS_SRC1_ALPHA]
                } else {
                    [F::ONE, F::ZERO]
                },
                [F::ONE, if f.coverage_adds { F::ONE } else { F::ZERO }],
                vk::BlendOp::ADD,
            ),
        };
        state.color_write_mask(vk::ColorComponentFlags::RGBA)
    }
}

/// A pipeline that draws.
struct Graphics<'a> {
    vertex: &'a str,
    fragment: &'a str,
    /// The values of the shaders' constants.
    constants: &'a [u32],
    layout: vk::PipelineLayout,
    pass: vk::RenderPass,
    vertices: bool,
    blend: Option<Blend>,
    /// Compares and writes depth.
    depth: Option<(vk::CompareOp, bool)>,
}

fn attachment(format: vk::Format, layout: vk::ImageLayout) -> vk::AttachmentDescription {
    vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::LOAD)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(layout)
        .final_layout(layout)
}

/// The passes, by what they draw into. Those with the same formats can use each other's pipelines.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Pass {
    ColorAndDepth,
    /// Depth is only read.
    ColorOverDepth,
    Color,
    Depth,
    /// 8 bits for each channel.
    Picture,
}

/// The layouts of descriptor sets.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SetKind {
    Draw,
    Textures,
    Surface,
    Effect,
}

impl Parts {
    fn new(device: &Arc<Device>) -> Result<Parts, Error> {
        // What was made is destroyed with it, also when the rest fails.
        let mut parts = Parts {
            device: device.clone(),
            shaders: HashMap::new(),
            samplers: Vec::new(),
            set_layouts: Vec::new(),
            layouts: Vec::new(),
            passes: Vec::new(),
            cache: vk::PipelineCache::null(),
            made: Mutex::new(Vec::new()),
        };
        let raw = &device.raw;
        for (name, bytes) in SHADERS {
            let words: Vec<u32> =
                bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
            let info = vk::ShaderModuleCreateInfo::default().code(&words);
            // SAFETY: the words are SPIR-V that `spirv-val` passed.
            let shader = unsafe { raw.create_shader_module(&info, None) }.context("no shader")?;
            parts.shaders.insert(name, shader);
        }
        parts.samplers(device)?;
        parts.set_layouts(device)?;
        parts.pipeline_layouts(device)?;
        parts.passes(device)?;
        // SAFETY: an empty cache.
        parts.cache =
            unsafe { raw.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None) }
                .context("no pipeline cache")?;
        Ok(parts)
    }

    /// The nine for tiles, as `shaders/sampler.glsl` numbers them, and the one for pictures.
    fn samplers(&mut self, device: &Device) -> Result<(), Error> {
        use vk::SamplerAddressMode as M;
        let modes = [M::REPEAT, M::MIRRORED_REPEAT, M::CLAMP_TO_EDGE];
        for i in 0..10 {
            let (u, v, filter) = if i < 9 {
                (modes[i / 3], modes[i % 3], vk::Filter::NEAREST)
            } else {
                (M::CLAMP_TO_EDGE, M::CLAMP_TO_EDGE, vk::Filter::LINEAR)
            };
            let info = vk::SamplerCreateInfo::default()
                .mag_filter(filter)
                .min_filter(filter)
                .address_mode_u(u)
                .address_mode_v(v)
                .address_mode_w(M::CLAMP_TO_EDGE);
            // SAFETY: the values are valid ones, and need no feature.
            let sampler =
                unsafe { device.raw.create_sampler(&info, None) }.context("no sampler")?;
            self.samplers.push(sampler);
        }
        Ok(())
    }

    fn set_layouts(&mut self, device: &Device) -> Result<(), Error> {
        use vk::{DescriptorType as T, ShaderStageFlags as S};
        let binding = |i, ty, count, stages| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i)
                .descriptor_type(ty)
                .descriptor_count(count)
                .stage_flags(stages)
        };
        let samplers = self.samplers.clone();
        let mut draw: Vec<_> =
            (0..5).map(|i| binding(i, T::STORAGE_BUFFER, 1, S::VERTEX | S::FRAGMENT)).collect();
        draw.extend((0..9).map(|i| {
            binding(5 + i, T::SAMPLER, 1, S::FRAGMENT)
                .immutable_samplers(&samplers[i as usize..=i as usize])
        }));
        let textures = [binding(0, T::SAMPLED_IMAGE, device.textures, S::FRAGMENT)];
        let surface = [binding(0, T::SAMPLED_IMAGE, 1, S::FRAGMENT)];
        let either = S::FRAGMENT | S::COMPUTE;
        let effect = [
            binding(0, T::SAMPLED_IMAGE, 1, S::FRAGMENT),
            binding(1, T::STORAGE_BUFFER, 1, either),
            binding(2, T::STORAGE_IMAGE, 1, S::COMPUTE),
            binding(3, T::SAMPLER, 1, S::FRAGMENT).immutable_samplers(&samplers[9..10]),
        ];
        // In the order of `SetKind`.
        for bindings in [&draw[..], &textures, &surface, &effect] {
            let flags = [vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING];
            let mut binding_flags =
                vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&flags);
            let mut info = vk::DescriptorSetLayoutCreateInfo::default().bindings(bindings);
            if self.set_layouts.len() == SetKind::Textures as usize {
                info = info
                    .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
                    .push_next(&mut binding_flags);
            }
            // SAFETY: the bindings are within the limits, and the features that the flags need are on.
            let layout = unsafe { device.raw.create_descriptor_set_layout(&info, None) }
                .context("no descriptor layout")?;
            self.set_layouts.push(layout);
        }
        Ok(())
    }

    fn pipeline_layouts(&mut self, device: &Device) -> Result<(), Error> {
        let range =
            |stages| [vk::PushConstantRange::default().stage_flags(stages).size(PUSH_BYTES)];
        for (sets, stages) in [(0..3, DRAW_STAGES), (3..4, EFFECT_STAGES)] {
            let ranges = range(stages);
            let info = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&self.set_layouts[sets])
                .push_constant_ranges(&ranges);
            // SAFETY: the set layouts are valid.
            let layout = unsafe { device.raw.create_pipeline_layout(&info, None) }
                .context("no pipeline layout")?;
            self.layouts.push(layout);
        }
        Ok(())
    }

    fn passes(&mut self, device: &Device) -> Result<(), Error> {
        use vk::ImageLayout as L;
        let target = L::COLOR_ATTACHMENT_OPTIMAL;
        let depth = |layout| attachment(vk::Format::D32_SFLOAT, layout);
        let color = attachment(device.color_format, target);
        let picture = attachment(vk::Format::R8G8B8A8_UNORM, target);
        // In the order of `Pass`.
        let passes: [(&[vk::AttachmentDescription], bool, Option<L>); 5] = [
            (
                &[color, depth(L::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)],
                true,
                Some(L::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            ),
            (
                &[color, depth(L::DEPTH_STENCIL_READ_ONLY_OPTIMAL)],
                true,
                Some(L::DEPTH_STENCIL_READ_ONLY_OPTIMAL),
            ),
            (&[color], true, None),
            (
                &[depth(L::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)],
                false,
                Some(L::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            ),
            (&[picture], true, None),
        ];
        for (attachments, color, depth) in passes {
            let colors = [vk::AttachmentReference { attachment: 0, layout: target }];
            let depth = depth
                .map(|layout| vk::AttachmentReference { attachment: u32::from(color), layout });
            let mut subpass = vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(&colors[..usize::from(color)]);
            if let Some(depth) = &depth {
                subpass = subpass.depth_stencil_attachment(depth);
            }
            let subpasses = [subpass];
            let info =
                vk::RenderPassCreateInfo::default().attachments(attachments).subpasses(&subpasses);
            // SAFETY: the references are to the attachments, which have formats for them.
            let pass = unsafe { device.raw.create_render_pass(&info, None) }.context("no pass")?;
            self.passes.push(pass);
        }
        Ok(())
    }

    fn graphics(&self, p: &Graphics) -> Result<vk::Pipeline, Error> {
        let constants: Vec<u8> = p.constants.iter().flat_map(|c| c.to_ne_bytes()).collect();
        let entries: Vec<_> = (0..p.constants.len() as u32)
            .map(|i| vk::SpecializationMapEntry { constant_id: i, offset: i * 4, size: 4 })
            .collect();
        let special = vk::SpecializationInfo::default().map_entries(&entries).data(&constants);
        let stage = |stage, name| {
            vk::PipelineShaderStageCreateInfo::default()
                .stage(stage)
                .module(self.shaders[name])
                .name(c"main")
                .specialization_info(&special)
        };
        let stages = [
            stage(vk::ShaderStageFlags::VERTEX, p.vertex),
            stage(vk::ShaderStageFlags::FRAGMENT, p.fragment),
        ];
        let bindings = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: Vertex::FLOATS as u32 * 4,
            input_rate: vk::VertexInputRate::VERTEX,
        }];
        let input = |location, format, offset| vk::VertexInputAttributeDescription {
            location,
            binding: 0,
            format,
            offset,
        };
        let attributes = [
            input(0, vk::Format::R32G32B32A32_SFLOAT, 0),
            input(1, vk::Format::R32G32_SFLOAT, 16),
            input(2, vk::Format::R32G32B32A32_SFLOAT, 24),
        ];
        let mut vertices = vk::PipelineVertexInputStateCreateInfo::default();
        if p.vertices {
            vertices = vertices
                .vertex_binding_descriptions(&bindings)
                .vertex_attribute_descriptions(&attributes);
        }
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport =
            vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            // The RSP cut triangles off already, so nothing is cut at the near plane here.
            .depth_clamp_enable(p.vertices)
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let (compare, write) = p.depth.unwrap_or((vk::CompareOp::ALWAYS, false));
        let depth = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(p.depth.is_some())
            .depth_compare_op(compare)
            .depth_write_enable(write);
        let blends = [p.blend.unwrap_or(Blend::Copy).state()];
        let blend = vk::PipelineColorBlendStateCreateInfo::default()
            .attachments(&blends[..usize::from(p.blend.is_some())]);
        let dynamic = vk::PipelineDynamicStateCreateInfo::default()
            .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertices)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .depth_stencil_state(&depth)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(p.layout)
            .render_pass(p.pass);
        // SAFETY: the shaders fit the layout, the vertices and the pass, and the features that are used are on. The cache locks itself.
        let made = unsafe { self.device.raw.create_graphics_pipelines(self.cache, &[info], None) };
        self.keep(made)
    }

    fn compute(&self, name: &str) -> Result<vk::Pipeline, Error> {
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(self.shaders[name])
            .name(c"main");
        let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(self.layouts[1]);
        // SAFETY: the shader fits the layout.
        let made = unsafe { self.device.raw.create_compute_pipelines(self.cache, &[info], None) };
        self.keep(made)
    }

    fn keep(
        &self,
        made: Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>,
    ) -> Result<vk::Pipeline, Error> {
        match made {
            Ok(pipelines) => {
                self.made
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&pipelines);
                Ok(pipelines[0])
            }
            // A pipeline that was not made is null.
            Err((_, e)) => Err(error("no pipeline", e)),
        }
    }

    fn raster(&self, fixed: Fixed, key: Option<&Key>) -> Result<vk::Pipeline, Error> {
        let constants =
            key.map(|k| [k.modes.low, k.modes.high, k.combine.low, k.combine.high, k.flags]);
        self.graphics(&Graphics {
            vertex: if key.is_some() { "raster_spec_vert" } else { "raster_vert" },
            fragment: if key.is_some() { "raster_spec_frag" } else { "raster_frag" },
            constants: constants.as_ref().map_or(&[], |c| c),
            layout: self.layouts[0],
            pass: self.passes[Pass::ColorAndDepth as usize],
            vertices: true,
            blend: Some(Blend::Raster(fixed)),
            depth: Some((
                if fixed.compare { vk::CompareOp::LESS } else { vk::CompareOp::ALWAYS },
                fixed.write,
            )),
        })
    }

    fn make(&self, job: &Job) -> Result<vk::Pipeline, Error> {
        match job {
            Job::Any(fixed) => self.raster(*fixed, None),
            Job::Special(key) => self.raster(key.fixed(), Some(key)),
        }
    }
}

pub(crate) const DRAW_STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);
pub(crate) const EFFECT_STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::FRAGMENT.as_raw() | vk::ShaderStageFlags::COMPUTE.as_raw(),
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Job {
    /// The large shader.
    Any(Fixed),
    /// A shader for one state.
    Special(Key),
}

#[derive(Debug)]
pub(crate) struct Pipelines {
    parts: Arc<Parts>,
    /// What was asked for, with the pipeline once it is there.
    known: HashMap<Job, Option<vk::Pipeline>>,
    jobs: Option<Sender<Job>>,
    done: Receiver<(Job, Result<vk::Pipeline, Error>)>,
    threads: Vec<JoinHandle<()>>,
    /// The threads leave what is still to do.
    stop: Arc<AtomicBool>,
    effects: Vec<vk::Pipeline>,
    noise: [vk::Pipeline; 2],
    decode: vk::Pipeline,
}

impl Pipelines {
    pub fn new(device: &Arc<Device>) -> Result<Pipelines, Error> {
        let parts = Arc::new(Parts::new(device)?);
        let mut effects = Vec::new();
        for (effect, fragment) in EFFECTS {
            let pass = match effect {
                Effect::MemoryDepth | Effect::CopyDepth | Effect::ColorToDepth => Pass::Depth,
                Effect::Video => Pass::Picture,
                _ => Pass::Color,
            };
            let depth = matches!(pass, Pass::Depth);
            effects.push(parts.graphics(&Graphics {
                vertex: "screen_vert",
                fragment,
                constants: &[],
                layout: parts.layouts[1],
                pass: parts.passes[pass as usize],
                vertices: false,
                blend: (!depth).then_some(Blend::Copy),
                depth: depth.then_some((vk::CompareOp::ALWAYS, true)),
            })?);
        }
        let noise = |constants, blend| {
            parts.graphics(&Graphics {
                vertex: "raster_vert",
                fragment: "noise_frag",
                constants,
                layout: parts.layouts[0],
                pass: parts.passes[Pass::ColorAndDepth as usize],
                vertices: true,
                blend: Some(blend),
                depth: Some((vk::CompareOp::ALWAYS, false)),
            })
        };
        let noise = [noise(&[0], Blend::Add)?, noise(&[1], Blend::Subtract)?];
        let decode = parts.compute("decode_comp")?;

        let (jobs, todo) = channel::<Job>();
        let (finished, done) = channel();
        let todo = Arc::new(Mutex::new(todo));
        // One processor is left for the console.
        let count = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4));
        let mut threads = Vec::new();
        let stop = Arc::new(AtomicBool::new(false));
        for _ in 0..count {
            let (parts, todo, finished) = (parts.clone(), todo.clone(), finished.clone());
            let stop = stop.clone();
            let thread =
                std::thread::Builder::new().name("n64-raster-shaders".into()).spawn(move || {
                    loop {
                        // The lock is held only while waiting for a job.
                        let job = todo.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok(job) = job else { return };
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if finished.send((job, parts.make(&job))).is_err() {
                            return;
                        }
                    }
                });
            threads.push(thread.map_err(|e| Error {
                device_lost: false,
                message: format!("the raster renderer: no thread for shaders: {e}"),
            })?);
        }
        let mut pipelines = Pipelines {
            parts,
            known: HashMap::new(),
            jobs: Some(jobs),
            done,
            threads,
            stop,
            effects,
            noise,
            decode,
        };
        // The large shader is needed for everything, so it is compiled now.
        for i in 0..8 {
            let fixed = Fixed {
                compare: i & 1 != 0,
                write: i & 2 != 0,
                coverage_adds: i & 4 != 0,
                alpha_blend: true,
            };
            pipelines.ask(Job::Any(fixed));
        }
        Ok(pipelines)
    }

    fn ask(&mut self, job: Job) {
        self.known.entry(job).or_insert_with(|| {
            if let Some(jobs) = &self.jobs {
                // It fails only when every thread is gone. Then `wait_for` says so.
                let _ = jobs.send(job);
            }
            None
        });
    }

    fn finished(&mut self, job: Job, made: Result<vk::Pipeline, Error>) -> Result<(), Error> {
        self.known.insert(job, Some(made?));
        Ok(())
    }

    fn wait_for(&mut self, job: Job) -> Result<vk::Pipeline, Error> {
        loop {
            if let Some(Some(pipeline)) = self.known.get(&job) {
                return Ok(*pipeline);
            }
            let (job, made) = self.done.recv().map_err(|_| Error {
                device_lost: false,
                message: "the raster renderer: the threads for shaders are gone".into(),
            })?;
            self.finished(job, made)?;
        }
    }

    /// The pipeline for a state: its own when that is ready, and until then the one for every state.
    pub fn raster(&mut self, key: &Key) -> Result<vk::Pipeline, Error> {
        while let Ok((job, made)) = self.done.try_recv() {
            self.finished(job, made)?;
        }
        let special = Job::Special(*key);
        if let Some(Some(pipeline)) = self.known.get(&special) {
            return Ok(*pipeline);
        }
        self.ask(special);
        self.wait_for(Job::Any(Fixed { alpha_blend: true, ..key.fixed() }))
    }

    /// Waits until every pipeline that was asked for is there.
    #[cfg(test)]
    pub fn settle(&mut self) -> Result<(), Error> {
        let jobs: Vec<Job> = self.known.keys().copied().collect();
        jobs.into_iter().try_for_each(|job| self.wait_for(job).map(|_| ()))
    }

    pub fn effect(&self, effect: Effect) -> vk::Pipeline {
        self.effects[effect as usize]
    }

    /// Adds noise, or takes it away.
    pub fn noise(&self, subtract: bool) -> vk::Pipeline {
        self.noise[usize::from(subtract)]
    }

    pub fn decode(&self) -> vk::Pipeline {
        self.decode
    }

    pub fn set_layout(&self, kind: SetKind) -> vk::DescriptorSetLayout {
        self.parts.set_layouts[kind as usize]
    }

    pub fn draw_layout(&self) -> vk::PipelineLayout {
        self.parts.layouts[0]
    }

    pub fn effect_layout(&self) -> vk::PipelineLayout {
        self.parts.layouts[1]
    }

    pub fn pass(&self, pass: Pass) -> vk::RenderPass {
        self.parts.passes[pass as usize]
    }
}

impl Drop for Pipelines {
    fn drop(&mut self) {
        // The threads finish the pipelines that they are at.
        self.stop.store(true, Ordering::Relaxed);
        self.jobs = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_are_in_the_order_of_their_numbers() {
        for (i, (effect, name)) in EFFECTS.into_iter().enumerate() {
            assert_eq!(effect as usize, i);
            assert!(SHADERS.iter().any(|s| s.0 == name));
        }
    }

    #[test]
    fn every_shader_is_spir_v_for_vulkan_1_1() {
        for (name, bytes) in SHADERS {
            assert_eq!(bytes.len() % 4, 0, "{name}");
            let word = |i: usize| u32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap());
            assert_eq!(word(0), 0x0723_0203, "{name}");
            assert!(word(1) <= 0x0001_0300, "{name}");
        }
    }

    /// The tools that made the shaders check them, where they are installed.
    #[test]
    fn the_shaders_pass_the_validator() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/spv/");
        for (name, _) in SHADERS {
            let run = std::process::Command::new("spirv-val")
                .args(["--target-env", "vulkan1.1"])
                .arg(format!("{folder}{name}.spv"))
                .output();
            let Ok(run) = run else {
                println!("spirv-val is not installed, so the shaders were not checked");
                return;
            };
            assert!(run.status.success(), "{name}: {}", String::from_utf8_lossy(&run.stderr));
        }
    }
}
