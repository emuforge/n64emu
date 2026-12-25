//! Draws workloads into images on the GPU, and makes pictures of them.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `hle/rt64_workload_queue.cpp`, `render/rt64_framebuffer_renderer.cpp`,
//! `render/rt64_render_target.cpp`, `render/rt64_texture_cache.cpp`, `hle/rt64_framebuffer_manager.cpp` (its images) and
//! `render/rt64_vi_renderer.cpp`.

#[cfg(unix)]
mod external;
mod pipelines;
#[cfg(unix)]
mod share;
pub(crate) mod vk;

use std::collections::HashMap;
use std::sync::Arc;

use ash::vk as api;

use self::pipelines::{DRAW_STAGES, EFFECT_STAGES, Effect, Key, Pass, Pipelines, SetKind};
use self::vk::{
    BufferPart, Commands, Device, Fence, HostBuffer, Image, Rows, Sets, TextureSet, Use,
};
use crate::framebuffers::{Framebuffer, FramebufferTile};
use crate::memory::Memory;
use crate::modes::{Cycle, FMT_DEPTH, FMT_RGBA, SIZ_8, SIZ_16, SIZ_32};
use crate::rect::{Area, Ranges, Rect};
use crate::tmem::TMEM_BYTES;
use crate::vi::View;
use crate::workload::{Call, Colors, GpuTile, Op, Pair, Reinterpret, Texture, Vertex, Workload};
use crate::{Error, Picture};

/// Batches that the GPU may still have to do before the renderer waits for the oldest one.
const MOST_BATCHES: usize = 6;
const CHUNK_BYTES: usize = 4 << 20;
/// Workloads that a texture is kept for at least, and at most, after its last use.
const TEXTURE_AGE: (u64, u64) = (8, 128);
/// Without a picture, a target with more rows than this counts as a large one.
const TALL: u32 = 360;

/// Memory for what commands of one batch read.
#[derive(Debug, Default)]
struct Arena {
    chunks: Vec<HostBuffer>,
    current: usize,
    used: usize,
}

impl Arena {
    fn reset(&mut self) {
        // Chunks that one large workload needed are not kept.
        self.chunks.retain(|c| c.size == CHUNK_BYTES);
        self.current = 0;
        self.used = 0;
    }

    fn reserve(&mut self, device: &Arc<Device>, size: usize) -> Result<(usize, BufferPart), Error> {
        let size = size.max(4).next_multiple_of(4);
        while let Some(chunk) = self.chunks.get(self.current) {
            let offset = self.used.next_multiple_of(256);
            if offset + size <= chunk.size {
                self.used = offset + size;
                return Ok((self.current, BufferPart { buffer: chunk.raw, offset, size }));
            }
            self.current += 1;
            self.used = 0;
        }
        let usage = api::BufferUsageFlags::STORAGE_BUFFER | api::BufferUsageFlags::VERTEX_BUFFER;
        let chunk = HostBuffer::new(device, size.max(CHUNK_BYTES), usage, false)?;
        let part = BufferPart { buffer: chunk.raw, offset: 0, size };
        self.chunks.push(chunk);
        self.current = self.chunks.len() - 1;
        self.used = size;
        Ok((self.current, part))
    }

    fn put(&mut self, device: &Arc<Device>, parts: &[&[u8]]) -> Result<BufferPart, Error> {
        let size = parts.iter().map(|p| p.len()).sum();
        let (chunk, part) = self.reserve(device, size)?;
        let mut at = part.offset;
        for bytes in parts {
            self.chunks[chunk].write(at, bytes);
            at += bytes.len();
        }
        Ok(part)
    }
}

/// Commands, and what they need until the GPU is done with them.
#[derive(Debug)]
struct Batch {
    commands: Commands,
    fence: Fence,
    sets: Sets,
    arena: Arena,
    /// Places in the texture set that can be used again.
    slots: Vec<u32>,
}

impl Batch {
    fn new(device: &Arc<Device>) -> Result<Batch, Error> {
        Ok(Batch {
            commands: Commands::new(device)?,
            fence: Fence::new(device)?,
            sets: Sets::new(device),
            arena: Arena::default(),
            slots: Vec::new(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Color,
    Depth,
}

/// The images of a framebuffer, at the larger size.
#[derive(Debug)]
struct Surface {
    width: u32,
    siz: u8,
    scale: u32,
    /// Rows that have a color or a depth, drawn or from RDRAM.
    rows: u32,
    color: Option<Image>,
    depth: Option<Image>,
    /// Which image has the newest pixels, and where they differ from the other one.
    last: Option<Kind>,
    last_area: Area,
}

impl Surface {
    fn image(&mut self, kind: Kind) -> &mut Option<Image> {
        match kind {
            Kind::Color => &mut self.color,
            Kind::Depth => &mut self.depth,
        }
    }

    fn drawn(&mut self, kind: Kind, area: Area) {
        if self.last != Some(kind) {
            self.last_area = Area::default();
        }
        self.last = Some(kind);
        self.last_area.merge(area);
    }
}

/// A copy of a part of a framebuffer, for tiles.
#[derive(Debug)]
struct TileCopy {
    image: Image,
    slot: u32,
    used: [u32; 2],
    dither_offset: [u32; 2],
    dither: u8,
    scale_s: bool,
    shift: u32,
    mask: u32,
}

#[derive(Debug)]
struct CachedTexture {
    image: Image,
    slot: u32,
    made: u64,
    used: u64,
}

/// A picture on its way.
#[derive(Debug)]
struct Started {
    picture: Picture,
    batch: u64,
    buffer: HostBuffer,
}

/// Where rows of a framebuffer in RDRAM go.
#[derive(Clone, Copy)]
struct Fill {
    kind: Kind,
    width: u32,
    siz: u8,
    scale: u32,
    first: u32,
    rows: u32,
}

#[derive(Debug)]
pub(crate) struct Renderer {
    // In the order in which they are dropped.
    started: Option<Started>,
    spare: Vec<HostBuffer>,
    #[cfg(unix)]
    sharing: share::Sharing,
    open: Option<Batch>,
    running: Vec<(u64, Batch)>,
    free: Vec<Batch>,
    surfaces: HashMap<u32, Surface>,
    /// Depth for draws that have none.
    no_depth: Option<Image>,
    copies: HashMap<u32, TileCopy>,
    textures: HashMap<u64, CachedTexture>,
    blank: Image,
    /// The VI's pictures: the last one, and the one before it.
    pictures: [Option<Image>; 2],
    /// Their shapes.
    shown: [Option<Picture>; 2],
    texture_set: TextureSet,
    free_slots: Vec<u32>,
    next_slot: u32,
    pipelines: Pipelines,
    /// Counts workloads.
    frame: u64,
    scale: u32,
    /// The rows of the framebuffer in the last picture.
    shown_rows: Option<u32>,
    device: Arc<Device>,
}

fn bytes_of(words: impl IntoIterator<Item = u32>) -> Vec<u8> {
    words.into_iter().flat_map(|w| w.to_ne_bytes()).collect()
}

fn bits(v: f32) -> u32 {
    v.to_bits()
}

const COLOR_USAGE: api::ImageUsageFlags = api::ImageUsageFlags::from_raw(
    api::ImageUsageFlags::COLOR_ATTACHMENT.as_raw()
        | api::ImageUsageFlags::SAMPLED.as_raw()
        | api::ImageUsageFlags::TRANSFER_DST.as_raw(),
);
const DEPTH_USAGE: api::ImageUsageFlags = api::ImageUsageFlags::from_raw(
    api::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT.as_raw()
        | api::ImageUsageFlags::SAMPLED.as_raw()
        | api::ImageUsageFlags::TRANSFER_DST.as_raw(),
);

/// A rectangle's pixels at a scale, cut off at the target's size.
fn scaled(rect: Rect, scale: u32, width: u32, height: u32) -> Area {
    let at = |v: i32| (v.max(0) as u32).saturating_mul(scale);
    Area::new(at(rect.left(true)), at(rect.top(true)), at(rect.right(true)), at(rect.bottom(true)))
        .clamped(width, height)
}

/// Depth as the RDP keeps it in 16 bits: a 3-bit exponent and an 11-bit mantissa.
fn depth_from_bits(v: u32) -> f32 {
    let exponent = (v >> 13) & 7;
    let mantissa = (v >> 2) & 0x7FF;
    let bias = 0x4_0000 - (0x4_0000 >> exponent);
    ((mantissa << (6 - exponent.min(6))) + bias) as f32 / (32768.0 * 8.0 - 1.0)
}

/// What a rectangle in fill mode fills a color image with.
fn fill_color(fill: u32, siz: u8, deep: bool) -> [f32; 4] {
    let part = |shift: u32| ((fill >> shift) & 0xFF) as f32 / 255.0;
    match siz {
        SIZ_32 => [part(24), part(16), part(8), part(0)],
        SIZ_16 => {
            let five = |shift: u32| {
                let v = (fill >> shift) & 31;
                ((v << 3) | (v >> 2)) as f32 / 255.0
            };
            // The alpha channel has the coverage.
            let coverage = if fill & 1 != 0 { 7.0 } else { 0.0 };
            [five(11), five(6), five(1), coverage / if deep { 65535.0 } else { 255.0 }]
        }
        _ => [part(0); 4],
    }
}

impl Renderer {
    /// `deep`: color targets may have 16 bits for each channel.
    pub fn new(uuid: [u8; 16], deep: bool) -> Result<Renderer, Error> {
        let device = Device::open(uuid, deep)?;
        let pipelines = Pipelines::new(&device)?;
        let texture_set = TextureSet::new(&device, pipelines.set_layout(SetKind::Textures))?;
        let usage = COLOR_USAGE;
        let blank = Image::new(&device, api::Format::R8G8B8A8_UNORM, 1, 1, usage)?;
        let mut renderer = Renderer {
            started: None,
            spare: Vec::new(),
            #[cfg(unix)]
            sharing: share::Sharing::default(),
            open: None,
            running: Vec::new(),
            free: Vec::new(),
            surfaces: HashMap::new(),
            no_depth: None,
            copies: HashMap::new(),
            textures: HashMap::new(),
            blank,
            pictures: [None, None],
            shown: [None, None],
            texture_set,
            free_slots: Vec::new(),
            next_slot: 1,
            pipelines,
            frame: 0,
            scale: 1,
            shown_rows: None,
            device,
        };
        renderer.open()?;
        if let Some(batch) = &renderer.open {
            batch.commands.clear(&mut renderer.blank, [0.0; 4]);
            batch.commands.prepare(&mut renderer.blank, Use::Sampled, false);
        }
        renderer.texture_set.write(0, &renderer.blank);
        Ok(renderer)
    }

    pub fn set_scale(&mut self, scale: u32) {
        self.scale = scale;
    }

    /// Forgets all framebuffers.
    pub fn restart(&mut self) {
        self.surfaces.clear();
        self.shown_rows = None;
    }

    pub fn forget(&mut self, address: u32) {
        self.surfaces.remove(&address);
    }

    /// Starts a batch if none is open.
    fn open(&mut self) -> Result<(), Error> {
        if self.open.is_some() {
            return Ok(());
        }
        self.collect()?;
        if self.running.len() >= MOST_BATCHES {
            self.running[0].1.fence.wait()?;
            self.collect()?;
        }
        let batch = match self.free.pop() {
            Some(batch) => batch,
            None => Batch::new(&self.device)?,
        };
        batch.commands.begin()?;
        self.open = Some(batch);
        Ok(())
    }

    /// Takes back the batches that the GPU is done with.
    fn collect(&mut self) -> Result<(), Error> {
        while let Some((number, batch)) = self.running.first() {
            if !batch.fence.is_done()? {
                break;
            }
            self.device.batch_is_done(*number);
            let (_, mut batch) = self.running.remove(0);
            self.free_slots.append(&mut batch.slots);
            batch.arena.reset();
            batch.sets.reset()?;
            self.free.push(batch);
        }
        Ok(())
    }

    /// Gives the GPU what was recorded.
    pub fn submit(&mut self) -> Result<(), Error> {
        self.submit_with(None, None)
    }

    fn submit_with(
        &mut self,
        wait: Option<api::Semaphore>,
        signal: Option<api::Semaphore>,
    ) -> Result<(), Error> {
        let Some(batch) = self.open.take() else { return Ok(()) };
        batch.commands.end()?;
        batch.fence.reset()?;
        let submitted = self.device.submit(&batch.commands, batch.fence.raw, wait, signal);
        submitted?;
        self.running.push((self.device.batch(), batch));
        self.device.next_batch();
        Ok(())
    }

    /// Waits until the GPU is done with this batch.
    fn wait_for(&mut self, number: u64) -> Result<(), Error> {
        if let Some((_, batch)) = self.running.iter().find(|b| b.0 == number) {
            batch.fence.wait()?;
        }
        Ok(())
    }

    /// The open batch. Every caller opened it.
    fn batch(&mut self) -> Result<&mut Batch, Error> {
        self.open()?;
        self.open.as_mut().ok_or_else(|| Error {
            device_lost: false,
            message: "the raster renderer: no batch is open".into(),
        })
    }

    fn slot(&mut self) -> Option<u32> {
        self.free_slots.pop().or_else(|| {
            let slot = self.next_slot;
            (slot < self.device.textures).then(|| {
                self.next_slot += 1;
                slot
            })
        })
    }

    /// Draws a workload. Its framebuffers take what they lack from `memory`.
    pub fn run(&mut self, w: &Workload, memory: &mut Memory) -> Result<(), Error> {
        if w.pairs.is_empty() {
            return Ok(());
        }
        self.frame += 1;
        self.evict()?;
        let device = self.device.clone();

        // The copies of TMEM that something reads, one after the other.
        let mut places = vec![u32::MAX; w.tmem.len()];
        let mut used: Vec<&[u8]> = Vec::new();
        let mut place = |i: u32| {
            let i = i as usize;
            if places[i] == u32::MAX {
                places[i] = used.len() as u32;
                used.push(&w.tmem[i].bytes[..]);
            }
        };
        for tile in &w.tiles {
            match tile.texture {
                Texture::Image(d) if !self.textures.contains_key(&d.hash) => place(d.tmem),
                Texture::Raw(i) => place(i),
                _ => {}
            }
        }
        for op in w.pairs.iter().flat_map(|p| &p.ops) {
            if let Op::Reinterpret { tmem, .. } = op {
                place(*tmem);
            }
        }
        let batch = self.batch()?;
        let tmem = batch.arena.put(&device, &used)?;
        let vertices = bytes_of(w.vertices.iter().flat_map(|v| v.floats()).map(bits));
        let vertices = batch.arena.put(&device, &[&vertices])?;

        self.decode_textures(w, &places, tmem)?;

        // The tiles' textures are known only when every copy was made, so their buffer is filled at the end.
        let calls: Vec<&Call> = w.pairs.iter().flat_map(|p| &p.calls).collect();
        let call_words = bytes_of(calls.iter().flat_map(|c| {
            let (s, f) = (&c.state, c.flags);
            [
                s.combine.low,
                s.combine.high,
                s.modes.low,
                s.modes.high,
                self.flags(f),
                s.first_tile,
                s.tile_count,
                0,
            ]
        }));
        let colors = bytes_of(calls.iter().flat_map(|c| c.state.colors.floats()).map(bits));
        let tiles = bytes_of(w.tiles.iter().flat_map(|t| t.gpu.words()));
        const _: () = assert!(Colors::FLOATS == 28 && GpuTile::WORDS == 16);
        let layout = self.pipelines.set_layout(SetKind::Draw);
        let batch = self.batch()?;
        let set = batch.sets.allocate(layout)?;
        let (chunk, sources) = batch.arena.reserve(&device, w.tiles.len() * SOURCE_BYTES)?;
        for (i, part) in [
            batch.arena.put(&device, &[&call_words])?,
            batch.arena.put(&device, &[&colors])?,
            batch.arena.put(&device, &[&tiles])?,
            sources,
            tmem,
        ]
        .into_iter()
        .enumerate()
        {
            batch.sets.write_buffer(set, i as u32, part);
        }

        let mut first_call = 0;
        for pair in &w.pairs {
            for op in &pair.ops {
                match op {
                    Op::Copy { id, tile } => self.make_copy(*id, tile)?,
                    Op::Reinterpret { id, how, tmem: i } => {
                        self.reinterpret(*id, how, places[*i as usize], tmem)?;
                    }
                }
            }
            if !pair.color_rect.is_empty() {
                self.draw_pair(pair, w, first_call, set, vertices, memory)?;
            }
            first_call += pair.calls.len() as u32;
        }

        let words = bytes_of(w.tiles.iter().flat_map(|t| self.source(t.texture, &places)));
        if let Some(chunk) = self.batch()?.arena.chunks.get_mut(chunk) {
            chunk.write(sources.offset, &words);
        }
        Ok(())
    }

    fn flags(&self, flags: crate::modes::Flags) -> u32 {
        crate::modes::Flags { deep_color: self.device.deep_color, ..flags }.bits()
    }

    /// Lets go of textures that were not used for a while.
    fn evict(&mut self) -> Result<(), Error> {
        let frame = self.frame;
        let old: Vec<u64> = self
            .textures
            .iter()
            .filter(|(_, t)| {
                let kept = (t.used - t.made).clamp(TEXTURE_AGE.0, TEXTURE_AGE.1);
                frame - t.used >= kept
            })
            .map(|(hash, _)| *hash)
            .collect();
        for hash in old {
            if let Some(texture) = self.textures.remove(&hash) {
                self.batch()?.slots.push(texture.slot);
            }
        }
        Ok(())
    }

    /// Makes the images that the workload's tiles need and that are not there yet.
    fn decode_textures(
        &mut self,
        w: &Workload,
        places: &[u32],
        tmem: BufferPart,
    ) -> Result<(), Error> {
        let device = self.device.clone();
        let mut made = Vec::new();
        for tile in &w.tiles {
            let Texture::Image(d) = tile.texture else { continue };
            if let Some(texture) = self.textures.get_mut(&d.hash) {
                texture.used = self.frame;
                continue;
            }
            // Without a place it is drawn blank.
            let Some(slot) = self.slot() else { continue };
            let largest = device.largest_image;
            let usage = api::ImageUsageFlags::SAMPLED | api::ImageUsageFlags::STORAGE;
            let (width, height) = (d.width.clamp(1, largest), d.height.clamp(1, largest));
            let mut image = Image::new(&device, api::Format::R8G8B8A8_UNORM, width, height, usage)?;
            let layout = self.pipelines.set_layout(SetKind::Effect);
            let (pipeline, pipeline_layout) =
                (self.pipelines.decode(), self.pipelines.effect_layout());
            let batch = self.batch()?;
            let set = batch.sets.allocate(layout)?;
            batch.commands.prepare(&mut image, Use::Storage, true);
            batch.sets.write_buffer(set, 1, tmem);
            batch.sets.write_image(set, 2, &image, Use::Storage);
            let c = &batch.commands;
            let point = api::PipelineBindPoint::COMPUTE;
            c.bind(point, pipeline);
            c.bind_sets(point, pipeline_layout, 0, &[set]);
            c.push(
                pipeline_layout,
                EFFECT_STAGES,
                &[
                    width,
                    height,
                    u32::from(d.fmt),
                    u32::from(d.siz),
                    d.address,
                    d.stride,
                    d.tlut,
                    d.palette,
                    places[d.tmem as usize],
                ],
            );
            c.dispatch(width.div_ceil(8), height.div_ceil(8));
            let texture = CachedTexture { image, slot, made: self.frame, used: self.frame };
            self.textures.insert(d.hash, texture);
            made.push(d.hash);
        }
        for hash in made {
            if let (Some(batch), Some(t)) = (&self.open, self.textures.get_mut(&hash)) {
                batch.commands.prepare(&mut t.image, Use::Sampled, false);
                self.texture_set.write(t.slot, &t.image);
            }
        }
        Ok(())
    }

    /// Where a tile's texels are, as `shaders/sampler.glsl` has it.
    fn source(&self, texture: Texture, places: &[u32]) -> [u32; SOURCE_BYTES / 4] {
        const ALPHA_IS_COVERAGE: u32 = 1;
        const HIGH_RESOLUTION: u32 = 2;
        const RAW_TMEM: u32 = 4;
        let one = bits(1.0);
        let all = u32::MAX;
        let plain = |size: [f32; 2], index, flags| {
            [one, one, one, one, 0, 0, all, all, bits(size[0]), bits(size[1]), index, flags]
        };
        match texture {
            Texture::Image(d) => match self.textures.get(&d.hash) {
                Some(t) => plain([t.image.width as f32, t.image.height as f32], t.slot, 0),
                None => plain([1.0; 2], 0, 0),
            },
            Texture::Blank => plain([1.0; 2], 0, 0),
            Texture::Raw(i) => plain([0.0; 2], places[i as usize], RAW_TMEM),
            Texture::Copy { id, width, height, reinterpreted } => match self.copies.get(&id) {
                Some(c) => {
                    let scale = [
                        c.used[0] as f32 / width.max(1) as f32,
                        c.used[1] as f32 / height.max(1) as f32,
                    ];
                    let coverage = if reinterpreted { 0 } else { ALPHA_IS_COVERAGE };
                    [
                        if c.scale_s { bits(scale[0]) } else { one },
                        bits(scale[1]),
                        bits(scale[0]),
                        bits(scale[1]),
                        c.shift,
                        0,
                        c.mask,
                        all,
                        bits(c.image.width as f32),
                        bits(c.image.height as f32),
                        c.slot,
                        coverage | HIGH_RESOLUTION,
                    ]
                }
                None => plain([1.0; 2], 0, 0),
            },
        }
    }

    /// The scale for a target with these many rows. One that is much taller than what is shown is not made as large.
    fn scale_for(&self, width: u32, rows: u32) -> u32 {
        let tall = self.shown_rows.map_or(TALL, |r| r * 3 / 2);
        let mut scale = self.scale;
        if rows >= tall && scale >= 2 {
            scale /= 2;
        }
        while scale > 1 && width.max(rows) * scale > self.device.largest_image {
            scale /= 2;
        }
        scale
    }

    /// Runs an effect over a part of a target, from an image or from bytes.
    fn effect(
        &mut self,
        effect: Effect,
        target: &mut Image,
        area: Area,
        source: Option<&mut Image>,
        bytes: Option<BufferPart>,
        push: &[u32],
    ) -> Result<(), Error> {
        let area = area.clamped(target.width, target.height);
        if area.is_empty() {
            return Ok(());
        }
        let layout = self.pipelines.set_layout(SetKind::Effect);
        let pipeline = self.pipelines.effect(effect);
        let pipeline_layout = self.pipelines.effect_layout();
        let (pass, depth) = match effect {
            Effect::MemoryDepth | Effect::CopyDepth | Effect::ColorToDepth => (Pass::Depth, true),
            Effect::Video => (Pass::Picture, false),
            _ => (Pass::Color, false),
        };
        let pass = self.pipelines.pass(pass);
        let batch = self.batch()?;
        let set = batch.sets.allocate(layout)?;
        if let Some(source) = source {
            batch.commands.prepare(source, Use::Sampled, false);
            batch.sets.write_image(set, 0, source, Use::Sampled);
        }
        if let Some(bytes) = bytes {
            batch.sets.write_buffer(set, 1, bytes);
        }
        let c = &batch.commands;
        c.prepare(target, if depth { Use::DepthTarget } else { Use::ColorTarget }, false);
        if depth {
            c.begin_pass(pass, None, Some(target))?;
        } else {
            c.begin_pass(pass, Some(target), None)?;
        }
        c.viewport(target.width as f32, target.height as f32);
        c.scissor(area);
        let point = api::PipelineBindPoint::GRAPHICS;
        c.bind(point, pipeline);
        c.bind_sets(point, pipeline_layout, 0, &[set]);
        c.push(pipeline_layout, EFFECT_STAGES, push);
        c.draw(0, 3);
        c.end_pass();
        Ok(())
    }

    /// Copies `area` of a target from the same place of a source, which can have another scale.
    fn copy_image(
        &mut self,
        effect: Effect,
        target: &mut Image,
        area: Area,
        source: &mut Image,
        step: f32,
    ) -> Result<(), Error> {
        let deep = u32::from(self.device.deep_color);
        let push = [0, 0, bits(step), bits(step), deep];
        self.effect(effect, target, area, Some(source), None, &push)
    }

    /// Puts rows of RDRAM into an image. `changed` has the byte ranges to take, counted from the first row, or everything.
    fn fill_rows(
        &mut self,
        target: &mut Image,
        fill: Fill,
        bytes: &[u8],
        changed: Option<&Ranges>,
    ) -> Result<(), Error> {
        if fill.rows == 0 {
            return Ok(());
        }
        let device = self.device.clone();
        let size = (((fill.width << fill.siz) >> 1) * fill.rows) as usize;
        let bytes = &bytes[..bytes.len().min(size)];
        // What is past the end of RDRAM is 0.
        let rest = vec![0; size.next_multiple_of(4) - bytes.len()];
        let mut mask_words = u32::MAX;
        let mut mask = Vec::new();
        let mut start = 0;
        if let Some(changed) = changed {
            let mut words = vec![0u32; ((fill.width * fill.rows) as usize).div_ceil(32)];
            for (first, end) in changed.iter() {
                // Every pixel that a changed byte is in.
                let pixel = |byte: u32| (byte << 1) >> fill.siz;
                let last = (end.min(size as u32).saturating_mul(2)).div_ceil(1 << fill.siz);
                for i in pixel(first)..last.min(fill.width * fill.rows) {
                    words[(i / 32) as usize] |= 1 << (i % 32);
                }
            }
            mask_words = 0;
            start = words.len() as u32;
            mask = bytes_of(words);
        }
        let part = self.batch()?.arena.put(&device, &[&mask, bytes, &rest])?;
        let push = [fill.width, fill.first, 0, u32::from(fill.siz), fill.scale, mask_words, start];
        let area = Area::new(
            0,
            fill.first * fill.scale,
            fill.width * fill.scale,
            (fill.first + fill.rows) * fill.scale,
        );
        let effect = match fill.kind {
            Kind::Color => Effect::MemoryColor,
            Kind::Depth => Effect::MemoryDepth,
        };
        self.effect(effect, target, area, None, Some(part), &push)
    }

    /// Makes sure that a surface has an image of this kind for these many rows at this scale. What it had is kept.
    fn fit(&mut self, s: &mut Surface, kind: Kind, rows: u32) -> Result<(), Error> {
        let (width, height) = (s.width * s.scale, rows.max(s.rows).max(1) * s.scale);
        let old = s.image(kind);
        if old.as_ref().is_some_and(|i| i.width >= width && i.height >= height) {
            return Ok(());
        }
        let old = old.take();
        let limit = self.device.largest_image;
        let (width, height) = (width.min(limit), height.min(limit));
        let (format, usage, effect) = match kind {
            Kind::Color => (self.device.color_format, COLOR_USAGE, Effect::CopyColor),
            Kind::Depth => (api::Format::D32_SFLOAT, DEPTH_USAGE, Effect::CopyDepth),
        };
        let mut image = Image::new(&self.device, format, width, height, usage)?;
        self.batch()?.commands.clear(&mut image, [0.0; 4]);
        if let Some(mut old) = old {
            let area = Area::new(0, 0, old.width, old.height);
            self.copy_image(effect, &mut image, area, &mut old, 1.0)?;
        }
        *s.image(kind) = Some(image);
        Ok(())
    }

    /// The surface at an address, taken out of the list, with this shape and scale. A framebuffer that changed its shape, or that was not
    /// here, has nothing in it.
    fn take_surface(
        &mut self,
        address: u32,
        width: u32,
        siz: u8,
        scale: u32,
        changed: bool,
    ) -> Result<Surface, Error> {
        let old = self.surfaces.remove(&address);
        let empty = Surface {
            width,
            siz,
            scale,
            rows: 0,
            color: None,
            depth: None,
            last: None,
            last_area: Area::default(),
        };
        let Some(mut old) = old else { return Ok(empty) };
        if old.width != width || old.siz != siz || changed {
            return Ok(empty);
        }
        if old.scale == scale {
            return Ok(old);
        }
        // Another scale: the newest pixels are drawn at the new size.
        let mut s = Surface { rows: old.rows, last: old.last, ..empty };
        if let Some(kind) = old.last {
            self.settle_surface(&mut old, kind)?;
            self.fit(&mut s, kind, old.rows)?;
            let effect = if kind == Kind::Color { Effect::CopyColor } else { Effect::CopyDepth };
            if let (Some(mut from), Some(mut to)) = (old.image(kind).take(), s.image(kind).take()) {
                let area = Area::new(0, 0, width * scale, old.rows * scale);
                let step = old.scale as f32 / scale as f32;
                self.copy_image(effect, &mut to, area, &mut from, step)?;
                *s.image(kind) = Some(to);
                s.last_area = area;
            }
        }
        Ok(s)
    }

    /// Makes the image of this kind the one with the newest pixels. The other one's are converted where they are newer.
    fn settle_surface(&mut self, s: &mut Surface, kind: Kind) -> Result<(), Error> {
        let Some(last) = s.last else { return Ok(()) };
        if last == kind {
            return Ok(());
        }
        let (effect, other) = match kind {
            Kind::Color => (Effect::DepthToColor, Kind::Depth),
            Kind::Depth => (Effect::ColorToDepth, Kind::Color),
        };
        // An image without all rows takes all of them.
        let rows = s.rows * s.scale;
        let area = if s.image(kind).as_ref().is_some_and(|i| i.height >= rows) {
            s.last_area
        } else {
            Area::new(0, 0, s.width * s.scale, rows)
        };
        self.fit(s, kind, s.rows)?;
        if let (Some(mut to), Some(mut from)) = (s.image(kind).take(), s.image(other).take()) {
            self.copy_image(effect, &mut to, area, &mut from, 1.0)?;
            *s.image(kind) = Some(to);
            *s.image(other) = Some(from);
        }
        s.last = None;
        s.last_area = Area::default();
        Ok(())
    }

    /// Takes the rows of a framebuffer that nothing has yet from RDRAM.
    fn read_rows(
        &mut self,
        s: &mut Surface,
        kind: Kind,
        address: u32,
        rows: u32,
        memory: &mut Memory,
    ) -> Result<(), Error> {
        self.fit(s, kind, rows)?;
        if rows <= s.rows {
            return Ok(());
        }
        let stride = (s.width << s.siz) >> 1;
        let fill = Fill {
            kind,
            width: s.width,
            siz: s.siz,
            scale: s.scale,
            first: s.rows,
            rows: rows - s.rows,
        };
        let bytes = memory.read(address + s.rows * stride, address + rows * stride)?;
        if let Some(mut image) = s.image(kind).take() {
            self.fill_rows(&mut image, fill, bytes, None)?;
            *s.image(kind) = Some(image);
        }
        s.rows = rows;
        Ok(())
    }

    /// Something else than commands wrote these bytes of a framebuffer.
    pub fn write_changes(
        &mut self,
        fb: &Framebuffer,
        changed: &Ranges,
        memory: &mut Memory,
    ) -> Result<(), Error> {
        let Some(mut s) = self.surfaces.remove(&fb.start) else { return Ok(()) };
        if let Some(kind) = s.last
            && let Some(mut image) = s.image(kind).take()
        {
            let stride = (s.width << s.siz) >> 1;
            let bytes = memory.now(fb.start, fb.start + stride * s.rows);
            let fill =
                Fill { kind, width: s.width, siz: s.siz, scale: s.scale, first: 0, rows: s.rows };
            self.fill_rows(&mut image, fill, bytes, Some(changed))?;
            *s.image(kind) = Some(image);
            s.last_area = Area::new(0, 0, s.width * s.scale, s.rows * s.scale);
        }
        self.surfaces.insert(fb.start, s);
        Ok(())
    }

    /// Copies a part of a framebuffer for tiles.
    fn make_copy(&mut self, id: u32, tile: &FramebufferTile) -> Result<(), Error> {
        let Some(mut s) = self.surfaces.remove(&tile.address) else { return Ok(()) };
        self.settle_surface(&mut s, Kind::Color)?;
        if s.last.is_none() {
            s.last = Some(Kind::Color);
        }
        let scale = s.scale;
        let used = [(tile.right - tile.left) * scale, (tile.bottom - tile.top) * scale];
        let at = [tile.left * scale, tile.top * scale];
        let mut copy = self.take_copy(id, used)?;
        if let Some(mut from) = s.color.take() {
            let area = Area::new(
                0,
                0,
                used[0].min(from.width.saturating_sub(at[0])),
                used[1].min(from.height.saturating_sub(at[1])),
            );
            let one = bits(1.0);
            let push = [bits(at[0] as f32), bits(at[1] as f32), one, one, 0];
            self.effect(Effect::CopyColor, &mut copy.image, area, Some(&mut from), None, &push)?;
            s.color = Some(from);
        }
        self.surfaces.insert(tile.address, s);
        copy.dither_offset = at;
        copy.dither = tile.dither;
        self.keep_copy(id, copy)
    }

    /// The copy with this number, taken out of the list, with room for this size.
    fn take_copy(&mut self, id: u32, used: [u32; 2]) -> Result<TileCopy, Error> {
        let old = self.copies.remove(&id);
        let fits = |i: &Image| i.width >= used[0] && i.height >= used[1];
        let limit = self.device.largest_image;
        let (image, slot) = match old {
            Some(old) if fits(&old.image) => (old.image, old.slot),
            old => {
                if let Some(old) = old {
                    // The place for textures that did not fit is not one to use again.
                    if old.slot != 0 {
                        self.batch()?.slots.push(old.slot);
                    }
                }
                let size = used.map(|v| v.max(1).next_multiple_of(32).min(limit));
                let format = self.device.color_format;
                let mut image = Image::new(&self.device, format, size[0], size[1], COLOR_USAGE)?;
                self.batch()?.commands.clear(&mut image, [0.0; 4]);
                let slot = self.slot().unwrap_or(0);
                if slot != 0 {
                    self.texture_set.write(slot, &image);
                }
                (image, slot)
            }
        };
        Ok(TileCopy {
            image,
            slot,
            used,
            dither_offset: [0; 2],
            dither: 0,
            scale_s: true,
            shift: 0,
            mask: u32::MAX,
        })
    }

    fn keep_copy(&mut self, id: u32, mut copy: TileCopy) -> Result<(), Error> {
        self.batch()?.commands.prepare(&mut copy.image, Use::Sampled, false);
        self.copies.insert(id, copy);
        Ok(())
    }

    /// Makes a copy from another one, as a tile with another format sees it.
    fn reinterpret(
        &mut self,
        id: u32,
        how: &Reinterpret,
        place: u32,
        tmem: BufferPart,
    ) -> Result<(), Error> {
        let Some(mut from) = self.copies.remove(&how.source) else { return Ok(()) };
        let mut width = from.used[0];
        let mut step = 1.0;
        if how.siz > how.source_siz {
            let d = how.siz - how.source_siz;
            width = (width >> d).max(1);
            step = (1 << d) as f32;
        } else if how.siz < how.source_siz {
            let d = how.source_siz - how.siz;
            width = (width << d).min(self.device.largest_image);
            step = 1.0 / (1 << d) as f32;
        }
        let used = [width, from.used[1]];
        let mut copy = self.take_copy(id, used)?;
        let push = [
            from.dither_offset[0],
            from.dither_offset[1],
            bits(step),
            u32::from(how.source_siz),
            u32::from(how.source_fmt),
            u32::from(how.siz),
            u32::from(how.fmt),
            how.tlut,
            u32::from(from.dither),
            (self.frame as u32).wrapping_mul(0x101).wrapping_add(id),
            u32::from(self.device.deep_color),
            place,
        ];
        let area = Area::new(0, 0, used[0], used[1]);
        self.effect(
            Effect::Reinterpret,
            &mut copy.image,
            area,
            Some(&mut from.image),
            Some(tmem),
            &push,
        )?;
        copy.dither_offset = from.dither_offset;
        copy.dither = from.dither;
        copy.scale_s = how.scale_s;
        copy.shift = how.shift;
        copy.mask = how.mask;
        self.keep_copy(how.source, from)?;
        self.keep_copy(id, copy)
    }

    /// Prepares a pair's framebuffers, and draws into them.
    fn draw_pair(
        &mut self,
        pair: &Pair,
        w: &Workload,
        first_call: u32,
        set: api::DescriptorSet,
        vertices: BufferPart,
        memory: &mut Memory,
    ) -> Result<(), Error> {
        let width = pair.color.width;
        let rows = pair.color_rect.bottom(true).max(1) as u32;
        let color_rows = pair.color_height.max(rows);
        let uses_depth = pair.depth_read || pair.depth_write;
        let depth_rows = pair.depth_height.max(rows);
        let scale = self.scale_for(width, color_rows);

        let mut color = None;
        if !pair.clear_depth_only {
            let siz = pair.color.siz;
            let mut s =
                self.take_surface(pair.color.address, width, siz, scale, pair.color_changed)?;
            self.settle_surface(&mut s, Kind::Color)?;
            self.read_rows(&mut s, Kind::Color, pair.color.address, color_rows, memory)?;
            color = Some(s);
        }
        // An image that is only cleared is the depth image of the next pair.
        let depth_at = if pair.clear_depth_only {
            Some((pair.color.address, pair.color_changed, color_rows))
        } else {
            // One image cannot be both. Then the color is what counts.
            (uses_depth && pair.depth != pair.color.address).then_some((
                pair.depth,
                pair.depth_changed,
                depth_rows,
            ))
        };
        let mut depth = None;
        if let Some((address, changed, rows)) = depth_at {
            let mut s = self.take_surface(address, width, SIZ_16, scale, changed)?;
            self.settle_surface(&mut s, Kind::Depth)?;
            self.read_rows(&mut s, Kind::Depth, address, rows, memory)?;
            depth = Some((address, s));
        }

        // Both images of a pass have to be as large as what is drawn.
        let mut spare_depth = None;
        if depth.is_none() {
            let size = color.as_ref().and_then(|s| s.color.as_ref()).map(|i| (i.width, i.height));
            spare_depth = Some(self.take_no_depth(size.unwrap_or((1, 1)))?);
        }
        self.draw_calls(
            pair,
            w,
            first_call,
            set,
            vertices,
            scale,
            color.as_mut().and_then(|s| s.color.as_mut()),
            depth.as_mut().and_then(|d| d.1.depth.as_mut()).or(spare_depth.as_mut()),
        )?;
        if spare_depth.is_some() {
            self.no_depth = spare_depth;
        }

        let area = |rect| scaled(rect, scale, width * scale, color_rows * scale);
        if let Some(mut s) = color {
            s.drawn(Kind::Color, area(pair.color_rect));
            self.surfaces.insert(pair.color.address, s);
        }
        if let Some((address, mut s)) = depth {
            let rect = if pair.clear_depth_only { pair.color_rect } else { pair.depth_rect };
            s.drawn(Kind::Depth, area(rect));
            self.surfaces.insert(address, s);
        }
        Ok(())
    }

    /// The depth image for draws without one, at least this large.
    fn take_no_depth(&mut self, size: (u32, u32)) -> Result<Image, Error> {
        let old = self.no_depth.take();
        let (mut width, mut height) = size;
        if let Some(old) = old {
            if old.width >= width && old.height >= height {
                return Ok(old);
            }
            width = width.max(old.width);
            height = height.max(old.height);
        }
        let format = api::Format::D32_SFLOAT;
        let mut image = Image::new(&self.device, format, width, height, DEPTH_USAGE)?;
        self.batch()?.commands.clear(&mut image, [0.0; 4]);
        Ok(image)
    }

    #[expect(clippy::too_many_arguments, reason = "one step of draw_pair")]
    fn draw_calls(
        &mut self,
        pair: &Pair,
        w: &Workload,
        first_call: u32,
        set: api::DescriptorSet,
        vertices: BufferPart,
        scale: u32,
        mut color: Option<&mut Image>,
        depth: Option<&mut Image>,
    ) -> Result<(), Error> {
        let Some(depth) = depth else { return Ok(()) };
        let rows = pair.color_rect.bottom(true).max(1) as u32;
        let (native_width, native_height) = (pair.color.width as f32, rows as f32);
        let color_size =
            color.as_ref().map_or((depth.width, depth.height), |c| (c.width, c.height));
        let width = (pair.color.width * scale).min(color_size.0).min(depth.width);
        let height = (rows * scale).min(color_size.1).min(depth.height);
        let deep = self.device.deep_color;
        let frame = self.frame as u32;
        let surface_layout = self.pipelines.set_layout(SetKind::Surface);
        let layout = self.pipelines.draw_layout();
        let textures = self.texture_set.raw;
        let point = api::PipelineBindPoint::GRAPHICS;

        // The depth image is a texture of a decal's draws, and otherwise the shader does not read this set.
        let batch = self.batch()?;
        let depth_set = batch.sets.allocate(surface_layout)?;
        batch.sets.write_image(depth_set, 0, depth, Use::DepthRead);
        let blank_set = batch.sets.allocate(surface_layout)?;
        if let Some(open) = &self.open {
            open.sets.write_image(blank_set, 0, &self.blank, Use::Sampled);
        }

        let mut pass: Option<bool> = None;
        for (i, call) in pair.calls.iter().enumerate() {
            let state = &call.state;
            let modes = state.modes;
            let scissor = scaled(state.scissor, scale, width, height);
            if state.scissor.is_null() || scissor.is_empty() {
                continue;
            }
            let fill = modes.cycle() == Cycle::Fill;
            let decal = !fill && modes.decal() && modes.cycle() != Cycle::Copy;
            // A triangle in fill mode is nothing that games draw.
            if fill && call.rect.is_none() || !fill && color.is_none() {
                continue;
            }
            let pipelines = if fill {
                None
            } else {
                let key = Key::new(
                    modes,
                    state.combine,
                    crate::modes::Flags { deep_color: deep, ..call.flags },
                );
                Some(self.pipelines.raster(&key)?)
            };
            let kind = match (&color, decal) {
                (None, _) => Pass::Depth,
                (_, true) => Pass::ColorOverDepth,
                _ => Pass::ColorAndDepth,
            };
            let render_pass = self.pipelines.pass(kind);
            let noise = [self.pipelines.noise(false), self.pipelines.noise(true)];
            let batch = self.batch()?;
            if pass != Some(decal) {
                if pass.is_some() {
                    batch.commands.end_pass();
                }
                let depth_use = if decal { Use::DepthRead } else { Use::DepthTarget };
                batch.commands.prepare(depth, depth_use, false);
                if let Some(color) = &mut color {
                    batch.commands.prepare(color, Use::ColorTarget, false);
                }
                batch.commands.begin_pass(render_pass, color.as_deref(), Some(depth))?;
                pass = Some(decal);
                batch.commands.viewport(width as f32, height as f32);
                let surface = if decal { depth_set } else { blank_set };
                batch.commands.bind_sets(point, layout, 0, &[set, textures, surface]);
                batch.commands.bind_vertices(vertices);
            }
            let c = &batch.commands;
            if fill {
                let Some((rect, ..)) = call.rect else { continue };
                let area = scaled(rect.intersection(state.scissor), scale, width, height);
                if area.is_empty() {
                    continue;
                }
                if color.is_some() {
                    c.clear_area(false, fill_color(state.fill, pair.color.siz, deep), area);
                } else {
                    c.clear_area(true, [depth_from_bits(state.fill & 0xFFFF); 4], area);
                }
                continue;
            }
            let Some(pipeline) = pipelines else { continue };
            let half_pixel = [1.0 / width as f32, -1.0 / height as f32];
            let (mut to, mut offset) = ([1.0; 2], half_pixel);
            if let Some((rect, ..)) = call.rect {
                // The corners at -1 and 1 go to those of the rectangle.
                let at = |v: i32| (v * scale as i32) as f32;
                let (left, top) = (at(rect.left(true)), at(rect.top(true)));
                let (w, h) = (at(rect.width()), at(rect.height()));
                let half = [width as f32 / 2.0, height as f32 / 2.0];
                to = [w / width as f32, h / height as f32];
                offset[0] += (left + w / 2.0 - half[0]) / half[0];
                offset[1] += (half[1] - (top + h / 2.0)) / half[1];
            }
            c.push(
                layout,
                DRAW_STAGES,
                &[
                    bits(to[0]),
                    bits(to[1]),
                    bits(offset[0]),
                    bits(offset[1]),
                    bits(native_width),
                    bits(native_height),
                    bits(scale as f32),
                    first_call + i as u32,
                    frame,
                ],
            );
            c.scissor(scissor);
            c.bind(point, pipeline);
            debug_assert!((call.first_vertex + call.vertices) as usize <= w.vertices.len());
            c.draw(call.first_vertex, call.vertices);
            // Noise that the RDP's dither adds is drawn over rectangles without depth.
            let dithered = modes.rgb_dither() == 2 && modes.cycle() != Cycle::Copy;
            if call.rect.is_some() && dithered && !modes.depth_compare() && !modes.depth_update() {
                for pipeline in noise {
                    c.bind(point, pipeline);
                    c.draw(call.first_vertex, call.vertices);
                }
            }
        }
        if pass.is_some() {
            self.batch()?.commands.end_pass();
        }
        Ok(())
    }

    /// The image that a view shows: a framebuffer that is here, with what it lacks taken from `memory`, or RDRAM's pixels. The picture is
    /// drawn from it into `pictures[0]`.
    fn show(
        &mut self,
        view: &View,
        address: Option<u32>,
        memory: &mut Memory,
    ) -> Result<Picture, Error> {
        let picture = view.picture(self.scale);
        let mut from = None;
        if let Some(address) = address {
            from = self.surfaces.remove(&address).map(|s| (address, s));
        }
        let (address, mut s) = match from {
            Some(from) => from,
            None => {
                let empty = self.take_surface(u32::MAX, view.width, view.siz, 1, true)?;
                (view.origin, empty)
            }
        };
        let kept = s.last.is_some();
        // Where the view starts in the image, and how many of the image's rows a row of the view is.
        let row = s.width << s.siz >> 1;
        let offset = view.origin.saturating_sub(address);
        let (x, y) = (((offset % row) << 1) >> s.siz, offset / row);
        let lines = (view.width / s.width).max(1);
        let rows = (y + view.rows() * lines).min(1024);
        if kept {
            self.settle_surface(&mut s, Kind::Color)?;
            s.last = Some(Kind::Color);
        }
        self.read_rows(&mut s, Kind::Color, address, rows, memory)?;
        self.shown_rows = Some(rows);

        let scale = s.scale as f32;
        let step = [view.step[0], view.step[1] * lines as f32];
        // The middle of the first dot, in the image's pixels.
        let first = |i: usize, start: u32| {
            let dot = 0.5 / self.scale as f32 - 0.5;
            let at = view.first[i] * if i == 1 { lines as f32 } else { 1.0 };
            (start as f32 + at + dot * step[i] + 0.5) * scale
        };
        let first = [first(0, x), first(1, y)];
        let step = step.map(|v| v / self.scale as f32 * scale);

        self.pictures.swap(0, 1);
        self.shown = [Some(picture), self.shown[0]];
        let mut target = match self.pictures[0].take() {
            Some(i) if i.width >= picture.width && i.height >= picture.height => i,
            _ => {
                let usage = COLOR_USAGE | api::ImageUsageFlags::TRANSFER_SRC;
                let format = api::Format::R8G8B8A8_UNORM;
                let [width, height] = picture.whole;
                Image::new(&self.device, format, width, height, usage)?
            }
        };
        if let Some(mut image) = s.color.take() {
            let push = [
                bits(first[0]),
                bits(first[1]),
                bits(step[0]),
                bits(step[1]),
                bits((s.width * s.scale) as f32),
                bits((s.rows * s.scale) as f32),
                bits(image.width as f32),
                bits(image.height as f32),
                u32::from(view.dither) | u32::from(view.gamma) << 1,
                view.noise,
            ];
            let area = Area::new(0, 0, picture.width, picture.height);
            self.effect(Effect::Video, &mut target, area, Some(&mut image), None, &push)?;
            s.color = Some(image);
        }
        self.pictures[0] = Some(target);
        if kept {
            self.surfaces.insert(address, s);
        }
        Ok(picture)
    }

    /// Starts a picture, and does not wait for it. The one that was started before and not taken is gone. Without a view it has no pixels.
    pub fn start_picture(
        &mut self,
        view: Option<&View>,
        address: Option<u32>,
        memory: &mut Memory,
    ) -> Result<(), Error> {
        self.started = None;
        let Some(view) = view else {
            self.shown[0] = None;
            self.submit()?;
            let buffer = self.host_buffer(4)?;
            self.started = Some(Started { picture: Picture::default(), batch: 0, buffer });
            return Ok(());
        };
        let picture = self.show(view, address, memory)?;
        let size = (picture.width * picture.height * 4) as usize;
        let buffer = self.host_buffer(size)?;
        if let Some(mut image) = self.pictures[0].take() {
            let batch = self.batch()?;
            let rows = Rows {
                buffer: buffer.raw,
                offset: 0,
                stride: picture.width,
                width: picture.width,
                height: picture.height,
            };
            batch.commands.copy_out(&mut image, rows);
            batch.commands.finish_copy_to_host();
            self.pictures[0] = Some(image);
        }
        self.started = Some(Started { picture, batch: self.device.batch(), buffer });
        self.submit()
    }

    /// A buffer that the host reads, at least this large.
    fn host_buffer(&mut self, size: usize) -> Result<HostBuffer, Error> {
        if let Some(i) = self.spare.iter().position(|b| b.size >= size) {
            return Ok(self.spare.swap_remove(i));
        }
        self.spare.clear();
        HostBuffer::new(&self.device, size, api::BufferUsageFlags::TRANSFER_DST, true)
    }

    pub fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, Error> {
        rgba.clear();
        let Some(started) = self.started.take() else { return Ok(None) };
        self.wait_for(started.batch)?;
        let picture = started.picture;
        started.buffer.read((picture.width * picture.height * 4) as usize, rgba);
        self.spare.push(started.buffer);
        Ok(Some(picture))
    }

    /// A framebuffer's pixels as they are, with 8 bits for each channel, and its width.
    #[cfg(test)]
    pub fn pixels(&mut self, address: u32) -> Result<Option<Pixels>, Error> {
        let Some(mut s) = self.surfaces.remove(&address) else { return Ok(None) };
        self.settle_surface(&mut s, Kind::Color)?;
        s.last = Some(Kind::Color);
        let (width, height) = (s.width * s.scale, s.rows * s.scale);
        let Some(mut from) = s.color.take() else { return Ok(None) };
        let usage = COLOR_USAGE | api::ImageUsageFlags::TRANSFER_SRC;
        let format = api::Format::R8G8B8A8_UNORM;
        let mut to = Image::new(&self.device, format, width, height, usage)?;
        let one = bits(1.0);
        let half = bits(0.5);
        let size = [width as f32, height as f32, from.width as f32, from.height as f32].map(bits);
        let push = [half, half, one, one, size[0], size[1], size[2], size[3], 0, 0];
        let area = Area::new(0, 0, width, height);
        self.effect(Effect::Video, &mut to, area, Some(&mut from), None, &push)?;
        s.color = Some(from);
        self.surfaces.insert(address, s);
        let buffer = self.host_buffer((width * height * 4) as usize)?;
        let batch = self.batch()?;
        let rows = Rows { buffer: buffer.raw, offset: 0, stride: width, width, height };
        batch.commands.copy_out(&mut to, rows);
        batch.commands.finish_copy_to_host();
        let number = self.device.batch();
        self.submit()?;
        self.wait_for(number)?;
        let mut bytes = Vec::new();
        buffer.read((width * height * 4) as usize, &mut bytes);
        Ok(Some((width, bytes.as_chunks::<4>().0.to_vec())))
    }

    /// The shaders made for single states are there, and are used from now on.
    #[cfg(test)]
    pub fn settle_pipelines(&mut self) -> Result<(), Error> {
        self.pipelines.settle()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Everything can be destroyed after this. Commands that were not submitted never run.
        self.device.wait_idle();
    }
}

#[cfg(test)]
pub(crate) type Pixels = (u32, Vec<[u8; 4]>);

/// `Source` in `shaders/sampler.glsl`.
const SOURCE_BYTES: usize = 48;

const _: () = assert!(
    TMEM_BYTES == 4096 && Vertex::FLOATS == 10 && SIZ_8 == 1 && FMT_RGBA == 0 && FMT_DEPTH == 7
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fill_color_has_coverage_in_its_alpha() {
        assert_eq!(fill_color(0xF801, SIZ_16, false), [1.0, 0.0, 0.0, 7.0 / 255.0]);
        assert_eq!(fill_color(0xFF00_00FF, SIZ_32, false), [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn the_farthest_depth_is_one() {
        assert!((depth_from_bits(0xFFFC) - 1.0).abs() < 1e-5);
        assert_eq!(depth_from_bits(0), 0.0);
    }

    #[test]
    fn a_rectangle_is_cut_off_at_the_target() {
        let area = scaled(Rect::new(-8, 4, 4000, 40), 2, 640, 480);
        assert_eq!(area, Area::new(0, 2, 640, 20));
    }
}
