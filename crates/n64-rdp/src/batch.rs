// Copyright (c) 2020 Themaister
//
// Permission is hereby granted, free of charge, to any person obtaining
// a copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

// Ported for n64emu from paraLLEl-RDP's rdp_device.cpp, rdp_renderer.cpp and rdp_data_structures.hpp (388d70f). Changed: it is Rust, the
// registers are kept as the last command of each kind, each structure is made as 32-bit words, nothing depends on time, a load
// is checked against all that is drawn before it, and nothing here is upscaled (`renderer.rs` draws a batch a second time for that).
// Its `Quirks` cannot be set: they are as its defaults are, so texture rectangles are shaded at the native resolution when upscaled,
// and the level of detail is upscaled.

//! How commands become batches: what the shaders get for each primitive and each load into TMEM. No Vulkan is in here.

use std::ops::Range;

/// The most of each thing in one batch.
pub(crate) const PRIMITIVES: usize = 256;
pub(crate) const STATIC_STATES: usize = 64;
const BLEND_STATES: usize = 64;
const TILE_INFOS: usize = 256;
/// How many loads there can be before something is drawn with them.
const TMEM_INSTANCES: usize = 256;
/// How many loads fit. One command can be more than 256 of them, if nothing else is in the batch.
pub(crate) const LOADS: usize = 1024;
pub(crate) const SPANS: usize = 32 * 1024;
pub(crate) const SIZE: usize = 1024;
pub(crate) const TILE_INSTANCES: usize = 0x8000;
/// How many invocations a workgroup has, where nothing else says it.
pub(crate) const GROUP: usize = 64;
/// The sides of the squares that the picture is cut into.
pub(crate) const TILE: usize = 8;

/// Bits of a triangle.
const FLIP: u32 = 1;
const DO_OFFSET: u32 = 1 << 1;
const SKIP_XFRAC: u32 = 1 << 2;
const FIELD: u32 = 1 << 3;
const KEEP_ODD: u32 = 1 << 4;
/// Shaded at the native resolution when upscaled: each native pixel's colour fills all of its upscaled ones. The base's
/// quirk `native_resolution_tex_rect`, on as its `Quirks` are by default, gives this to every texture rectangle: games
/// draw them as one texel to each pixel, and upscaled, the bilinear filter at their edges reads texels that were not
/// loaded for them, which shows as dark seams where rectangles meet. At the native resolution it changes nothing.
const NATIVE_UPSCALED: u32 = 1 << 5;
const FILL_COPY: u32 = 1 << 7;

/// Bits of the static state.
const S_FIELD: u32 = 1;
const S_KEEP_ODD: u32 = 1 << 1;
const S_AA: u32 = 1 << 2;
const S_PERSPECTIVE: u32 = 1 << 3;
const S_TLUT: u32 = 1 << 4;
const S_TLUT_TYPE: u32 = 1 << 5;
const S_COVERAGE_TIMES_ALPHA: u32 = 1 << 6;
const S_ALPHA_COVERAGE: u32 = 1 << 7;
const S_TWO_CYCLES: u32 = 1 << 8;
const S_LOD: u32 = 1 << 9;
const S_SHARPEN: u32 = 1 << 10;
const S_DETAIL: u32 = 1 << 11;
const S_FILL: u32 = 1 << 12;
const S_COPY: u32 = 1 << 13;
const S_SAMPLE: u32 = 1 << 14;
const S_ALPHA_TEST: u32 = 1 << 15;
const S_ALPHA_DITHER: u32 = 1 << 16;
const S_MID: u32 = 1 << 17;
const S_TEXEL0: u32 = 1 << 18;
const S_TEXEL1: u32 = 1 << 19;
const S_USES_LOD: u32 = 1 << 20;
const S_NEXT_TEXEL: u32 = 1 << 21;
const S_CONVERT: u32 = 1 << 22;
const S_BILERP0: u32 = 1 << 23;
const S_BILERP1: u32 = 1 << 24;
const S_NOISE_TWICE: u32 = 1 << 25;
/// Where the rasterizer's flags have the scale's power of two (`RASTERIZATION_UPSCALING_LOG2_BIT_OFFSET` of the shaders).
pub(crate) const S_UPSCALING_SHIFT: u32 = 26;
const S_NOISE: u32 = 1 << 28;
const S_STATIC_FORMAT: u32 = 1 << 29;
/// The shader takes its state from its constants.
pub(crate) const S_CONSTANTS: u32 = 1 << 30;

/// What color images can hold, with the numbers that the shaders use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Format {
    I4 = 0,
    #[default]
    I8 = 1,
    Rgba5551 = 2,
    Ia88 = 3,
    Rgba8888 = 4,
}

/// How often color and depth were in the same memory. See [`crate::Rdp::overlaps`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overlaps {
    /// Primitives whose color and depth images start at the same address. paraLLEl-RDP has a rule for that.
    pub same_address: u64,
    /// Primitives whose color and depth images overlap and start at different addresses. Each is drawn by itself, reads what was there
    /// before it, and writes its color and then its depth. **That order is a guess.** It is also slow.
    pub different_address: u64,
}

/// Where a batch draws to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Target {
    pub color: u32,
    pub depth: u32,
    pub width: u32,
    pub format: Format,
}

impl Target {
    /// The bytes of RDRAM that `height` lines of color have. It can go past the end of RDRAM, and then goes on at its start.
    pub(crate) fn color_bytes(&self, height: u32) -> Range<u32> {
        let pixels = self.width * height;
        let (start, bytes) = match self.format {
            Format::I4 | Format::I8 => (self.color, pixels),
            Format::Rgba5551 | Format::Ia88 => (self.color & !1, pixels * 2),
            Format::Rgba8888 => (self.color & !3, pixels * 4),
        };
        start..start + bytes
    }

    /// Whether color and depth start at different addresses, and share a byte in their first `height` lines. It can be too much, and never too little.
    pub(crate) fn overlaps(&self, height: u32, size: u32) -> bool {
        let (color, depth) = (self.color_bytes(height), self.depth_bytes(height));
        self.color != self.depth
            && wrapped(&color, size)
                .any(|c| wrapped(&depth, size).any(|d| c.start < d.end && d.start < c.end))
    }

    /// Whether color and depth start at the same address, and a pixel of color is not 2 bytes as one of depth is. Then the depth of a pixel is
    /// in the color of other pixels, which the same pass writes. The base's result depends on the order in which the GPU runs. Here it reads
    /// memory as it was before the batch, which is what the base gives where it does not depend on that order.
    pub(crate) fn same_address_other_size(&self) -> bool {
        self.color == self.depth && !matches!(self.format, Format::Rgba5551 | Format::Ia88)
    }

    /// The same for depth.
    pub(crate) fn depth_bytes(&self, height: u32) -> Range<u32> {
        let start = self.depth & !1;
        start..start + self.width * height * 2
    }

    /// The bytes of color and of depth on the lines from `top` up to `height`, which is all that primitives on those lines write: the
    /// shader that writes stores only pixels inside of their spans (`depth_blend.comp`), and those are on their lines.
    pub(crate) fn rows(&self, top: u32, height: u32) -> [Range<u32>; 2] {
        let top = top.min(height);
        let cut = |all: Range<u32>, skipped: Range<u32>| {
            all.start + (skipped.end - skipped.start)..all.end
        };
        [
            cut(self.color_bytes(height), self.color_bytes(top)),
            cut(self.depth_bytes(height), self.depth_bytes(top)),
        ]
    }
}

/// Every register that commands set: the last command of each kind, or 0 for one that was not given yet (no such command is 0).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Registers {
    /// From command 0x2A (Set Key GB) up to 0x3F (Set Color Image). Commands that set nothing stay 0.
    pub last: [u64; 22],
    /// Set Tile, for each tile.
    pub tiles: [u64; 8],
    /// Set Tile Size, for each tile. A load sets it too, in the same form.
    pub sizes: [u64; 8],
    /// How many primitives there were, for the noise. It wraps.
    pub primitives: u32,
}

forge_state::state_struct!(Registers { last, tiles, sizes, primitives });

/// `count` bits from bit `first` on.
const fn bits(word: u64, first: u32, count: u32) -> u32 {
    ((word >> first) & ((1 << count) - 1)) as u32
}

/// A number with a sign that has `count` bits.
const fn signed(value: u32, count: u32) -> i32 {
    ((value << (32 - count)) as i32) >> (32 - count)
}

impl Registers {
    fn get(&self, command: usize) -> u64 {
        self.last[command - 0x2A]
    }

    pub(crate) fn target(&self) -> Target {
        let (color, depth) = (self.get(0x3F), bits(self.get(0x3E), 0, 24));
        if color == 0 {
            return Target { depth, ..Target::default() };
        }
        let format = match (bits(color, 51, 2), bits(color, 53, 3)) {
            (0, _) => Format::I4,
            (1, _) => Format::I8,
            (2, 0) => Format::Rgba5551,
            (2, _) => Format::Ia88,
            _ => Format::Rgba8888,
        };
        Target { color: bits(color, 0, 24), depth, width: bits(color, 32, 10) + 1, format }
    }

    /// The scissor box: left, top, right and bottom, in quarters of a pixel.
    fn scissor(&self) -> [u32; 4] {
        let word = self.get(0x2D);
        [bits(word, 44, 12), bits(word, 32, 12), bits(word, 12, 12), bits(word, 0, 12)]
    }

    /// A tile as the shaders get it.
    fn tile(&self, tile: usize) -> [u32; 8] {
        let (size, word) = (self.sizes[tile & 7], self.tiles[tile & 7]);
        let mut out = [
            bits(size, 44, 12),
            bits(size, 12, 12),
            bits(size, 32, 12),
            bits(size, 0, 12),
            0,
            0,
            0,
            0,
        ];
        if word == 0 {
            // Nothing set this tile yet: 16 bits, and no bit else.
            out[6] = 2 << 8;
            return out;
        }
        let (mask_s, mask_t) = (bits(word, 4, 4), bits(word, 14, 4));
        // Mirror and clamp, for S and T. Without a mask, a tile clamps.
        let mut flags = bits(word, 8, 1) << 1
            | bits(word, 9, 1)
            | bits(word, 18, 1) << 3
            | bits(word, 19, 1) << 2;
        if mask_s == 0 {
            flags |= 1;
        }
        if mask_t == 0 {
            flags |= 1 << 2;
        }
        out[4] = bits(word, 32, 9) << 3;
        out[5] = bits(word, 41, 9) << 3;
        out[6] = bits(word, 53, 3)
            | bits(word, 51, 2) << 8
            | bits(word, 20, 4) << 16
            | mask_s.min(10) << 24;
        out[7] = bits(word, 0, 4) | mask_t.min(10) << 8 | bits(word, 10, 4) << 16 | flags << 24;
        out
    }
}

/// Each part of a primitive's color or alpha combination: (a - b) * c + d.
type Inputs = [u32; 4];

/// The combiner's inputs: color and alpha of the first cycle, then of the second.
fn combiner(word: u64) -> [Inputs; 4] {
    let b = |first, count| bits(word, first, count);
    [
        [b(52, 4), b(28, 4), b(47, 5), b(15, 3)],
        [b(44, 3), b(12, 3), b(41, 3), b(9, 3)],
        [b(37, 4), b(24, 4), b(32, 5), b(6, 3)],
        [b(21, 3), b(3, 3), b(18, 3), b(0, 3)],
    ]
}

/// The kinds of input that the shader works out. All others are constants, which each primitive has, or 0.
fn normalized([a, b, c, d]: Inputs, alpha: bool) -> Inputs {
    let keep =
        |value: u32, kept: &[u32], zero: u32| if kept.contains(&value) { value } else { zero };
    if alpha {
        let add = [0, 1, 2, 4, 6];
        [keep(a, &add, 7), keep(b, &add, 7), keep(c, &[0, 1, 2, 4], 7), keep(d, &add, 7)]
    } else {
        [
            keep(a, &[0, 1, 2, 4, 6, 7], 8),
            keep(b, &[0, 1, 2, 4, 7], 8),
            keep(c, &[0, 1, 2, 4, 7, 8, 9, 11, 13, 15], 16),
            keep(d, &[0, 1, 2, 4, 6], 7),
        ]
    }
}

/// Whether a cycle reads texel 0 (`which` 1) or texel 1 (`which` 2).
fn reads_texel(color: Inputs, alpha: Inputs, which: u32) -> bool {
    color.contains(&which) || color[2] == which + 7 || alpha.contains(&which)
}

const fn word(bytes: Inputs) -> u32 {
    bytes[0] | bytes[1] << 8 | bytes[2] << 16 | bytes[3] << 24
}

/// A primitive's edges and flags, before they are packed.
#[derive(Clone, Copy, Debug, Default)]
struct Edges {
    /// X of the long, upper and lower edge.
    x: [i32; 3],
    /// Their steps for each quarter of a line.
    dx: [i32; 3],
    yh: i32,
    ym: i32,
    yl: i32,
    flags: u32,
    /// The tile, and the highest level above it.
    tile: u32,
}

impl Edges {
    fn pack(&self) -> [u32; 8] {
        let half = |v: i32| v as u32 & 0xFFFF;
        let [xh, xm, xl] = self.x.map(|v| v as u32);
        let [dxh, dxm, dxl] = self.dx.map(|v| v as u32);
        [
            xh,
            xm,
            xl,
            half(self.yh) | half(self.ym) << 16,
            dxh,
            dxm,
            dxl,
            half(self.yl) | self.flags << 16 | self.tile << 24,
        ]
    }

    /// The first and last pixel that the edges reach on a quarter line.
    fn across(&self, y: i32) -> (i32, i32) {
        // With 64 bits, what is too much for the hardware's numbers is found.
        let [xh, xm, xl] = self.x.map(i64::from);
        let [dxh, dxm, dxl] = self.dx.map(i64::from);
        let (from_top, from_middle) = (i64::from(y - (self.yh & !3)), i64::from(y - self.ym));
        let long = xh + from_top * dxh;
        let short = if y < self.ym { xm + from_top * dxm } else { xl + from_middle * dxl };
        let pixel = |x: i64| (x >> 15).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if self.flags & FLIP != 0 {
            (pixel(long), pixel(short))
        } else {
            (pixel(short), pixel(long))
        }
    }

    /// The same as [`Edges::across`], as `interpolate_xs` of `shaders/binning.h` works it out: with numbers of 32 bits, where what is too
    /// much becomes the largest or smallest one. **It adds where an edge starts as if that had no sign.** So an edge that starts below 0
    /// and has reached 0 or more also counts as too much, and that happens in ordinary triangles.
    fn across_in_shader(&self, y: i32) -> (i32, i32) {
        let add = |steps: i32, step: i32, start: i32| {
            let sum = i64::from(steps) * i64::from(step) + i64::from(start as u32);
            match sum >> 32 {
                1.. => i32::MAX >> 15,
                ..=-2 => i32::MIN >> 15,
                _ => sum as i32 >> 15,
            }
        };
        let ([xh, xm, xl], [dxh, dxm, dxl]) = (self.x, self.dx);
        let (from_top, from_middle) = (y - (self.yh & !3), y - self.ym);
        let long = add(from_top, dxh, xh);
        let short = if y < self.ym { add(from_top, dxm, xm) } else { add(from_middle, dxl, xl) };
        if self.flags & FLIP != 0 { (long, short) } else { (short, long) }
    }

    /// The first and last pixel of the edges on the lines from `first` to `last`, as they are and as the shader has them.
    fn reach(&self, first: i32, last: i32) -> (i32, i32) {
        // Each edge is a straight line, so its extremes are at these lines. Where the shader's own numbers are too much is also from one line on,
        // or up to one, and so it is at one of these too.
        let lines = [first, last, (self.ym - 1).clamp(first, last), self.ym.clamp(first, last)];
        let (mut start, mut end) = (i32::MAX, i32::MIN);
        for y in lines {
            for (a, b) in [self.across(y), self.across_in_shader(y)] {
                start = start.min(a).min(b);
                end = end.max(a).max(b);
            }
        }
        (start, end)
    }

    /// The same as [`Edges::reach`], or nothing where the shader's numbers are not the edges' own: when an edge starts below 0, or gets to
    /// what 32 bits do not hold. Most triangles have neither.
    fn reach_in_range(&self, first: i32, last: i32) -> Option<(i32, i32)> {
        if self.x.iter().any(|x| *x < 0) {
            return None;
        }
        let [xh, xm, xl] = self.x.map(i64::from);
        let [dxh, dxm, dxl] = self.dx.map(i64::from);
        let from_top = |y: i32| i64::from(y - (self.yh & !3));
        let from_middle = |y: i32| i64::from(y - self.ym);
        // Each edge at the ends of the lines that it is on.
        let (a, b) = (xh + from_top(first) * dxh, xh + from_top(last) * dxh);
        let (mut start, mut end) = (a.min(b), a.max(b));
        if first < self.ym {
            let (a, b) = (xm + from_top(first) * dxm, xm + from_top(last.min(self.ym - 1)) * dxm);
            (start, end) = (start.min(a).min(b), end.max(a).max(b));
        }
        if last >= self.ym {
            let (a, b) = (xl + from_middle(first.max(self.ym)) * dxl, xl + from_middle(last) * dxl);
            (start, end) = (start.min(a).min(b), end.max(a).max(b));
        }
        Some((i32::try_from(start).ok()? >> 15, i32::try_from(end).ok()? >> 15))
    }

    /// The most squares of the picture that the binning shader can take for it. **It has to be too much rather than too little:** it decides if
    /// a batch still fits into the buffers. The shader also has a limit of its own.
    ///
    /// Unlike the base, this counts what is wholly beside the scissor box: the shader moves that to the box's edge, and takes squares there.
    fn squares(&self, scissor: [u32; 4]) -> usize {
        let [left, top, right, bottom] = scissor.map(|v| v as i32);
        // Whole lines, as the shader looks at them.
        let first = self.yh.max(top & !3);
        let last = (self.yl - 1).min(((bottom + 3) & !3) - 1);
        if last < first {
            return 0;
        }
        let (start, end) =
            self.reach_in_range(first, last).unwrap_or_else(|| self.reach(first, last));
        // Past about 2047, the hardware's numbers are too small for it, and it can be anywhere. Everything has a pixel to spare, as the
        // shader rounds in another way.
        let anywhere = start < -2040 || end > 2040;
        let (start, end) = if anywhere { (0, i32::MAX - 1) } else { (start - 2, end + 2) };
        let (low, high) = (left >> 2, ((right + 4) >> 2) - 1);
        let edge = |x: i32| x.max(low).min(high).clamp(0, SIZE as i32 - 1);
        let tile = TILE as i32;
        let across = edge(end) / tile - edge(start) / tile + 1;
        let down = last / (4 * tile) - first.max(0) / (4 * tile) + 1;
        (across.max(0) * down.max(0)) as usize
    }
}

/// Which number of a primitive's part of [`Batch::derived`] has the delta of depth.
const DERIVED_DZ: usize = 11;

/// Things that many primitives share, each kept once.
#[derive(Clone, Debug)]
struct Shared<const N: usize> {
    list: Vec<[u32; N]>,
    last: usize,
}

impl<const N: usize> Default for Shared<N> {
    fn default() -> Self {
        Shared { list: Vec::new(), last: 0 }
    }
}

impl<const N: usize> Shared<N> {
    fn add(&mut self, value: [u32; N]) -> u32 {
        if self.list.get(self.last) != Some(&value) {
            self.last = self.list.iter().rposition(|v| *v == value).unwrap_or_else(|| {
                self.list.push(value);
                self.list.len() - 1
            });
        }
        self.last as u32
    }
}

/// One pass of the GPU: loads into TMEM, and then primitives that all draw to the same place.
#[derive(Clone, Debug, Default)]
pub(crate) struct Batch {
    pub target: Target,
    pub triangles: Vec<u32>,
    pub attributes: Vec<u32>,
    pub derived: Vec<u32>,
    pub scissors: Vec<u32>,
    statics: Shared<8>,
    blends: Shared<4>,
    tiles: Shared<8>,
    pub indices: Vec<u32>,
    pub span_offsets: Vec<u32>,
    pub span_jobs: Vec<u32>,
    pub uploads: Vec<u32>,
    /// What the loads read. It can go past the end of RDRAM.
    pub loads: Vec<Range<u32>>,
    /// How many squares the primitives could touch together.
    squares: usize,
    /// How many lines they could touch.
    pub height: u32,
    /// The same for the last primitive alone.
    last_height: u32,
    /// The first line that a primitive has, if one has any. Nothing is written above it.
    pub top: Option<u32>,
    /// See [`Batch::overlaps`].
    alone: bool,
    /// Something can write depth.
    depth_written: bool,
    /// How many fewer than [`STATIC_STATES`] it takes.
    pub(crate) reserved_states: usize,
    /// What the last primitive got from the registers, while they have not changed. It is only a shortcut.
    known: Option<Known>,
    /// For each tile, the registers (Set Tile Size and Set Tile) that it was last added with, and its place in `tiles`. It is only a
    /// shortcut.
    placed: [Option<([u64; 2], u32)>; 8],
}

/// What a primitive gets from the registers that are not about its place: the same for each primitive until one of them changes.
#[derive(Clone, Copy, Debug)]
struct Known {
    /// The tile and levels of the primitive that it was worked out for.
    tile: u32,
    /// Its part of [`Batch::derived`], without the delta of depth.
    derived: [u32; 14],
    /// The places of its states, as the first number in [`Batch::indices`] has them, and of its tiles.
    states: u32,
    tiles: [u32; 2],
}

/// `range`, which can go past the end, as one or two ranges inside of `size` (a power of two).
pub(crate) fn wrapped(range: &Range<u32>, size: u32) -> impl Iterator<Item = Range<u32>> + use<> {
    let length = (range.end - range.start).min(size);
    let start = range.start & (size - 1);
    let first = start..(start + length).min(size);
    let second = 0..length - (first.end - first.start);
    [first, second].into_iter().filter(|r| !r.is_empty())
}

impl Batch {
    /// An empty batch with the room of this one.
    pub(crate) fn emptied(self) -> Batch {
        fn empty<T>(mut list: Vec<T>) -> Vec<T> {
            list.clear();
            list
        }
        fn none<const N: usize>(shared: Shared<N>) -> Shared<N> {
            Shared { list: empty(shared.list), last: 0 }
        }
        Batch {
            triangles: empty(self.triangles),
            attributes: empty(self.attributes),
            derived: empty(self.derived),
            scissors: empty(self.scissors),
            statics: none(self.statics),
            blends: none(self.blends),
            tiles: none(self.tiles),
            indices: empty(self.indices),
            span_offsets: empty(self.span_offsets),
            span_jobs: empty(self.span_jobs),
            uploads: empty(self.uploads),
            loads: empty(self.loads),
            ..Batch::default()
        }
    }

    /// Forgets what the last primitive got from the registers. It has to be called when one of them changes, but for the images' addresses
    /// (0x3D to 0x3F) and the primitive's depth (0x2E), which are read for each primitive.
    fn registers_changed(&mut self) {
        self.known = None;
    }

    pub(crate) fn primitives(&self) -> usize {
        self.triangles.len() / 8
    }

    pub(crate) fn loaded(&self) -> usize {
        self.uploads.len() / 16
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.triangles.is_empty() && self.uploads.is_empty()
    }

    pub(crate) fn statics(&self) -> &[[u32; 8]] {
        &self.statics.list
    }

    /// The parts that the shaders get, as words.
    pub(crate) fn shared(&self) -> [&[u32]; 3] {
        [
            self.statics.list.as_flattened(),
            self.blends.list.as_flattened(),
            self.tiles.list.as_flattened(),
        ]
    }

    /// Whether it draws anything. Primitives can be wholly above or below the scissor box.
    pub(crate) fn draws(&self) -> bool {
        self.target.width != 0 && self.height != 0 && !self.span_jobs.is_empty()
    }

    /// About how many pixels the GPU works on for it: those of its lines once, and those of each primitive's squares.
    pub(crate) fn pixels(&self) -> usize {
        let lines = self.height.saturating_sub(self.top.unwrap_or(self.height)) as usize;
        self.target.width as usize * lines + self.squares * TILE * TILE
    }

    /// Whether something in it can write depth.
    pub(crate) fn writes_depth(&self) -> bool {
        self.depth_written
    }

    /// Whether nothing more fits.
    pub(crate) fn full(&self) -> bool {
        self.statics.list.len() + self.reserved_states >= STATIC_STATES
            || self.blends.list.len() >= BLEND_STATES
            || self.tiles.list.len() + 8 > TILE_INFOS
            || self.primitives() >= PRIMITIVES
            // One primitive has up to 1,025 lines, which are 17 jobs of 64.
            || self.span_jobs.len() / 2 * GROUP + SIZE + GROUP > SPANS
            || self.squares + (SIZE / TILE) * (SIZE / TILE) > TILE_INSTANCES
            || self.loaded() + 1 >= TMEM_INSTANCES
    }

    /// Whether this batch could write to a part of `range`. Loads come before all drawing in a batch, so then the load needs a new one.
    fn draws_over(&self, range: &Range<u32>, size: u32) -> bool {
        if self.primitives() == 0 {
            return false;
        }
        let meets = |written: Range<u32>| {
            wrapped(&written, size)
                .any(|w| wrapped(range, size).any(|r| r.start < w.end && w.start < r.end))
        };
        meets(self.target.color_bytes(self.height))
            || self.depth_written && meets(self.target.depth_bytes(self.height))
    }

    /// Adds a primitive, or changes nothing and gives `false` if the batch has to run first.
    fn draw(
        &mut self,
        r: &mut Registers,
        mut edges: Edges,
        attributes: &mut [u32; 32],
        size: u32,
    ) -> bool {
        let modes = r.get(0x2F);
        let scissor = r.scissor();
        let scissor_word = r.get(0x2D);
        let cycle = bits(modes, 52, 2);
        let last_line = (edges.yl - 1).min(scissor[3] as i32 - 1) >> 2;
        let last_height = (last_line + 1).max(0) as u32;
        // One whose images overlap is alone, as each primitive has to see what the one before it wrote.
        // Nothing new can overlap on lines that the primitives before it have too.
        let alone = if self.primitives() != 0 && last_height <= self.height {
            self.alone
        } else {
            self.target.overlaps(self.height.max(last_height), size)
        };
        if self.primitives() != 0 && (alone || self.alone) {
            return false;
        }
        self.alone = alone;

        // A middle corner above the first line is never seen.
        if edges.ym < edges.yh & !3 {
            edges.ym = i32::from(i16::MAX);
        }
        if bits(scissor_word, 25, 1) != 0 {
            edges.flags |= FIELD | if bits(scissor_word, 24, 1) != 0 { KEEP_ODD } else { 0 };
        }
        if cycle >= 2 {
            edges.flags |= FILL_COPY;
        }

        self.squares += edges.squares(scissor);
        self.last_height = last_height;
        self.height = self.height.max(self.last_height);
        let first_line = edges.yh.max(scissor[1] as i32) >> 2;
        if last_line < first_line {
            self.span_offsets.extend([0, 0, u32::MAX, 0]);
        } else {
            self.top = Some(self.top.map_or(first_line as u32, |top| top.min(first_line as u32)));
            // One line more, as some modes look at the next one: so up to 1,025, as there are up to 1,024 lines.
            let lines = (last_line - first_line + 2).min(SIZE as i32 + 1) as usize;
            self.span_offsets.extend([
                (self.span_jobs.len() / 2 * GROUP) as u32,
                first_line as u32,
                last_line as u32,
                0,
            ]);
            for job in 0..lines.div_ceil(GROUP) {
                let line = first_line as u32 + (job * GROUP) as u32;
                self.span_jobs.extend([
                    self.primitives() as u32 | line << 16,
                    (last_line + 1) as u32 & 0xFFFF,
                ]);
            }
        }
        self.triangles.extend(edges.pack());

        // How much depth changes from one pixel to the next.
        let primitive_depth = modes >> 2 & 1 != 0;
        let depth_word = r.get(0x2E);
        let dz = if primitive_depth {
            let z = bits(depth_word, 16, 15) << 16;
            attributes[18] = z;
            let dz = bits(depth_word, 0, 16);
            for step in [22, 26, 30] {
                attributes[step] = 0;
            }
            dz
        } else {
            let part = |v: u32| {
                let v = v as i32 >> 16;
                if v < 0 { !v & 0x7FFF } else { v }
            };
            match part(attributes[22]) + part(attributes[30]) {
                0x8000.. => 0x8000,
                0 => 1,
                dz => 1 << (32 - dz.leading_zeros()),
            }
        };
        self.attributes.extend(&attributes[..]);
        let mut dz_small = 0;
        for (mask, bit) in [(0xFF00, 8), (0xF0F0, 4), (0xCCCC, 2), (0xAAAA, 1)] {
            if dz & mask != 0 {
                dz_small |= bit;
            }
        }

        let known = match self.known {
            Some(known) if known.tile == edges.tile => known,
            _ => {
                let known = self.know(r, edges.tile);
                *self.known.insert(known)
            }
        };
        let mut derived = known.derived;
        derived[DERIVED_DZ] |= dz & 0xFFFF | dz_small << 16;
        self.derived.extend(derived);
        self.scissors.extend(scissor);
        let first = known.states | (self.loaded() as u32) << 16;
        self.indices.extend([first, 0, known.tiles[0], known.tiles[1]]);
        self.depth_written |= modes >> 5 & 1 != 0;
        r.primitives = r.primitives.wrapping_add(1);
        true
    }

    /// Works out what a primitive with this tile gets from the registers, and adds the states and tiles that it uses.
    fn know(&mut self, r: &Registers, tile: u32) -> Known {
        let modes = r.get(0x2F);
        let m = |bit: u32, flag: u32| if modes >> bit & 1 != 0 { flag } else { 0 };
        let scissor_word = r.get(0x2D);
        let cycle = bits(modes, 52, 2);
        let dither = bits(modes, 36, 4);
        let inputs = combiner(r.get(0x3C));
        let mut derived = [0; 14];
        for cycle in 0..2 {
            derived[cycle * 4..][..4].copy_from_slice(&constants(
                r,
                inputs[cycle * 2],
                inputs[cycle * 2 + 1],
            ));
        }
        let color = |command: usize| bits(r.get(command), 0, 32).swap_bytes();
        derived[8..11].copy_from_slice(&[color(0x38), color(0x39), bits(r.get(0x37), 0, 32)]);
        derived[DERIVED_DZ] = bits(r.get(0x3A), 40, 5) << 24;
        // Before the first Set Convert, they are 0.
        let convert = r.get(0x2C);
        let factor = |first| {
            if convert == 0 {
                0
            } else {
                (2 * signed(bits(convert, first, 9), 9) + 1) as u32 & 0xFFFF
            }
        };
        derived[12] = factor(45) | factor(36) << 16;
        derived[13] = factor(27) | factor(18) << 16;

        let mut flags = m(51, S_PERSPECTIVE)
            | m(50, S_DETAIL)
            | m(49, S_SHARPEN)
            | m(48, S_LOD)
            | m(47, S_TLUT)
            | m(46, S_TLUT_TYPE)
            | m(45, S_SAMPLE)
            | m(44, S_MID)
            | m(43, S_BILERP0)
            | m(42, S_BILERP1)
            | m(41, S_CONVERT)
            | m(13, S_ALPHA_COVERAGE)
            | m(12, S_COVERAGE_TIMES_ALPHA)
            | m(3, S_AA)
            | m(1, S_ALPHA_DITHER)
            | m(0, S_ALPHA_TEST)
            | [0, S_TWO_CYCLES, S_COPY, S_FILL][cycle as usize]
            | if bits(scissor_word, 25, 1) != 0 { S_FIELD } else { 0 }
            | if bits(scissor_word, 24, 1) != 0 { S_KEEP_ODD } else { 0 };
        let format = self.texture_state(r, tile, &inputs, &mut flags);
        noise_state(&inputs, dither, &mut flags);
        let state = static_state(flags, dither, format, &inputs);

        let blends = |first: u32| {
            word([
                bits(modes, first, 2),
                bits(modes, first - 4, 2),
                bits(modes, first - 8, 2),
                bits(modes, first - 12, 2),
            ])
        };
        let blend = [
            blends(30),
            blends(28),
            m(4, 1)
                | m(5, 1 << 1)
                | m(14, 1 << 3)
                | m(6, 1 << 4)
                | m(7, 1 << 5)
                | if cycle == 1 { 1 << 6 } else { 0 }
                | m(3, 1 << 7)
                // Before the first Set Other Modes, there is no dither.
                | if dither >> 2 == 3 || modes == 0 { 0 } else { 1 << 8 },
            bits(modes, 8, 2) | bits(modes, 10, 2) << 8,
        ];
        let states = self.statics.add(state) | self.blends.add(blend) << 8;
        let [a, b, c, d, e, f, g, h]: [u32; 8] = std::array::from_fn(|tile| {
            let registers = [r.sizes[tile], r.tiles[tile]];
            match self.placed[tile] {
                Some((of, place)) if of == registers => place,
                _ => {
                    let place = self.tiles.add(r.tile(tile));
                    self.placed[tile] = Some((registers, place));
                    place
                }
            }
        });
        Known { tile, derived, states, tiles: [word([a, b, c, d]), word([e, f, g, h])] }
    }

    /// Counts the last primitive, which can touch lines up to its last one, at any X. So it can count too many, and never too few. Drawing in
    /// fill and copy mode counts too, as the shader reads depth there.
    fn count(&self, size: u32, overlaps: &mut Overlaps) {
        let (target, height) = (&self.target, self.last_height);
        if height == 0 || target.width == 0 {
        } else if target.color == target.depth {
            overlaps.same_address += 1;
        } else if self.alone && target.overlaps(height, size) {
            // When nothing overlaps on all lines of the batch, nothing does on fewer.
            overlaps.different_address += 1;
        }
    }

    /// Whether its one primitive draws where color and depth overlap at different addresses.
    pub(crate) fn overlaps(&self) -> bool {
        self.alone
    }

    /// Finds what a primitive needs of its textures, and their one format and size if all that it can use have the same.
    fn texture_state(
        &self,
        r: &Registers,
        tile: u32,
        inputs: &[Inputs; 4],
        flags: &mut u32,
    ) -> Option<(u32, u32)> {
        if *flags & S_FILL != 0 {
            return None;
        }
        let format = |tile: u32| {
            let info = r.tile(tile as usize)[6];
            (info & 0xFF, info >> 8 & 0xFF)
        };
        let first = format(tile);
        if *flags & S_COPY == 0 {
            let two = *flags & S_TWO_CYCLES != 0;
            let [c0, a0, c1, a1] = *inputs;
            let (mut texel0, texel1, next, lod) = if two {
                (
                    reads_texel(c0, a0, 1) || reads_texel(c1, a1, 2),
                    reads_texel(c0, a0, 2) || reads_texel(c1, a1, 1),
                    false,
                    c0[2] == 13 || a0[2] == 0 || c1[2] == 13 || a1[2] == 0,
                )
            } else {
                (reads_texel(c1, a1, 1), false, reads_texel(c1, a1, 2), false)
            };
            let convert = *flags & S_CONVERT != 0;
            texel0 |= texel1 && convert;
            for (used, flag) in [
                (texel0, S_TEXEL0),
                (texel1, S_TEXEL1),
                (next, S_NEXT_TEXEL),
                (lod || *flags & S_LOD != 0, S_USES_LOD),
            ] {
                if used {
                    *flags |= flag;
                }
            }
            if !texel0 && !texel1 && !next {
                return None;
            }
            let mut levels = if *flags & S_LOD != 0 {
                tile >> 3
            } else {
                u32::from(texel1 && (!convert || *flags & S_BILERP1 != 0))
            };
            if *flags & S_DETAIL != 0 {
                levels += 1;
            }
            if (1..=levels.min(7)).any(|level| format(tile + level) != first) {
                return None;
            }
        }
        *flags |= S_STATIC_FORMAT;
        Some(first)
    }
}

/// Sets whether a primitive needs noise, and whether its two cycles need different ones.
fn noise_state(inputs: &[Inputs; 4], dither: u32, flags: &mut u32) {
    if dither & 3 == 2 || dither >> 2 == 2 {
        *flags |= S_NOISE;
        return;
    }
    if *flags & (S_COPY | S_FILL) != 0 {
        return;
    }
    let (first, second) = (*flags & S_TWO_CYCLES != 0 && inputs[0][0] == 7, inputs[2][0] == 7);
    if first || second || *flags & (S_ALPHA_TEST | S_ALPHA_DITHER) == S_ALPHA_TEST | S_ALPHA_DITHER
    {
        *flags |= S_NOISE;
    }
    if first && second {
        *flags |= S_NOISE_TWICE;
    }
}

/// The state that a shader is compiled for. Whatever cannot change its result is left out, so that fewer are needed.
fn static_state(
    mut flags: u32,
    dither: u32,
    format: Option<(u32, u32)>,
    inputs: &[Inputs; 4],
) -> [u32; 8] {
    let zero = word([0; 4]);
    let (texture_format, texture_size) = format.unwrap_or((0, 0));
    if flags & S_FILL != 0 {
        return [zero, zero, zero, zero, S_FILL, 0, 0, 0];
    }
    if flags & S_COPY != 0 {
        flags &= S_COPY
            | S_TLUT
            | S_TLUT_TYPE
            | S_STATIC_FORMAT
            | S_LOD
            | S_DETAIL
            | S_PERSPECTIVE
            | S_ALPHA_TEST;
        return [zero, zero, zero, zero, flags, 0, texture_size, texture_format];
    }
    if flags & (S_TWO_CYCLES | S_NEXT_TEXEL) == 0 {
        flags &= !(S_BILERP1 | S_CONVERT);
    }
    let [c0, a0, c1, a1] = *inputs;
    let [c0, a0, c1, a1] =
        [normalized(c0, false), normalized(a0, true), normalized(c1, false), normalized(a1, true)];
    [word(c0), word(a0), word(c1), word(a1), flags, dither, texture_size, texture_format]
}

/// The constant inputs of one cycle: four colors with alpha, for a, b, c and d.
fn constants(r: &Registers, color: Inputs, alpha: Inputs) -> [u32; 4] {
    let primitive_word = r.get(0x3A);
    let primitive = bits(primitive_word, 0, 32).swap_bytes();
    let environment = bits(r.get(0x3B), 0, 32).swap_bytes();
    let fraction = bits(primitive_word, 32, 8);
    let convert = r.get(0x2C);
    let (key_gb, key_r) = (r.get(0x2A), r.get(0x2B));
    let rgb = |v: u32| v & 0x00FF_FFFF;
    // A number of 9 bits: its high bits are in green, and its low ones in blue.
    let nine = |v: u32| (v >> 8 & 0xFF) << 8 | (v & 0xFF) << 16;
    let grey = |v: u32| v * 0x01_0101;
    let a = match color[0] {
        3 => rgb(primitive),
        5 => rgb(environment),
        _ => 0,
    };
    let b = match color[1] {
        3 => rgb(primitive),
        5 => rgb(environment),
        6 => bits(key_r, 8, 8) | bits(key_gb, 24, 8) << 8 | bits(key_gb, 8, 8) << 16,
        7 => nine(bits(convert, 9, 9)),
        _ => 0,
    };
    let c = match color[2] {
        3 => rgb(primitive),
        5 => rgb(environment),
        6 => bits(key_r, 0, 8) | bits(key_gb, 16, 8) << 8 | bits(key_gb, 0, 8) << 16,
        10 => grey(primitive >> 24),
        12 => grey(environment >> 24),
        14 => grey(fraction),
        15 => nine(bits(convert, 0, 9)),
        _ => 0,
    };
    let d = match color[3] {
        3 => rgb(primitive),
        5 => rgb(environment),
        _ => 0,
    };
    let top = |input: u32, with_fraction: bool| match input {
        3 => primitive & 0xFF00_0000,
        5 => environment & 0xFF00_0000,
        6 if with_fraction => fraction << 24,
        _ => 0,
    };
    [
        a | top(alpha[0], false),
        b | top(alpha[1], false),
        c | top(alpha[2], true),
        d | top(alpha[3], false),
    ]
}

/// Puts the high and low halves of numbers together: each of the 4 groups has 4 numbers, as the commands have them.
fn halves(words: &[u64], out: &mut [u32; 32], first: usize, order: [Option<usize>; 4]) {
    for (group, (high, low)) in [(0, 2), (1, 3), (4, 6), (5, 7)].into_iter().enumerate() {
        for (i, place) in order.iter().enumerate() {
            if let Some(place) = place {
                let shift = 48 - 16 * i as u32;
                out[first + group * 4 + place] =
                    bits(words[high], shift, 16) << 16 | bits(words[low], shift, 16);
            }
        }
    }
}

/// What [`take`] did with a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    /// It is in the batch, or it changed a register.
    Yes,
    /// The batch has to run first. Then the same command is given again.
    RunFirst,
    /// The end of a list.
    SyncFull,
}

/// Takes one whole command. `size` is how much RDRAM there is.
pub(crate) fn take(
    words: &[u64],
    r: &mut Registers,
    batch: &mut Batch,
    overlaps: &mut Overlaps,
    size: u32,
) -> Taken {
    let Some(&first) = words.first() else { return Taken::Yes };
    let command = bits(first, 56, 6) as usize;
    let draws = matches!(command, 0x08..=0x0F | 0x24 | 0x25 | 0x36);
    let loads = matches!(command, 0x30 | 0x33 | 0x34);
    if (draws || loads) && batch.full() {
        return Taken::RunFirst;
    }
    if draws {
        let target = r.target();
        if batch.primitives() == 0 {
            batch.target = target;
        } else if batch.target != target {
            return Taken::RunFirst;
        }
    }
    let cycle = bits(r.get(0x2F), 52, 2);
    let mut attributes = [0; 32];
    match command {
        0x08..=0x0F => {
            let edge = |i: usize| {
                (signed(bits(words[i], 32, 28), 28) >> 1, signed(bits(words[i], 2, 28), 28) >> 1)
            };
            let ((xl, dxl), (xh, dxh), (xm, dxm)) = (edge(1), edge(2), edge(3));
            let flip = bits(first, 55, 1) != 0;
            let offset = flip == (bits(words[2], 31, 1) != 0);
            let flags = if flip { FLIP } else { 0 }
                | if offset { DO_OFFSET } else { 0 }
                | if cycle == 2 { SKIP_XFRAC } else { 0 };
            let y = |at| signed(bits(first, at, 14), 14);
            let edges = Edges {
                x: [xh, xm, xl],
                dx: [dxh, dxm, dxl],
                yl: y(32),
                ym: y(16),
                yh: y(0),
                flags,
                tile: bits(first, 48, 6),
            };
            let mut at = 4;
            if command & 4 != 0 {
                halves(
                    &words[at..at + 8],
                    &mut attributes,
                    0,
                    [Some(0), Some(1), Some(2), Some(3)],
                );
                at += 8;
            }
            if command & 2 != 0 {
                // S, T and W. Z is between T and W in what the shaders get.
                halves(&words[at..at + 8], &mut attributes, 16, [Some(0), Some(1), Some(3), None]);
                at += 8;
            }
            if command & 1 != 0 {
                let (one, two) = (words[at], words[at + 1]);
                for (place, value) in [(18, one >> 32), (22, one), (26, two >> 32), (30, two)] {
                    attributes[place] = value as u32;
                }
            }
            if !batch.draw(r, edges, &mut attributes, size) {
                return Taken::RunFirst;
            }
        }
        0x24 | 0x25 | 0x36 => {
            let at = |shift| bits(first, shift, 12) as i32;
            let (xl, xh, yh) = (at(44) << 13, at(12) << 13, at(0));
            let yl = at(32) | if cycle >= 2 { 3 } else { 0 };
            let mut edges =
                Edges { x: [xh, xl, xl], dx: [0; 3], yh, ym: yl, yl, flags: FLIP, tile: 0 };
            if command != 0x36 {
                edges.tile = bits(first, 24, 3);
                edges.flags |= NATIVE_UPSCALED;
                if cycle == 2 {
                    edges.flags |= SKIP_XFRAC;
                }
                let second = words[1];
                let step = |shift| (signed(bits(second, shift, 16), 16) << 11) as u32;
                let (ds, dt) = (step(16), step(0));
                attributes[16] = bits(second, 48, 16) << 16;
                attributes[17] = bits(second, 32, 16) << 16;
                if command == 0x24 {
                    (attributes[20], attributes[25], attributes[29]) = (ds, dt, dt);
                } else {
                    (attributes[21], attributes[24], attributes[28]) = (dt, ds, ds);
                }
            }
            if !batch.draw(r, edges, &mut attributes, size) {
                return Taken::RunFirst;
            }
        }
        0x29 => return Taken::SyncFull,
        0x30 | 0x33 | 0x34 => {
            let load = Load::new(first, r.get(0x3D), command);
            // They are added first, and taken away again when the batch has to run before them.
            let (empty, before) = (batch.is_empty(), batch.loaded());
            if !load.uploads(r, &mut |(upload, reads)| {
                batch.uploads.extend(upload);
                batch.loads.push(reads);
            }) {
                return Taken::Yes;
            }
            let over = batch.loads[before..].iter().any(|reads| batch.draws_over(reads, size));
            if over || !empty && batch.loaded() >= TMEM_INSTANCES {
                batch.uploads.truncate(before * 16);
                batch.loads.truncate(before);
                return Taken::RunFirst;
            }
            let tile_size = 0x32 << 56 | first & 0x00FF_FFFF_FFFF_FFFF;
            if std::mem::replace(&mut r.sizes[load.tile], tile_size) != tile_size {
                batch.registers_changed();
            }
        }
        0x32 | 0x35 => {
            let list = if command == 0x32 { &mut r.sizes } else { &mut r.tiles };
            if std::mem::replace(&mut list[bits(first, 24, 3) as usize], first) != first {
                batch.registers_changed();
            }
        }
        0x2A..=0x2F | 0x37..=0x3F => {
            let changed = std::mem::replace(&mut r.last[command - 0x2A], first) != first;
            if changed && !matches!(command, 0x2E | 0x3D..=0x3F) {
                batch.registers_changed();
            }
        }
        _ => {}
    }
    if draws {
        batch.count(size, overlaps);
    }
    Taken::Yes
}

/// A load into TMEM. Sizes of texels are 0 to 3, for 4, 8, 16 and 32 bits.
#[derive(Clone, Copy, Debug)]
struct Load {
    command: usize,
    tile: usize,
    address: u32,
    width: u32,
    size: u32,
    sl: u32,
    tl: u32,
    sh: u32,
    th: u32,
}

/// What a shader gets for a load, and the bytes that it can read.
type Upload = ([u32; 16], Range<u32>);

impl Load {
    fn new(word: u64, image: u64, command: usize) -> Load {
        // Before the first Set Texture Image, its size is 0, as the base has it.
        let width = if image == 0 { 0 } else { bits(image, 32, 10) + 1 };
        Load {
            command,
            tile: bits(word, 24, 3) as usize,
            address: bits(image, 0, 24),
            width,
            size: bits(image, 51, 2),
            sl: bits(word, 44, 12),
            tl: bits(word, 32, 12),
            sh: bits(word, 12, 12),
            th: bits(word, 0, 12),
        }
    }

    /// Whether there is anything to load.
    fn is_something(&self) -> bool {
        if self.command == 0x33 {
            let texels = self.sh.wrapping_sub(self.sl).wrapping_add(1) & 0xFFF;
            (1..=2048).contains(&texels)
        } else {
            self.th >> 2 >= self.tl >> 2
                && (self.sh >> 2).wrapping_sub(self.sl >> 2).wrapping_add(1) & 0xFFF != 0
        }
    }

    /// Gives `add` the parts that it is done in: one, or more when it would go around TMEM more than once, or none if the base does not
    /// support it. If it does nothing at all, and does not set the tile's size either, this is `false`.
    fn uploads(&self, r: &Registers, add: &mut dyn FnMut(Upload)) -> bool {
        if !self.is_something() {
            return false;
        }
        let info = r.tile(self.tile);
        let (format, tile_size, stride) = (info[6] & 0xFF, info[6] >> 8 & 0xFF, info[5]);
        if self.command != 0x34 {
            self.part(r, 0).into_iter().for_each(add);
            return true;
        }
        let texels = (self.sh >> 2).wrapping_sub(self.sl >> 2).wrapping_add(1) & 0xFFF;
        let mut words = ((texels << tile_size) + 15) >> 4;
        if tile_size > self.size {
            words <<= tile_size - self.size;
        } else {
            words >>= self.size - tile_size;
        }
        let line = (words * 8).max(stride);
        let most = if format == 1 { 0x800 } else { 0x1000 };
        let lines = (self.th >> 2) - (self.tl >> 2) + 1;
        if line * lines <= most {
            self.part(r, 0).into_iter().for_each(add);
            return true;
        }
        // An even number of lines at a time, as each second one has its words swapped.
        let step = (most / line) & !1;
        if step == 0 {
            return false;
        }
        let parts = (0..lines).step_by(step as usize).filter_map(|done| {
            let tl = self.tl + (done << 2);
            let th = tl + ((lines - done).min(step) - 1) * 4;
            Load { tl, th, ..*self }.part(r, done * stride)
        });
        parts.for_each(add);
        true
    }

    fn part(&self, r: &Registers, offset: u32) -> Option<Upload> {
        const TILE: u32 = 0;
        const TLUT: u32 = 1;
        const BLOCK: u32 = 2;
        let info = r.tile(self.tile);
        let (format, tile_size, place, stride) =
            (info[6] & 0xFF, info[6] >> 8 & 0xFF, info[4], info[5]);
        let (yuv, size) = (format == 1, self.size);
        let mut mode = match self.command {
            0x30 => TLUT,
            0x33 => BLOCK,
            _ => TILE,
        };
        let unsupported = yuv && (tile_size != 2 || size != 2)
            || size == 0
            || tile_size == 3 && (format != 0 || mode == TLUT)
            || mode != TLUT && (size == 3 && tile_size < 2 || size == 2 && tile_size == 0);
        if unsupported {
            return None;
        }
        let mut stride = stride >> 1;
        let (width, height);
        let (mut x, mut y) = (self.sl, self.tl);
        // The most and the least words of 64 bits that one line can step over, and how fast lines change.
        let (mut most, mut least, mut dxt) = (0, 0, 0);
        if mode == BLOCK {
            height = 1;
            let dt = self.th;
            width = self.sh.wrapping_sub(self.sl).wrapping_add(1) & 0xFFF;
            let last_line = (((width - 1) >> (4 - size)) * dt) >> 11;
            if last_line == 0 {
                mode = TILE;
                stride = 0;
            } else {
                most = 2048u32.div_ceil(dt);
                least = 2048 / dt;
                // If what is too much never adds up to one step, each line has as many words.
                let uneven = most != least && (dt * most - 2048) * last_line >= dt;
                if !uneven {
                    least = most;
                }
                dxt = dt << 5;
                if tile_size == 3 || yuv {
                    stride <<= 1;
                    if uneven && tile_size != size {
                        return None;
                    }
                }
                if size > tile_size {
                    return None;
                }
                let more = tile_size - size;
                most = (most << more) + (stride >> 2);
                least = (least << more) + (stride >> 2);
                dxt >>= more;
                stride >>= 2;
            }
        } else {
            (x, y) = (self.sl >> 2, self.tl >> 2);
            width = (self.sh >> 2).wrapping_sub(x).wrapping_add(1) & 0xFFF;
            height = (self.th >> 2) - y + 1;
        }
        if width == 0 || height > 1 && mode == TLUT {
            return None;
        }
        let effective = match size {
            1 => width.next_multiple_of(8),
            2 if mode == TLUT => width,
            2 => width.next_multiple_of(4),
            _ => width.next_multiple_of(2),
        };
        let width = match tile_size {
            0 => width.next_multiple_of(16) >> 2,
            1 => width.next_multiple_of(8) >> 1,
            2 if yuv => width.next_multiple_of(4) >> 1,
            2 => width.next_multiple_of(4),
            _ => width.next_multiple_of(2),
        };
        let start = self.address + ((self.width * y + x) << (size - 1));
        let line = if mode == BLOCK { effective } else { self.width };
        // One read is at most 7 bytes past where its texel starts, and the first one can start at an odd address. In no path is a
        // texel more than 4 bytes for each step of `width` or `effective`, with up to 8 bytes more for what is rounded up.
        let bytes = (((height - 1) * line) << (size - 1)) + 4 * width.max(effective) + 16;
        let upload = [
            width,
            height,
            most,
            least,
            start,
            line,
            size,
            effective,
            (place + offset) & 0xFFF,
            stride,
            tile_size,
            format,
            mode,
            stride,
            dxt,
            0,
        ];
        Some((upload, start..start + bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_give_the_same_lines_as_the_base_s_floating_point() {
        for stride in 1..=4096u32 {
            let inverse = 1.0f32 / stride as f32;
            for offset in 0..2048u32 {
                assert_eq!(
                    offset / stride,
                    ((offset as f32 + 0.5) * inverse) as u32,
                    "{offset} / {stride}"
                );
            }
        }
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn a_range_past_the_end_goes_on_at_the_start() {
        let all = |range: Range<u32>| wrapped(&range, 0x1000).collect::<Vec<_>>();
        assert_eq!(all(0..16), [0..16]);
        assert_eq!(all(0xFF0..0x1010), [0xFF0..0x1000, 0..16]);
        assert_eq!(all(0x2FF0..0x3000), [0xFF0..0x1000]);
        assert_eq!(all(5..5), []);
        assert_eq!(all(8..0x9000), [8..0x1000, 0..8], "everything, once");
    }

    #[test]
    fn texture_rectangles_and_only_they_are_shaded_at_the_native_resolution_when_upscaled() {
        // Each command, with a rectangle or a triangle from (16, 16) to (32, 32).
        let mut triangle = [0; 12];
        triangle[..4].copy_from_slice(&[
            0x80 << 32 | 0x40_0040,
            0x80 << 48,
            0x40 << 48,
            0x40 << 48,
        ]);
        let rectangle = [0x0008_0080 << 32 | 0x0004_0040, 0x0400_0400];
        let commands: [(u64, &[u64]); 5] = [
            (0x24, &rectangle),
            (0x25, &rectangle),
            (0x36, &rectangle[..1]),
            (0x08, &triangle[..4]),
            (0x0A, &triangle),
        ];
        for (command, words) in commands {
            let mut words = words.to_vec();
            words[0] |= command << 56;
            let (mut registers, mut batch, mut overlaps) =
                (Registers::default(), Batch::default(), Overlaps::default());
            take(&words, &mut registers, &mut batch, &mut overlaps, 0x80_0000);
            assert_eq!(batch.primitives(), 1, "{command:#x} draws");
            let flags = batch.triangles[7] >> 16 & 0xFF;
            assert_eq!(
                flags & NATIVE_UPSCALED != 0,
                matches!(command, 0x24 | 0x25),
                "{command:#x}: {flags:#x}"
            );
        }
    }

    /// Numbers that are the same each time (SplitMix64).
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, end: u64) -> i32 {
            (self.next() % end) as i32
        }
    }

    /// The checksum (FNV-1a over its bytes) of `shaders/binning.h` that [`shader_takes`] and [`Edges::across_in_shader`] were last compared with, line by line.
    const BINNING: u64 = 12633104117121222881;

    #[test]
    fn the_copy_of_the_binning_shader_is_of_the_shader_that_is_there() {
        let text = include_bytes!("../shaders/binning.h");
        let sum = text.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01B3)
        });
        assert_eq!(
            sum, BINNING,
            "shaders/binning.h changed: compare shader_takes and across_in_shader with it again, then record {sum}"
        );
    }

    /// Whether the binning shader takes a square for a primitive: a copy of `bin_primitive` of `shaders/binning.h`, at the original size. **It is a copy,**
    /// with `Edges::across_in_shader` for `interpolate_xs`, so it can drift: the test above notices when the shader changes. `lo` and `hi` are the
    /// first and last pixel of the square.
    fn shader_takes(e: &Edges, lo: [i32; 2], hi: [i32; 2], scissor: [u32; 4]) -> bool {
        let [left, top, right, bottom] = scissor.map(|v| v as i32);
        let (low_y, high_y) = (lo[1].max(top >> 2), hi[1].min(((bottom + 3) >> 2) - 1));
        let (start, end) = ((low_y * 4).max(e.yh), (high_y * 4 + 3).min(e.yl - 1));
        if end < start {
            return false;
        }
        let ys = [start, end, (e.ym - 1).clamp(start, end), e.ym.clamp(start, end)];
        let sides = ys.map(|y| e.across_in_shader(y));
        let most = sides.iter().map(|s| s.0.unsigned_abs().max(s.1.unsigned_abs())).max().unwrap();
        let (mut first, mut last) =
            (sides.iter().map(|s| s.0).min().unwrap(), sides.iter().map(|s| s.1).max().unwrap());
        if most > 2047 {
            (first, last) = (0, i32::MAX);
        }
        let bias = if e.flags & FILL_COPY != 0 { 4 } else { 3 };
        let (low, high) = (left >> 2, ((right + bias) >> 2) - 1);
        // As GLSL's clamp: the lower limit first, then the upper one.
        let edge = |x: i32| x.max(low).min(high);
        edge(first).max(lo[0]) <= edge(last).min(hi[0])
    }

    #[test]
    fn the_estimate_of_squares_is_never_less_than_what_the_shader_takes() {
        estimate_against_shader(1, 6000);
    }

    /// `N64_RDP_TRIANGLES=1000000 cargo test --release -p n64-rdp --lib many_triangles -- --ignored --nocapture`
    #[test]
    #[ignore = "it takes long"]
    fn the_estimate_is_enough_for_many_triangles_at_the_edges() {
        let count =
            std::env::var("N64_RDP_TRIANGLES").ok().and_then(|v| v.parse().ok()).unwrap_or(200_000);
        estimate_against_shader(2, count);
        println!("{count} triangles");
    }

    /// Triangles at random, and every second one at the edges: of the picture and of the scissor box, with steps that are very small, very large or 0. Some are empty.
    fn estimate_against_shader(seed: u64, count: usize) {
        let mut r = Random(seed);
        let (mut taken_at_all, mut beside, mut quick) = (0, 0, 0);
        for i in 0..count {
            let edge_case = i % 2 == 1;
            let wide = r.below(3) == 0;
            let at_edge = |r: &mut Random| {
                let edge = [0, 1023, 1024, -1, 2047, -2048, 320, 640][r.below(8) as usize];
                (edge << 15) + r.below(5 << 15) - (2 << 15)
            };
            let x = |r: &mut Random| {
                if edge_case {
                    at_edge(r)
                } else if wide {
                    r.next() as i32 >> 4
                } else {
                    (r.below(1400) - 300) << 15
                }
            };
            let dx = |r: &mut Random| match (edge_case, r.below(6)) {
                (true, 0) => 0,
                (true, 1) => r.below(3) - 1,
                (true, 2) => {
                    [i32::MAX >> 4, i32::MIN >> 4, 1 << 26, -(1 << 26)][r.below(4) as usize]
                }
                _ if wide => r.next() as i32 >> 6,
                _ => r.below(1 << 16) - (1 << 15),
            };
            let mut y = [0; 3].map(|_| r.below(4800) - 300);
            if r.below(4) != 0 {
                y.sort_unstable();
            }
            let edges = Edges {
                x: [x(&mut r), x(&mut r), x(&mut r)],
                dx: [dx(&mut r), dx(&mut r), dx(&mut r)],
                yh: y[0],
                ym: y[1],
                yl: y[2],
                flags: r.next() as u32 & (FLIP | FILL_COPY),
                tile: 0,
            };
            let (first, last) = (r.below(4400) - 200, r.below(900));
            if let Some(reach) = edges.reach_in_range(first, first + last) {
                assert_eq!(reach, edges.reach(first, first + last), "{edges:?} {first} {last}");
                quick += 1;
            }
            let mut scissor = [0; 4].map(|_| r.below(4096) as u32);
            if edge_case && r.below(2) == 0 {
                scissor =
                    [0, 0, 1024 * 4, 1024 * 4].map(|v: u32| v.saturating_sub(r.below(8) as u32));
            }
            if r.below(4) != 0 {
                scissor = [
                    scissor[0].min(scissor[2]),
                    scissor[1].min(scissor[3]),
                    scissor[0].max(scissor[2]),
                    scissor[1].max(scissor[3]),
                ];
            }
            let mut taken = 0;
            for row in 0..(SIZE / TILE) as i32 {
                for column in 0..(SIZE / TILE) as i32 {
                    let lo = [column * 8, row * 8];
                    taken += usize::from(shader_takes(&edges, lo, [lo[0] + 7, lo[1] + 7], scissor));
                }
            }
            assert!(
                edges.squares(scissor) >= taken,
                "{} < {taken}: {edges:?}, {scissor:?}",
                edges.squares(scissor)
            );
            taken_at_all += usize::from(taken != 0);
            let reach = edges.across(edges.yh.max(scissor[1] as i32));
            beside += usize::from(taken != 0 && reach.0.max(reach.1) < scissor[0] as i32 >> 2);
        }
        assert!(
            taken_at_all > count / 6 && beside > count / 120 && quick > count / 10,
            "this hardly tested anything: {taken_at_all}, {beside}, {quick}"
        );
    }

    #[test]
    fn random_commands_never_panic_and_a_batch_stays_inside_of_its_limits() {
        for size in [0x40_0000, 0x80_0000] {
            let mut r = Random(u64::from(size));
            let (mut registers, mut batch, mut overlaps) =
                (Registers::default(), Batch::default(), Overlaps::default());
            let mut ran = 0;
            for _ in 0..300_000 {
                let mut words = [0; 22].map(|_| r.next());
                if r.below(2) == 0 {
                    // Mostly commands that draw or load, and some small numbers.
                    let command = [
                        0x08, 0x0F, 0x0B, 0x24, 0x25, 0x36, 0x30, 0x33, 0x34, 0x35, 0x2D, 0x3F,
                        0x2F,
                    ][r.below(13) as usize];
                    words[0] = words[0] & 0x00FF_FFFF_FFFF_FFFF | command << 56;
                }
                if r.below(3) == 0 {
                    words[0] &= 0xFFFF_0FFF_FF00_0FFF;
                }
                let words = &words[..crate::length(words[0])];
                if take(words, &mut registers, &mut batch, &mut overlaps, size) == Taken::RunFirst {
                    batch = Batch::default();
                    ran += 1;
                    let again = take(words, &mut registers, &mut batch, &mut overlaps, size);
                    assert_ne!(
                        again,
                        Taken::RunFirst,
                        "an empty batch takes every command: {words:x?}"
                    );
                }
                let n = batch.primitives();
                // TMEM after load i is instance i + 1, as the first one is TMEM before the loads.
                assert!(
                    n <= PRIMITIVES && batch.loaded() < LOADS && batch.squares <= TILE_INSTANCES
                );
                // Each primitive has the line after its last one too, for the mode that looks at it.
                for offsets in batch.span_offsets.as_chunks::<4>().0 {
                    let [first_job, first, last, _] = *offsets;
                    if last != u32::MAX {
                        let jobs = (last - first + 2).div_ceil(GROUP as u32);
                        assert!(
                            first_job + jobs * GROUP as u32
                                <= (batch.span_jobs.len() / 2 * GROUP) as u32
                        );
                        assert!(batch.span_jobs[first_job as usize / GROUP * 2 + 1] == last + 1);
                    }
                }
                assert!(
                    batch.statics().len() <= STATIC_STATES
                        && batch.blends.list.len() <= BLEND_STATES
                );
                assert!(
                    batch.tiles.list.len() <= TILE_INFOS
                        && batch.span_jobs.len() / 2 * GROUP <= SPANS
                );
                assert!(batch.height as usize <= SIZE && batch.target.width as usize <= SIZE);
                let lengths = [
                    batch.attributes.len() / 32,
                    batch.derived.len() / 14,
                    batch.scissors.len() / 4,
                ];
                assert_eq!(lengths, [n; 3]);
                assert_eq!([batch.indices.len() / 4, batch.span_offsets.len() / 4], [n; 2]);
                assert_eq!(batch.loads.len(), batch.loaded());
            }
            assert!(ran > 100, "this hardly ran any batch: {ran}");
        }
    }

    #[test]
    fn a_batch_with_reserved_states_is_full_before_it_has_them() {
        for reserved in [0, 32, 63] {
            let mut r = Registers::default();
            let mut batch = Batch { reserved_states: reserved, ..Batch::default() };
            let mut overlaps = Overlaps::default();
            let mut give = |word: u64, batch: &mut Batch| {
                take(&[word], &mut r, batch, &mut overlaps, 0x40_0000)
            };
            give(0x3F << 56 | 2 << 51 | 63 << 32 | 0x10_0000, &mut batch);
            give(0x2D << 56 | 256 << 12 | 256, &mut batch);
            // More combiners than states, as some are the same to the shader.
            for state in 0..STATIC_STATES as u64 * 8 {
                give(0x2F << 56, &mut batch);
                give(0x3C << 56 | state, &mut batch);
                if give(0x36 << 56 | 60 << 44 | 60 << 32, &mut batch) == Taken::RunFirst {
                    break;
                }
            }
            assert_eq!(batch.statics().len(), STATIC_STATES - reserved);
        }
    }

    #[test]
    fn what_a_primitive_takes_over_from_the_last_one_is_what_the_registers_say() {
        let size = 0x40_0000;
        let mut r = Random(11);
        let new = || (Registers::default(), Batch::default(), Overlaps::default());
        // The second one works everything out for each command, in a batch without the room of an earlier one.
        let (mut quick, mut slow) = (new(), new());
        let (mut taken_over, mut ran) = (0, 0);
        for _ in 0..200_000 {
            let mut words = [0; 22].map(|_| r.next());
            let draws = r.below(2) == 0;
            let command = if draws {
                [0x08, 0x0A, 0x0F, 0x24, 0x25, 0x36][r.below(6) as usize]
            } else {
                [0x30, 0x33, 0x34, 0x32, 0x35, 0x3D, 0x3E][r.below(14).min(6) as usize]
            };
            let command =
                if !draws && r.below(4) == 0 { 0x2A + r.below(22) as u64 } else { command };
            words[0] = words[0] & 0x00FF_FFFF_FFFF_FFFF | command << 56;
            if !draws && r.below(2) == 0 {
                // A game often sets what is there already.
                words[0] = match command {
                    0x32 => quick.0.sizes[r.below(8) as usize],
                    0x35 => quick.0.tiles[r.below(8) as usize],
                    0x2A..=0x3F => quick.0.last[command as usize - 0x2A],
                    _ => words[0],
                };
            }
            // Few tiles and levels, so that the next primitive often has the same.
            if matches!(command, 0x08..=0x0F) {
                words[0] &= !(0x3E << 48);
            }
            let words = &words[..crate::length(words[0])];
            (slow.1.known, slow.1.placed) = (None, Default::default());
            taken_over += u32::from(draws && quick.1.known.is_some());
            let took = take(words, &mut quick.0, &mut quick.1, &mut quick.2, size);
            assert_eq!(took, take(words, &mut slow.0, &mut slow.1, &mut slow.2, size));
            if took == Taken::RunFirst {
                quick.1 = std::mem::take(&mut quick.1).emptied();
                slow.1 = Batch::default();
                let took = take(words, &mut quick.0, &mut quick.1, &mut quick.2, size);
                assert_eq!(took, take(words, &mut slow.0, &mut slow.1, &mut slow.2, size));
                ran += 1;
            }
            let shown = |(registers, batch, overlaps): &(Registers, Batch, Overlaps)| {
                let mut batch = Batch { known: None, placed: Default::default(), ..batch.clone() };
                batch.tiles.last = 0;
                format!("{registers:?} {overlaps:?} {batch:?}")
            };
            if r.below(50) == 0 || took == Taken::RunFirst {
                assert_eq!(shown(&quick), shown(&slow), "{words:x?}");
            }
        }
        assert!(
            taken_over > 5_000 && ran > 100,
            "this hardly tested anything: {taken_over}, {ran}"
        );
    }

    /// The bytes of RDRAM that one pixel has in an image, as the shaders find them.
    fn pixel_bytes(start: u32, bytes: u32, index: u32, size: u32) -> impl Iterator<Item = u32> {
        let unit = (start / bytes + index) & (size / bytes - 1);
        (0..bytes).map(move |byte| unit * bytes + byte)
    }

    #[test]
    fn overlaps_are_never_fewer_than_what_each_byte_shows() {
        let size = 0x40_0000;
        let mut r = Random(7);
        let (mut slow, mut fast, mut wrapping) = (0, 0, 0);
        for _ in 0..4000 {
            let width = 1 + r.below(40) as u32;
            let (first, last) = (r.below(20) as u32, r.below(30) as u32);
            // Near the start, near the end (so that it goes on at the start), or past the end.
            let base = [0x1000, size - 300, 2 * size - 200, 3 * size][r.below(4) as usize];
            let color = (base + r.below(600) as u32) & 0xFF_FFFF;
            let depth = match r.below(4) {
                0 => color,
                1 => (color + size) & 0xFF_FFFF,
                _ => (color + r.below(6000) as u32).wrapping_sub(3000) & 0xFF_FFFF,
            };
            let (format, bits) = [(0, 1), (0, 2), (3, 2), (0, 3), (0, 0)][r.below(5) as usize];
            let mut list = vec![
                0x3F << 56
                    | format << 53
                    | bits << 51
                    | u64::from(width - 1) << 32
                    | u64::from(color),
                0x3E << 56 | u64::from(depth),
                0x2D << 56 | u64::from(width * 4) << 12 | u64::from(last * 4),
                0x2F << 56 | (r.below(4) as u64) << 52,
            ];
            list.push(0x36 << 56 | u64::from(width * 4) << 44 | 120 << 32 | u64::from(first * 4));
            let (mut registers, mut batch, mut overlaps) =
                (Registers::default(), Batch::default(), Overlaps::default());
            for word in &list {
                assert_eq!(
                    take(&[*word], &mut registers, &mut batch, &mut overlaps, size),
                    Taken::Yes
                );
            }

            let target = registers.target();
            let bytes = match target.format {
                Format::I4 | Format::I8 => 1,
                Format::Rgba5551 | Format::Ia88 => 2,
                Format::Rgba8888 => 4,
            };
            let pixels = || (first..last).flat_map(move |y| (0..width).map(move |x| y * width + x));
            let colors: std::collections::HashSet<u32> =
                pixels().flat_map(|i| pixel_bytes(color, bytes, i, size)).collect();
            let meet = pixels()
                .flat_map(|i| pixel_bytes(depth, 2, i, size))
                .any(|byte| colors.contains(&byte));
            if color == depth {
                assert!(!meet || overlaps == Overlaps { same_address: 1, different_address: 0 });
            } else {
                assert!(
                    !meet || overlaps == Overlaps { same_address: 0, different_address: 1 },
                    "{target:x?}, lines {first} to {last}"
                );
                slow += u32::from(meet);
                fast += u32::from(overlaps.different_address != 0);
                wrapping += u32::from(meet && color & !(size - 1) != depth & !(size - 1));
            }
        }
        assert!(
            slow > 300 && wrapping > 50 && fast < 2900,
            "this hardly tested anything: {slow}, {fast}, {wrapping}"
        );
    }
}
