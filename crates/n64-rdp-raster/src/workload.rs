//! What the commands of one call come to: framebuffers, the draws into each, and the textures they need.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `hle/rt64_workload.h`, `hle/rt64_framebuffer_pair.h`, `hle/rt64_draw_call.h`,
//! `shared/rt64_rdp_params.h`, `shared/rt64_rdp_tile.h` and `shared/rt64_gpu_tile.h`.

use crate::framebuffers::{CopyMatch, FramebufferTile};
use crate::modes::{Combine, Flags, Modes};
use crate::rect::Rect;
use crate::tmem::{Tile, Tmem};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub(crate) struct Vertex {
    pub position: [f32; 4],
    pub texel: [f32; 2],
    pub color: [f32; 4],
}

impl Vertex {
    pub const FLOATS: usize = 10;

    pub fn floats(&self) -> [f32; Self::FLOATS] {
        let (p, t, c) = (self.position, self.texel, self.color);
        [p[0], p[1], p[2], p[3], t[0], t[1], c[0], c[1], c[2], c[3]]
    }
}

/// The colors and numbers that commands set, as `shaders/raster.glsl` has them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Colors {
    pub prim: [f32; 4],
    pub env: [f32; 4],
    pub fog: [f32; 4],
    pub blend: [f32; 4],
    pub key_center: [f32; 3],
    pub key_scale: [f32; 3],
    pub k4: f32,
    pub k5: f32,
    pub prim_lod: [f32; 2],
    pub prim_depth: [f32; 2],
}

impl Colors {
    pub const FLOATS: usize = 28;

    pub fn floats(&self) -> [f32; Self::FLOATS] {
        let mut out = [0.0; Self::FLOATS];
        out[..4].copy_from_slice(&self.prim);
        out[4..8].copy_from_slice(&self.env);
        out[8..12].copy_from_slice(&self.fog);
        out[12..16].copy_from_slice(&self.blend);
        out[16..19].copy_from_slice(&self.key_center);
        out[19] = self.k4;
        out[20..23].copy_from_slice(&self.key_scale);
        out[23] = self.k5;
        out[24..26].copy_from_slice(&self.prim_lod);
        out[26..].copy_from_slice(&self.prim_depth);
        out
    }
}

/// The state that draws in one call share.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DrawState {
    pub combine: Combine,
    pub modes: Modes,
    pub colors: Colors,
    pub fill: u32,
    pub scissor: Rect,
    pub first_tile: u32,
    pub tile_count: u32,
}

/// A rectangle, or triangles with the same state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Call {
    pub state: DrawState,
    /// The rectangle, with its steps through the texture.
    pub rect: Option<(Rect, i32, i32)>,
    pub first_vertex: u32,
    pub vertices: u32,
    pub flags: Flags,
}

/// An image to make from TMEM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Decode {
    /// Two images with one hash are the same.
    pub hash: u64,
    /// Which of the workload's copies of TMEM.
    pub tmem: u32,
    pub width: u32,
    pub height: u32,
    pub fmt: u8,
    pub siz: u8,
    pub address: u32,
    pub stride: u32,
    pub tlut: u32,
    pub palette: u32,
}

/// Where a tile's texels are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Texture {
    /// Nothing to read: a tile without lines.
    Blank,
    Image(Decode),
    /// This copy of TMEM, texel by texel.
    Raw(u32),
    /// A copy of a framebuffer, with its size as the tile counts texels, and whether it was reinterpreted.
    Copy {
        id: u32,
        width: u32,
        height: u32,
        reinterpreted: bool,
    },
}

/// A tile as calls use it.
#[derive(Clone, Debug)]
pub(crate) struct CallTile {
    pub tile: Tile,
    pub tlut: u32,
    /// The size that can be sampled.
    pub sample: [u32; 2],
    pub raw: bool,
    pub copy: Option<CopyMatch>,
    pub tmem: u32,
    /// The words of TMEM that it reads.
    pub words: (u32, u32),
    /// The texels that rectangles read, or everything when triangles use it.
    pub min: [i32; 2],
    pub max: [i32; 2],
    pub gpu: GpuTile,
    pub texture: Texture,
    pub resolved: bool,
}

/// A tile as `shaders/sampler.glsl` has it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct GpuTile {
    pub fmt: u32,
    pub siz: u32,
    pub stride: u32,
    pub address: u32,
    pub palette: u32,
    pub masks: u32,
    pub maskt: u32,
    pub cms: u8,
    pub cmt: u8,
    pub sampler: u8,
    pub shift: [f32; 2],
    pub upper_left: [f32; 2],
    pub lower_right: [f32; 2],
}

impl GpuTile {
    pub const WORDS: usize = 16;

    pub fn words(&self) -> [u32; Self::WORDS] {
        [
            self.fmt,
            self.siz,
            self.stride,
            self.address,
            self.palette,
            self.masks,
            self.maskt,
            u32::from(self.cms),
            u32::from(self.cmt),
            u32::from(self.sampler),
            self.shift[0].to_bits(),
            self.shift[1].to_bits(),
            self.upper_left[0].to_bits(),
            self.upper_left[1].to_bits(),
            self.lower_right[0].to_bits(),
            self.lower_right[1].to_bits(),
        ]
    }
}

/// A copy to read in another format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Reinterpret {
    pub source: u32,
    pub source_siz: u8,
    pub source_fmt: u8,
    pub siz: u8,
    pub fmt: u8,
    /// The tile's upper left corner moves with the scale.
    pub scale_s: bool,
    pub shift: u32,
    pub mask: u32,
    /// The palette's kind, or 0.
    pub tlut: u32,
    /// A hash of the palette's bytes.
    pub palette: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Op {
    /// Copies a part of a framebuffer.
    Copy { id: u32, tile: FramebufferTile },
    /// Makes copy `id` from another copy, with the palette in this copy of TMEM.
    Reinterpret { id: u32, how: Reinterpret, tmem: u32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColorImage {
    pub address: u32,
    pub fmt: u8,
    pub siz: u8,
    pub width: u32,
}

/// Draws into one pair of a color and a depth image.
#[derive(Clone, Debug, Default)]
pub(crate) struct Pair {
    pub color: ColorImage,
    pub depth: u32,
    pub calls: Vec<Call>,
    pub scissor: Rect,
    pub color_rect: Rect,
    pub depth_rect: Rect,
    pub depth_read: bool,
    pub depth_write: bool,
    pub fill_only: bool,
    /// The color image is only cleared, and is the depth image of what follows.
    pub clear_depth_only: bool,
    /// Copies to make before the draws.
    pub ops: Vec<Op>,
    /// The images cannot be used as they were kept: they have another shape now, or something else was drawn over them.
    pub color_changed: bool,
    pub depth_changed: bool,
    /// The rows that are known of each image.
    pub color_height: u32,
    pub depth_height: u32,
    pub dither: [u32; 4],
}

#[derive(Debug, Default)]
pub(crate) struct Workload {
    pub pairs: Vec<Pair>,
    pub tiles: Vec<CallTile>,
    pub tmem: Vec<Tmem>,
    pub vertices: Vec<Vertex>,
}

impl Workload {
    pub fn clear(&mut self) {
        self.pairs.clear();
        self.tiles.clear();
        self.tmem.clear();
        self.vertices.clear();
    }
}
