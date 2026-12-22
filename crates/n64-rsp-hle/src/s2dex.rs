//! S2DEX, the microcode for backgrounds and sprites, in its versions for GBI 1 (1.0x) and
//! GBI 2 (2.0x).
//!
//! The command numbers and the layouts of the structures were guesses from general knowledge.
//! Each one used here was then confirmed by giving the microcode of a game our own display lists
//! (`n64emu-dev --gfx-probe`) and reading what the exact RSP sent to the RDP. The arithmetic was
//! fitted to such recordings with random values. No code of a microcode was read.
//!
//! Known differences from the exact RSP. From scales that are not a power of two, an edge can
//! be a quarter of a pixel off, some corners of a turned sprite in 1.03 more, and a strip of a
//! scaled background can load a row more or less.
//! 2.05 and 2.08 also send their scissor again before a texture rectangle, the whole screen of
//! 320 by 240 when the list set none.

use crate::HleBus;
use crate::gfx_setup::{SpriteCorner, sprite_triangle};

/// How a command was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The command was executed.
    Done,
    /// The command means the same as in F3DEX.
    Shared,
    /// The exact RSP has to run the task.
    Unsupported,
}

/// What a command may read and write outside the state of [`S2dex`].
pub(crate) struct Env<'a, B: HleBus> {
    pub segments: &'a [u32; 16],
    pub bus: &'a mut B,
    pub words: &'a mut Vec<u64>,
    pub lens: &'a mut Vec<u8>,
    /// The RDP copies or fills: its cycle type is 2 or 3.
    pub copies: bool,
}

impl<B: HleBus> Env<'_, B> {
    pub fn addr(&self, a: u32) -> u32 {
        self.segments[(a >> 24 & 0xF) as usize].wrapping_add(a & 0xFF_FFFF) & 0xFF_FFFF
    }

    pub fn read<const N: usize>(&mut self, a: u32) -> Raw<N> {
        let mut raw = [0; N];
        let at = self.addr(a);
        self.bus.rdram_read(at, &mut raw);
        Raw(raw)
    }

    pub fn push(&mut self, words: &[u64]) {
        self.words.extend_from_slice(words);
        self.lens.push(words.len() as u8);
    }
}

/// A structure as it is in RDRAM, big-endian.
#[derive(Clone, Debug)]
pub(crate) struct Raw<const N: usize>([u8; N]);

impl<const N: usize> Raw<N> {
    pub fn u8(&self, at: usize) -> i32 {
        i32::from(self.0[at])
    }
    pub fn u16(&self, at: usize) -> i32 {
        i32::from(u16::from_be_bytes([self.0[at], self.0[at + 1]]))
    }
    pub fn s16(&self, at: usize) -> i32 {
        self.u16(at) as i16 as i32
    }
    pub fn u32(&self, at: usize) -> u32 {
        (self.u16(at) as u32) << 16 | self.u16(at + 2) as u32
    }
}

/// Bits of the command that sets how sprites are drawn. The names say what each was seen to do.
mod mode {
    /// 1.03: the texture repeats.
    pub const REPEAT: u8 = 0x01;
    /// 1.03: moves the edges of a turned sprite, in a way that is not known.
    pub const MOVE_EDGES: u8 = 0x02;
    /// 1.03: sizes go up to whole pixels, not down.
    pub const ROUND_UP: u8 = 0x04;
    /// The texture is meant to be filtered.
    pub const FILTER: u8 = 0x08;
    /// Half a pixel is not taken off the position.
    pub const NO_HALF_PIXEL: u8 = 0x10;
    /// The sprite is drawn 12/32 of a texel larger.
    pub const LARGER: u8 = 0x40;
}

pub(crate) const LOAD_SYNC: u64 = 0xE6 << 56;
pub(crate) const PIPE_SYNC: u64 = 0xE7 << 56;
pub(crate) const TILE_SYNC: u64 = 0xE8 << 56;
/// Mirrors in both directions with the widest mask, as the backgrounds set tile 0.
const BG_WRAP: u64 = 0x0007_C1F0;

/// Versions of S2DEX that do different things.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rev {
    /// Before 1.06. Seen: 1.03.
    V1_03,
    /// 1.06.
    V1_06,
    /// 1.07. Copies backgrounds as 2.0x does.
    V1_07,
    /// 2.04 to 2.08.
    #[default]
    V2,
}

impl Rev {
    /// The version in a microcode's banner.
    pub(crate) fn of(banner: &str) -> Self {
        if banner.contains(" 2.") {
            Self::V2
        } else if (b'0'..=b'5').any(|n| banner.contains(&format!(" 1.0{}", char::from(n)))) {
            Self::V1_03
        } else if banner.contains(" 1.06") {
            Self::V1_06
        } else {
            Self::V1_07
        }
    }
}

/// State of the microcode that lasts from command to command.
#[derive(Clone, Debug)]
pub(crate) struct S2dex {
    rev: Rev,
    mode: u8,
    /// Upper left and lower right corner, in quarter pixels.
    scissor: [i32; 4],
    /// A, B, C and D, 16.16.
    matrix: [i32; 4],
    /// X and Y, in quarter pixels.
    offset: [i32; 2],
    base_scale: [i32; 2],
    /// What was loaded last in each of its four slots.
    status: [u32; 4],
    /// Objects draw with tiles 0 and 2 in turn.
    second_tile: bool,
}

impl Default for S2dex {
    fn default() -> Self {
        Self {
            mode: 0,
            scissor: [0, 0, 320 * 4, 240 * 4],
            matrix: [0x1_0000, 0, 0, 0x1_0000],
            offset: [0; 2],
            base_scale: [1024; 2],
            status: [0; 4],
            second_tile: false,
            rev: Rev::V2,
        }
    }
}

/// The commands of S2DEX, whose numbers differ between GBI 1 and GBI 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    ScaledBackground,
    CopiedBackground,
    MoveMem,
    RenderMode,
    MoveWord,
    Scissor,
    /// A texture load, an object, or the one and then the other.
    Object {
        load: bool,
        draw: Option<Draw>,
    },
    SelectDl,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Draw {
    /// A rectangle at its own position.
    Rect,
    /// A rectangle that the matrix moves and scales.
    RectMatrix,
    /// Two triangles that the matrix can turn.
    Sprite,
}

fn decode(rev: Rev, op: u8) -> Op {
    let object = |load, draw| Op::Object { load, draw };
    match (rev == Rev::V2, op) {
        (_, 0xED) => Op::Scissor,
        (false, 0x01) | (true, 0x09) => Op::ScaledBackground,
        (false, 0x02) | (true, 0x0A) => Op::CopiedBackground,
        (false, 0x03) | (true, 0x01) => object(false, Some(Draw::Rect)),
        (false, 0x04) | (true, 0x02) => object(false, Some(Draw::Sprite)),
        (false, 0xB2) | (true, 0xDA) => object(false, Some(Draw::RectMatrix)),
        (false, 0xC1) | (true, 0x05) => object(true, None),
        (false, 0xC2) | (true, 0x06) => object(true, Some(Draw::Sprite)),
        // 1.03 moves the rectangle by the matrix when a load comes with it.
        (false, 0xC3) if rev == Rev::V1_03 => object(true, Some(Draw::RectMatrix)),
        (false, 0xC3) | (true, 0x07) => object(true, Some(Draw::Rect)),
        (false, 0xC4) | (true, 0x08) => object(true, Some(Draw::RectMatrix)),
        (false, 0x05) | (true, 0xDC) => Op::MoveMem,
        (false, 0xB1) | (true, 0x0B) => Op::RenderMode,
        (false, 0xBC) | (true, 0xDB) => Op::MoveWord,
        (false, 0xB0) | (true, 0x04) => Op::SelectDl,
        _ => Op::Other,
    }
}

impl S2dex {
    pub fn new(rev: Rev) -> Self {
        Self { rev, ..Self::default() }
    }

    /// Executes one command. RDP commands and what F3DEX has too are left to the caller.
    pub fn exec<B: HleBus>(&mut self, w0: u32, w1: u32, env: &mut Env<B>) -> Step {
        match decode(self.rev, (w0 >> 24) as u8) {
            Op::Scissor => {
                self.set_scissor(w0, w1);
                return Step::Shared;
            }
            Op::RenderMode => self.mode = w1 as u8,
            Op::MoveWord => {
                let (index, offset) =
                    if self.rev == Rev::V2 { (w0 >> 16 & 0xFF, w0) } else { (w0 & 0xFF, w0 >> 8) };
                if index != 8 {
                    return Step::Shared;
                }
                self.status[(offset >> 2 & 3) as usize] = w1;
            }
            Op::MoveMem => match w0 & 0xFF {
                0 => {
                    let m: Raw<24> = env.read(w1);
                    self.matrix = std::array::from_fn(|i| m.u32(i * 4) as i32);
                    self.offset = [m.s16(16), m.s16(18)];
                    self.base_scale = [m.u16(20), m.u16(22)];
                }
                2 => {
                    let m: Raw<8> = env.read(w1);
                    self.offset = [m.s16(0), m.s16(2)];
                    self.base_scale = [m.u16(4), m.u16(6)];
                }
                _ => return Step::Shared,
            },
            Op::ScaledBackground => return self.background_scaled(w1, env),
            Op::CopiedBackground => return self.background_copy(w1, env),
            Op::Object { load, draw } => {
                let mut sprite = w1;
                if load {
                    if !self.load_texture(w1, env) {
                        return Step::Unsupported;
                    }
                    sprite = w1.wrapping_add(24);
                }
                if let Some(draw) = draw {
                    return self.object(sprite, draw, env);
                }
            }
            Op::SelectDl => return Step::Unsupported,
            Op::Other => return Step::Shared,
        }
        Step::Done
    }

    /// Takes the scissor from the RDP command that sets it.
    pub fn set_scissor(&mut self, w0: u32, w1: u32) {
        let at = |w: u32, shift: u32| (w >> shift & 0xFFF) as i32;
        self.scissor = [at(w0, 12), at(w0, 0), at(w1, 12), at(w1, 0)];
    }

    /// Loads a block, a tile or a palette, unless its flag says that it is there already.
    fn load_texture<B: HleBus>(&mut self, a: u32, env: &mut Env<B>) -> bool {
        let t: Raw<24> = env.read(a);
        let (kind, image) = (t.u32(0), env.addr(t.u32(4)));
        let (tmem, size, line) = (t.u16(8) as u64, t.u16(10) as u64, t.u16(12) as u64);
        let (flag, mask) = (t.u32(16), t.u32(20));
        let status = &mut self.status[(t.u16(14) >> 2 & 3) as usize];
        if *status & mask == flag {
            return true;
        }
        *status = *status & !mask | flag & mask;
        let tile = |siz, line| set_tile(7, 0, siz, line, tmem & 0x1FF, 0, 0);
        let (tile, load) = match kind {
            0x1033 => (tile(2, 0), 0x33 << 56 | 7 << 24 | (size << 2 & 0xFFF) << 12 | line & 0xFFF),
            0xFC_1034 => (
                tile(2, (size + 1) >> 2),
                0x34 << 56 | 7 << 24 | (size << 2 & 0xFFF) << 12 | line & 0xFFF,
            ),
            0x30 => (tile(0, 0), 0x30 << 56 | 7 << 24 | (size << 2 & 0xFFF) << 12),
            _ => return false,
        };
        env.push(&[TILE_SYNC]);
        env.push(&[set_image(size as i32 + 1, image as i32)]);
        env.push(&[tile]);
        env.push(&[LOAD_SYNC]);
        env.push(&[load]);
        true
    }

    /// Draws a sprite as a rectangle or as two triangles.
    fn object<B: HleBus>(&mut self, a: u32, draw: Draw, env: &mut Env<B>) -> Step {
        let o: Raw<24> = env.read(a);
        let size = [o.u16(4), o.u16(12)];
        let mut scale = [o.u16(2), o.u16(10)];
        let flags = o.u8(23);
        let flip = [flags & 1 != 0, flags & 0x10 != 0];
        if scale.contains(&0) || (draw == Draw::RectMatrix && self.base_scale.contains(&0)) {
            return Step::Unsupported;
        }
        let old = self.rev == Rev::V1_03;
        if old && draw == Draw::Sprite && self.mode & mode::MOVE_EDGES != 0 {
            return Step::Unsupported;
        }
        let filter = self.mode & mode::FILTER != 0;
        // The first bit of the shrink also takes the half pixel away.
        let half_pixel = if self.mode & mode::NO_HALF_PIXEL != 0 { 0 } else { 2 };
        let shrink = i32::from(self.mode >> 4 & 3) * 16;
        let larger = if self.mode & mode::LARGER != 0 { 12 } else { 0 };
        let shown = size.map(|s| (s - 2 * shrink + larger) & 0xFFFF);
        // What the microcode makes of a turned sprite with nothing left of it is not known.
        if draw == Draw::Sprite && size.iter().any(|&s| s + larger < 2 * shrink) {
            return Step::Unsupported;
        }
        // Texture coordinates where the object starts, in 1/32 texels.
        let last = if draw == Draw::Sprite { 0 } else { 1 };
        let start: [i32; 2] = std::array::from_fn(|i| {
            shrink + if flip[i] { shown[i] - last } else { 0 } - if filter { 16 } else { 0 }
        });
        // Without the filter, objects are put on whole pixels.
        let round = |v: i32| if filter { v } else { (v + 1) & !3 };
        let tile = if self.second_tile { 2 } else { 0 };
        let repeats = old && self.mode & mode::REPEAT != 0;
        let setup = [
            TILE_SYNC,
            set_tile(
                tile,
                o.u8(20) as u64 & 7,
                o.u8(21) as u64 & 3,
                o.u16(16) as u64,
                o.u16(18) as u64 & 0x1FF,
                o.u8(22) as u64 & 0xF,
                if repeats { BG_WRAP } else { 0x8_0200 },
            ),
            0x32 << 56
                | tile << 24
                | (((size[0] - 32) >> 3 & 0xFFF) as u64) << 12
                | (((size[1] - 32) >> 3 & 0xFFF) as u64),
        ];

        if draw == Draw::Sprite {
            let near = [o.s16(0) - half_pixel, o.s16(8) - half_pixel];
            let far: [i32; 2] =
                std::array::from_fn(|i| near[i] + (extent(shown[i], scale[i]) >> 16) as i32);
            let offset = self.offset.map(round);
            let m = self.matrix;
            let corner = |right: bool, bottom: bool| {
                let x = i64::from(if right { far[0] } else { near[0] });
                let y = i64::from(if bottom { far[1] } else { near[1] });
                let turned = |a: i32, b: i32| ((i64::from(a) * x + i64::from(b) * y) >> 16) as i32;
                let st = |i: usize, end: bool| {
                    let way = if flip[i] { -1 } else { 1 };
                    start[i] + if end { way * shown[i] } else { 0 }
                };
                SpriteCorner {
                    x: turned(m[0], m[1]).saturating_add(offset[0]),
                    y: turned(m[2], m[3]).saturating_add(offset[1]),
                    st: [st(0, right), st(1, bottom)],
                }
            };
            let c = [
                corner(false, false),
                corner(true, false),
                corner(false, true),
                corner(true, true),
            ];
            let outside = |f: fn(&SpriteCorner) -> i32, low: i32, high: i32| {
                c.iter().all(|c| f(c) < low) || c.iter().all(|c| f(c) >= high)
            };
            if outside(|c| c.x, self.scissor[0], self.scissor[2])
                || outside(|c| c.y, self.scissor[1], self.scissor[3])
            {
                return Step::Done;
            }
            // The exact RSP clips what does not fit the RDP's coordinates.
            if c.iter().any(|c| c.x.abs() >= 8192 || c.y.abs() >= 8192) {
                return Step::Unsupported;
            }
            setup.iter().for_each(|&w| env.push(&[w]));
            env.push(&[PIPE_SYNC]);
            // The first triangle has the highest corner and its neighbours. Of two that are level
            // it is the one that comes first in the texture.
            let top = usize::from(m[2] < 0) | (usize::from(m[3] < 0) << 1);
            let c = |i: usize| c[top ^ i];
            for (t, first) in [([c(0), c(1), c(2)], true), ([c(1), c(2), c(3)], false)] {
                if let Some(words) = sprite_triangle(tile as u8, t, old, first) {
                    env.push(&words);
                }
            }
            self.second_tile = !self.second_tile;
            return Step::Done;
        }

        // Positions are kept in 16.16 quarter pixels, so that both edges round the same way.
        let place = |v: i32| if filter { v - half_pixel } else { round(v) };
        let mut near = [0i32; 2];
        let mut far = [0i32; 2];
        let mut st = start;
        for i in 0..2 {
            let at = o.s16(i * 8);
            let (origin, moved) = if draw == Draw::RectMatrix {
                scale[i] = (scale[i] * self.base_scale[i]) >> 10;
                (place(self.offset[i]), (i64::from(at) * reciprocal(self.base_scale[i])) >> 6)
            } else {
                (place(at), 0)
            };
            if scale[i] == 0 {
                return Step::Unsupported;
            }
            let mut moved = moved;
            let mut extent = extent(shown[i], scale[i]);
            if self.rev == Rev::V1_03 {
                // The place and the size are cut on their own.
                let (cut, up) = match (filter, self.mode & mode::ROUND_UP != 0) {
                    (true, _) => (0xFFFF, 0),
                    (false, up) => (0x3_FFFF, if up { 3 << 16 } else { 0 }),
                };
                (moved, extent) = (moved & !cut, (extent + up) & !cut);
            }
            near[i] = origin + (moved >> 16) as i32;
            far[i] = (origin + ((moved + extent) >> 16) as i32).min(self.scissor[2 + i]);
            let cut = self.scissor[i] - near[i];
            if cut > 0 {
                st[i] += if flip[i] { (-cut * scale[i]) >> 7 } else { (cut * scale[i]) >> 7 };
                near[i] = self.scissor[i];
            }
            if near[i] >= far[i] {
                return Step::Done;
            }
        }
        // The RDP starts a rectangle at whole lines, and the filter shows it.
        if filter {
            let part = (near[1] & 3) * scale[1];
            st[1] -= if flip[1] { -part >> 7 } else { part >> 7 };
        }
        if repeats {
            // Mirrored tiles are read backwards from the other side of 0.
            for i in 0..2 {
                if flip[i] {
                    st[i] = -st[i] - if filter { 32 } else { 0 };
                }
            }
        }
        // Copying takes four texels at a time, and draws the last pixel and line too.
        let (last, texels) = if env.copies { (4, [4, 1]) } else { (0, [1, 1]) };
        let slope = |i: usize| {
            let way = if flip[i] && !repeats { -1 } else { 1 };
            (way * scale[i] * texels[i]) as u16
        };
        setup.iter().for_each(|&w| env.push(&[w]));
        env.push(&rectangle(
            tile,
            [near[0], near[1], far[0] - last, far[1] - last],
            [st[0], st[1]],
            [slope(0), slope(1)],
        ));
        self.second_tile = !self.second_tile;
        Step::Done
    }

    /// A background as it is: the image in the RDP's copy mode, as many rows at a time as fit into TMEM.
    fn background_copy<B: HleBus>(&mut self, a: u32, env: &mut Env<B>) -> Step {
        let later = matches!(self.rev, Rev::V1_07 | Rev::V2);
        let bg: Background = Background::read(a, env);
        let raw = &bg.raw;
        let (line, full_rows) = (raw.u16(0x1C), raw.u16(0x1E) >> 2);
        let (full_lrs, full_lrt) = (raw.u16(0x20) as u64, raw.u16(0x22) as u64);
        let width = raw.u16(0x24);
        let block = bg.load == 0x33;
        // The bytes of a full load, and the step to the next one. They need not fit the rows'
        // length. 1.07 and 2.0x take the step from another place when they load tiles.
        let full_bytes =
            if later && !block { raw.u16(0x26) << 16 | raw.u16(0x20) } else { raw.u16(0x26) };
        let (scissor, frame) = (self.scissor, bg.frame);
        let x0 = frame[0].max(scissor[0]);
        let x1 = (frame[0] + frame[2]).min(scissor[2]);
        let y0 = frame[1].max(scissor[1]);
        let y1 = (frame[1] + frame[3]).min(scissor[3]);
        if x1 <= x0 || y1 <= y0 {
            return Step::Done;
        }
        if full_rows == 0 || bg.size[1] < 4 {
            return Step::Unsupported;
        }
        // A mirrored image also skips what the scissor cuts off at its other side.
        let skipped = x0 - frame[0] + if bg.flip { frame[0] + frame[2] - x1 } else { 0 };
        let u = (bg.at[0] & !31) + skipped * 8;
        let height = bg.size[1] >> 2;
        let mut row = ((bg.at[1] >> 5) + ((y0 - frame[1]) >> 2)) % height;
        let bytes = (u >> 5 << bg.siz) >> 1;
        let word = bytes >> 3;
        // Where the first word starts, in quarter texels.
        let inside = (u >> 3) - ((word * 64) >> bg.siz);
        let stride = width * 4;
        // Where such a row starts is not known: the microcode rounds it.
        if stride & 7 != 0 && row & 1 != 0 {
            return Step::Unsupported;
        }
        let s = if bg.flip { -((x1 - x0) * 8 - 8 + inside * 8) } else { inside * 8 };

        env.push(&[TILE_SYNC]);
        env.push(&[set_tile(7, 0, 2, if block { 0 } else { line as u64 }, 0, 0, 0)]);
        env.push(&[0x32 << 56]);
        env.push(&[set_tile(0, bg.fmt, bg.siz as u64, line as u64, 0, bg.pal, BG_WRAP)]);
        let rect = |env: &mut Env<B>, y: i32, end: i32| {
            env.push(&[PIPE_SYNC]);
            env.push(&rectangle(0, [x0, y, x1 - 1, end - 1], [s, 0], [0x1000, 0x400]));
        };
        let bytes_of = |rows: i32| full_bytes.wrapping_sub((full_rows - rows) * stride);
        let load = |env: &mut Env<B>, address: i32, lines: i32| {
            let full = lines >= full_rows * 4;
            env.push(&[LOAD_SYNC]);
            env.push(&[set_image(width * 2, address)]);
            env.push(&[if block {
                // An odd number of bytes runs over into the field below.
                let size = if full {
                    full_lrs << 12
                } else {
                    ((bytes_of(lines >> 2) << 11) - 0x1000) as u64
                };
                0x33 << 56 | 7 << 24 | ((size & 0xFF_FFFF) + (full_lrt & 0xFFF))
            } else {
                let lrs = ((((inside + x1 - x0) << bg.siz) >> 2 & !3) - i32::from(later)) as u64;
                let lrt = if full { full_lrt } else { (lines - 1) as u64 };
                0x34 << 56 | 7 << 24 | (lrs & 0xFFF) << 12 | lrt & 0xFFF
            }]);
        };
        // A row that starts inside the image goes on in the next one, so that the image's last
        // row and its first have to be put together.
        let split = bytes >= 4;
        let mut wrapped = false;
        let mut y = y0;
        let mut address = bg.image + row * stride + word * 8;
        while y < y1 {
            let lines = (full_rows * 4).min(y1 - y);
            let left = match (wrapped, split) {
                (true, _) => i32::MAX,
                (false, true) => (height - row) * 4 - 4,
                (false, false) => (height - row) * 4,
            };
            if lines <= left {
                load(env, address, lines);
                rect(env, y, y + lines);
                y += lines;
                row += full_rows;
                address = address.wrapping_add(full_bytes);
                continue;
            }
            if left > 0 {
                load(env, address, left);
                rect(env, y, y + left);
                y += left;
                address = address.wrapping_add(bytes_of(left >> 2));
            }
            if split && y < y1 {
                let first = (stride >> 3) - word;
                // One word less than none runs over into the tile, as it does in the microcode.
                let part = |tile: i32, words: i32, fits: i32| {
                    0x33 << 56 | u64::from((((words * 4 - 1) << 12) & fits | tile << 24) as u32)
                };
                env.push(&[LOAD_SYNC]);
                env.push(&[set_image(width * 2, address)]);
                // 1.03 and 1.06 take tile 7 as it is.
                if later {
                    env.push(&[set_tile(6, 0, 2, 0, 0, 0, 0)]);
                }
                env.push(&[if later { part(6, first, -1) } else { part(7, first, 0xFF_FFFF) }]);
                env.push(&[LOAD_SYNC]);
                env.push(&[set_image(width * 2, bg.image)]);
                // The microcode adds the address to the word, even one that is too large for it.
                env.push(&[0x3510_0000 << 32 | (first as u64 & 0xFFFF) << 32 | 6 << 24]);
                env.push(&[part(6, word, -1)]);
                rect(env, y, y + 1);
                y += 4;
            }
            address = bg.image + word * 8;
            wrapped = true;
        }
        Step::Done
    }

    /// A scaled background: the image, in strips of as many rows as fit into TMEM.
    fn background_scaled<B: HleBus>(&mut self, a: u32, env: &mut Env<B>) -> Step {
        let bg = Background::read(a, env);
        let scale = [bg.raw.u16(0x1C), bg.raw.u16(0x1E)];
        let origin = bg.raw.u32(0x20) as i32;
        let filter = i32::from(self.mode & mode::FILTER != 0);
        let size = bg.size.map(|s| s >> 2);
        // Rows are whole words. With less than one the microcode loads something else or stops.
        let stride = (size[0] << bg.siz) >> 1 & !7;
        if scale.contains(&0) || size.contains(&0) || stride == 0 {
            return Step::Unsupported;
        }
        // The frame is cut to what the image covers.
        let cover = |i: usize| ((bg.size[i] << 10) / scale[i] - 1) & !3;
        let frame = [bg.frame[2].min(cover(0)), bg.frame[3].min(cover(1))];
        let left = bg.frame[0] + if bg.flip { bg.frame[2] - frame[0] } else { 0 };
        let x0 = left.max(self.scissor[0]);
        let x1 = (left + frame[0]).min(self.scissor[2]);
        let top = bg.frame[1].max(self.scissor[1]);
        let bottom = (bg.frame[1] + frame[1]).min(self.scissor[3]);
        let mut y = top & !3;
        let end = y + ((bottom - top) & !3);
        // The microcode never ends with a frame that is not in the scissor.
        if x1 <= x0 || end <= y {
            return Step::Unsupported;
        }

        let texels = |quarters: i32, i: usize| (quarters * scale[i]) >> 7;
        let skipped = if bg.flip { left + frame[0] - x1 } else { x0 - left };
        let mut u = bg.at[0] + texels(skipped, 0);
        let mut row_below = 0;
        if u >= size[0] * 32 {
            u -= size[0] * 32;
            row_below = 1;
        }
        let word = (u >> 5 << bg.siz) >> 4;
        let inside = u - (((word * 16) >> bg.siz) << 5);
        let shown = texels(x1 - x0, 0);
        let per_word = 16 >> bg.siz;
        let needed = (texels(bg.frame[2], 0) + 31) >> 5;
        let whole = div_up(bg.size[0], per_word * 4);
        let line = div_up(needed + filter, per_word).min(whole) + 1;
        let tmem_rows = if bg.fmt == 2 { 255 } else { 511 } / line;
        let advance = tmem_rows - filter;
        if advance <= 0 {
            return Step::Unsupported;
        }

        // Strips start at the image's original first row, so that they stay where they are when
        // the image scrolls.
        let start = |strip: i32| ((strip * advance) << 10) / scale[1];
        let v = bg.at[1] + texels(top - bg.frame[1], 1);
        let first = ((i64::from(v - origin) * i64::from(div_up(1 << 20, scale[1]))) >> 15) as i32;
        if v < origin {
            return Step::Unsupported;
        }
        let mut strip = 0.max(((first * scale[1]) >> 10) / advance - 1);
        while start(strip + 1) <= first {
            strip += 1;
        }
        let mut in_strip = first - start(strip);

        env.push(&[TILE_SYNC]);
        env.push(&[set_tile(7, 0, 2, line as u64, 0, 0, 0)]);
        env.push(&[set_tile(0, bg.fmt, bg.siz as u64, line as u64, 0, bg.pal, BG_WRAP)]);
        env.push(&[0x32 << 56]);

        let s = if bg.flip { -(shown + inside) } else { inside };
        let words = stride >> 3;
        // The limit is measured: 12/32 of a texel before the image's edge, at every size.
        let split = u + shown + 12 > bg.size[0] * 8;
        let load = |env: &mut Env<B>, row: i32, rows: i32, tmem: Option<i32>, word: i32, n: i32| {
            if let Some(tmem) = tmem {
                env.push(&[set_tile(7, 0, 2, line as u64, tmem as u64 & 0x1FF, 0, 0)]);
            }
            env.push(&[set_image(stride >> 1, bg.image + row * stride + word * 8)]);
            env.push(&[LOAD_SYNC]);
            env.push(&[0x34 << 56
                | 7 << 24
                | (((n - 1) * 16) as u64 & 0xFFF) << 12
                | (rows * 4 - 1) as u64 & 0xFFF]);
        };
        while y < end {
            let skipped = in_strip * scale[1];
            let all = start(strip + 1) - start(strip);
            let lines = (all - in_strip).min((end - y + 3) >> 2);
            // The rows for the lines that are not drawn are left out.
            let unused = 0.max((all - in_strip - lines) * scale[1] - 1) >> 10;
            let mut rows = tmem_rows - (skipped >> 10) - unused;
            let mut row = (origin >> 5) + strip * advance + (skipped >> 10) + row_below;
            while row > size[1] - filter {
                row -= size[1];
            }
            let left = size[1] - row;
            // Rows after the image's last one come first, from the row before its first one when
            // the count is odd, as a tile's odd rows are stored swapped.
            let mut moved = false;
            if rows > left {
                let odd = left & 1;
                load(env, -odd, rows - left + odd, Some((left - odd) * line), word, line);
                moved = true;
            }
            if split && rows >= left {
                let last = left - 1;
                let odd = last & 1;
                let tmem = (last - odd) * line;
                let right = words - word;
                load(env, -odd, 1 + odd, Some(tmem + right), 0, line - right);
                load(env, size[1] - 1 - odd, 1 + odd, Some(tmem), word, right);
                rows = last;
                moved = true;
            }
            let rows = rows.min(left);
            if rows > 0 {
                load(env, row, rows, moved.then_some(0), word, line);
            } else {
                env.push(&[set_tile(7, 0, 2, line as u64, 0, 0, 0)]);
            }
            env.push(&[PIPE_SYNC]);
            env.push(&rectangle(
                0,
                [x0, y, x1, y + lines * 4],
                [s, (skipped & 1023) >> 5],
                [scale[0] as u16, scale[1] as u16],
            ));
            y += lines * 4;
            strip += 1;
            in_strip = 0;
        }
        Step::Done
    }
}

/// What both kinds of background have in common.
struct Background {
    raw: Raw<40>,
    /// First texel shown, 10.5.
    at: [i32; 2],
    /// Size of the image, 10.2.
    size: [i32; 2],
    /// Position and size on the screen, 10.2.
    frame: [i32; 4],
    image: i32,
    load: i32,
    fmt: u64,
    siz: i32,
    pal: u64,
    flip: bool,
}

impl Background {
    fn read<B: HleBus>(a: u32, env: &mut Env<B>) -> Self {
        let raw: Raw<40> = env.read(a);
        Self {
            at: [raw.u16(0), raw.u16(8)],
            size: [raw.u16(2), raw.u16(10)],
            frame: [raw.s16(4), raw.s16(12), raw.u16(6), raw.u16(14)],
            image: env.addr(raw.u32(0x10)) as i32,
            load: raw.u16(0x14),
            fmt: raw.u8(0x16) as u64 & 7,
            siz: raw.u8(0x17) & 3,
            pal: raw.u16(0x18) as u64 & 0xF,
            flip: raw.u16(0x1A) & 1 != 0,
            raw,
        }
    }
}

/// How far so many 1/32 texels reach, in 16.16 quarter pixels.
fn extent(texels: i32, scale: i32) -> i64 {
    (i64::from(texels) * reciprocal(scale)) >> 9
}

fn div_up(a: i32, b: i32) -> i32 {
    (a + b - 1) / b
}

/// `2^32 / v`, too large by about one part in 2^14, as the microcode's own reciprocal is.
fn reciprocal(v: i32) -> i64 {
    ((1i64 << 32) + (1 << 18)) / i64::from(v)
}

pub(crate) fn set_tile(
    tile: u64,
    fmt: u64,
    siz: u64,
    line: u64,
    tmem: u64,
    pal: u64,
    wrap: u64,
) -> u64 {
    0x35 << 56
        | fmt << 53
        | siz << 51
        | (line & 0x1FF) << 41
        | tmem << 32
        | tile << 24
        | pal << 20
        | wrap
}

/// `SetTextureImage` for 16-bit texels.
pub(crate) fn set_image(width: i32, address: i32) -> u64 {
    0x3D << 56 | 2 << 51 | ((width - 1) as u64 & 0xFFF) << 32 | u64::from(address as u32)
}

/// A textured rectangle with its corners in quarter pixels.
pub(crate) fn rectangle(
    tile: u64,
    [x0, y0, x1, y1]: [i32; 4],
    st: [i32; 2],
    slope: [u16; 2],
) -> [u64; 2] {
    let at = |v: i32, shift: u32| (v as u64 & 0xFFF) << shift;
    [
        0x24 << 56 | at(x1, 44) | at(y1, 32) | tile << 24 | at(x0, 12) | at(y0, 0),
        (st[0] as u64 & 0xFFFF) << 48
            | (st[1] as u64 & 0xFFFF) << 32
            | u64::from(slope[0]) << 16
            | u64::from(slope[1]),
    ]
}

#[cfg(test)]
mod tests {
    //! The expected RDP commands are what the exact RSP made of the same inputs, which are our own
    //! (`n64emu-dev --gfx-probe`).

    use super::*;

    struct Ram(Vec<u8>);

    impl HleBus for Ram {
        fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
            dst.copy_from_slice(&self.0[addr as usize..addr as usize + dst.len()]);
        }
        fn rdram_write(&mut self, _: u32, _: &[u8]) {}
        fn emit_rdp(&mut self, _: &[u64]) {}
        fn rdp_full_sync(&mut self) {}
    }

    const OBJECT: usize = 0x100;
    const MATRIX: usize = 0x200;

    /// Runs commands and gives the RDP commands with these numbers.
    fn run(
        rev: Rev,
        data: &[(usize, &[u16])],
        commands: &[(u32, u32)],
        ops: &[u8],
    ) -> Vec<Vec<u64>> {
        let mut ram = Ram(vec![0; 0x1000]);
        for (at, halves) in data {
            for (i, half) in halves.iter().enumerate() {
                ram.0[at + i * 2..][..2].copy_from_slice(&half.to_be_bytes());
            }
        }
        let (mut words, mut lens) = (Vec::new(), Vec::new());
        let mut s2dex = S2dex::new(rev);
        for &(w0, w1) in commands {
            let mut env = Env {
                segments: &[0; 16],
                copies: false,
                bus: &mut ram,
                words: &mut words,
                lens: &mut lens,
            };
            assert!(!matches!(s2dex.exec(w0, w1, &mut env), Step::Unsupported));
        }
        let mut words = words.into_iter();
        let commands = lens.iter().map(|&n| words.by_ref().take(n.into()).collect::<Vec<_>>());
        commands.filter(|c| ops.contains(&((c[0] >> 56) as u8 & 63))).collect()
    }

    /// The commands of a version that set the mode and draw a rectangle.
    fn rectangle_commands(rev: Rev, mode: u32) -> [(u32, u32); 3] {
        let (set_mode, draw) = if rev == Rev::V2 { (0x0B, 1) } else { (0xB1, 3) };
        [(0xED00_0000, 0x50_03C0), (set_mode << 24, mode), (draw << 24 | 0x17, OBJECT as u32)]
    }

    #[test]
    fn a_rectangle_is_put_on_whole_pixels_unless_it_is_filtered() {
        let object = [101, 1024, 2048, 0, 50, 700, 965, 0, 4, 3, 0x0201, 0x0510];
        for rev in [Rev::V1_03, Rev::V1_06, Rev::V2] {
            for (mode, expected) in [
                (0, [0x2416_40E0_0006_4030, 0x0000_03C4_0400_FD44]),
                (8, [0x2416_30E0_0006_3030, 0xFFF0_03B4_0400_FD44]),
            ] {
                let got = run(rev, &[(OBJECT, &object)], &rectangle_commands(rev, mode), &[0x24]);
                assert_eq!(got, [expected], "{rev:?} mode {mode}");
            }
        }
    }

    #[test]
    fn version_1_03_cuts_the_size_alone_and_can_repeat_the_texture() {
        let object = [102, 1024, 1136, 0, 50, 1024, 512, 0, 4, 3, 0x0201, 0x0501];
        let later = [0x3548_0803_0058_0200, 0x240F_2070_0006_4030, 0x046F_0000_FC00_0400];
        for (rev, mode, expected) in [
            (Rev::V2, 0, later),
            (Rev::V1_06, 1, later),
            (Rev::V1_03, 0, [later[0], 0x240F_0070_0006_4030, later[2]]),
            (Rev::V1_03, 1, [0x3548_0803_0057_C1F0, 0x240F_0070_0006_4030, 0xFB91_0000_0400_0400]),
            (Rev::V1_03, 4, [later[0], 0x240F_4070_0006_4030, later[2]]),
        ] {
            let commands = rectangle_commands(rev, mode);
            let got = run(rev, &[(OBJECT, &object)], &commands, &[0x24, 0x35]);
            assert_eq!(got.concat(), expected, "{rev:?} mode {mode}");
        }
    }

    #[test]
    fn a_turned_sprite_has_the_exact_corners() {
        let object = [101, 1024, 2048, 0, 50, 700, 965, 0, 4, 3, 0x0201, 0x0510];
        let matrix = [0, 0xB505, 0xFFFF, 0x4AFB, 0, 0xB505, 0, 0xB505, 403, 200, 1024, 1024];
        let commands =
            [(0xED00_0000, 0x50_03C0), (0xDC17_0000, MATRIX as u32), (0x0200_0017, OBJECT as u32)];
        let got = run(Rev::V2, &[(OBJECT, &object), (MATRIX, &matrix)], &commands, &[0x0A]);
        // Lowest, middle and highest line, then where the three edges start, in whole pixels.
        let edges = |c: &Vec<u64>| {
            (c[0] & 0x3FFF_3FFF_3FFF, [c[1], c[2], c[3]].map(|e| ((e >> 32) + 0x8000) >> 16))
        };
        assert_eq!(
            got.iter().map(edges).collect::<Vec<_>>(),
            [(0x01E4_01AC_012F, [0x4F, 0x6D, 0x6F]), (0x0261_01E4_01AC, [0x9B, 0x4F, 0x4F])]
        );
    }

    #[test]
    fn a_copied_background_goes_on_at_the_top_of_its_image() {
        let object = [
            0, 1280, 0, 1280, 3200, 480, 40, 400, 0x10, 0, 0x33, 2, 0, 0, 80, 24, 0x77F, 26, 160,
            0xF00,
        ];
        let got = run(
            Rev::V2,
            &[(OBJECT, &object)],
            &[(0xED00_0000, 0x50_03C0), (0x0A00_0027, OBJECT as u32)],
            &[0x24, 0x3D],
        );
        let image = |a: u64| vec![0x3D10_013F_0000_0000 | a];
        let rect = |w: u64| vec![w, 0x1000_0400];
        assert_eq!(
            got[..12],
            [
                image(0x10_FA00),
                rect(0x244F_F03F_0000_0028),
                image(0x11_0900),
                rect(0x244F_F057_0000_0040),
                image(0x11_1800),
                rect(0x244F_F06F_0000_0058),
                image(0x11_2700),
                rect(0x244F_F077_0000_0070),
                image(0x10_0000),
                rect(0x244F_F08F_0000_0078),
                image(0x10_0F00),
                rect(0x244F_F0A7_0000_0090),
            ]
        );
    }

    #[test]
    fn a_copied_background_takes_the_bytes_of_a_load_from_its_structure() {
        // 16 words and 20 rows in a load, rows of 32 quarter words, but 0x500 bytes in a load.
        let object = [
            0, 400, 80, 240, 0, 800, 80, 156, 0x10, 0, 0x33, 2, 0, 0, 16, 80, 1279, 128, 32, 0x500,
        ];
        let got = run(
            Rev::V2,
            &[(OBJECT, &object)],
            &[(0xED00_0000, 0x50_03C0), (0x0A00_0027, OBJECT as u32)],
            &[0x33, 0x3D],
        );
        assert_eq!(
            got,
            [
                vec![0x3D10_003F_0010_0000],
                vec![0x3300_0000_074F_F080],
                vec![0x3D10_003F_0010_0500],
                vec![0x3300_0000_0723_F080],
            ]
        );
    }

    #[test]
    fn a_copied_background_loaded_as_tiles_steps_by_another_word_from_1_07_on() {
        let images = |rev, command| {
            let object = [
                0, 400, 80, 240, 0, 800, 80, 156, 0x10, 0, 0xFFF4, 2, 0, 0, 16, 80, 0xA00, 79, 32,
                0x500,
            ];
            run(
                rev,
                &[(OBJECT, &object)],
                &[(0xED00_0000, 0x50_03C0), (command, OBJECT as u32)],
                &[0x3D],
            )
        };
        let image = |a: u64| vec![0x3D10_003F_0000_0000 | a];
        assert_eq!(images(Rev::V2, 0x0A00_0027), [image(0x10_0000), image(0x510_0A00)]);
        assert_eq!(images(Rev::V1_07, 0x0200_0027), [image(0x10_0000), image(0x510_0A00)]);
        assert_eq!(images(Rev::V1_06, 0x0200_0027), [image(0x10_0000), image(0x10_0500)]);
    }

    #[test]
    fn a_scaled_background_with_less_than_a_word_in_a_row_is_left_to_the_exact_rsp() {
        let step = |width: u16| {
            let object = [
                0, width, 80, 300, 0, 320, 80, 240, 0x10, 0, 0x33, 2, 0, 0, 1024, 1024, 0, 0, 0, 0,
            ];
            let mut ram = Ram(vec![0; 0x1000]);
            for (i, half) in object.iter().enumerate() {
                ram.0[OBJECT + i * 2..][..2].copy_from_slice(&u16::to_be_bytes(*half));
            }
            let (words, lens) = (&mut Vec::new(), &mut Vec::new());
            let mut env = Env { segments: &[0; 16], copies: false, bus: &mut ram, words, lens };
            S2dex::new(Rev::V2).exec(0x0900_0027, OBJECT as u32, &mut env)
        };
        assert_eq!(step(12), Step::Unsupported);
        assert_eq!(step(16), Step::Done);
    }

    #[test]
    fn turned_sprites_have_the_exact_words_of_1_03_and_2_06() {
        // Both from the exact RSP. The fourth of the attributes is not used, and left out.
        let object = [
            0xFFCE, 0x0400, 0x0700, 0x0000, 0xFFB4, 0x0400, 0x0140, 0x0000, 0x0004, 0x0000, 0x0002,
            0x0000,
        ];
        let matrix = [
            0x0000, 0x7FBE, 0x0000, 0xA4BF, 0xFFFE, 0x7A9F, 0x0000, 0x360C, 0x02ED, 0x0180, 0x0400,
            0x0400,
        ];
        let words = |rev, mode, matrix_command, draw| {
            let commands = [(mode, 8), (matrix_command, MATRIX as u32), (draw, OBJECT as u32)];
            let mut got = run(rev, &[(OBJECT, &object), (MATRIX, &matrix)], &commands, &[0x0A]);
            got.iter_mut().flat_map(|c| &mut c[4..]).for_each(|w| *w &= !0xFFFF);
            got
        };
        let later = [
            [
                0x0A80_01BE_0072_0069,
                0x00CA_8000_FFFF_9596,
                0x00C4_1506_FFFF_ABEA,
                0x00C3_471C_0002_E390,
                0x06F5_FFF0_7FFF_0000,
                0x0006_002C_0000_0000,
                0x4199_000B_0000_0000,
                0x88E8_36C0_0000_0000,
                0xFFEA_FFFF_0000_0000,
                0xFFED_000E_0000_0000,
                0xF99C_FFD4_0000_0000,
                0x1F18_8598_0000_0000,
            ],
            [
                0x0A00_01C7_01BE_0072,
                0x00A8_0000_0002_E390,
                0x00CA_AA0C_FFFF_ABEA,
                0x00CA_B536_FFFF_9596,
                0x06FA_0130_7FFF_0000,
                0x0006_002C_0000_0000,
                0x832E_0019_0000_0000,
                0x88E8_36B8_0000_0000,
                0xFFEA_FFFF_0000_0000,
                0xFFED_000E_0000_0000,
                0xF9A4_FFCE_0000_0000,
                0x1F20_8590_0000_0000,
            ],
        ];
        assert_eq!(words(Rev::V2, 0x0B00_0000, 0xDC17_0000, 0x0200_0017), later);
        let old = [
            [
                0x0A80_01BE_0072_0069,
                0x00CA_8000_FFFF_9596,
                0x00C4_1505_FFFF_ABEA,
                0x00C3_471D_0002_E38C,
                0x06F5_FFF0_0001_0000,
                0x0006_002C_0000_0000,
                0x4195_000A_0000_0000,
                0x88E8_36B8_0000_0000,
                0xFFEA_FFFF_0000_0000,
                0xFFED_000E_0000_0000,
                0xF9AC_FFD6_0000_0000,
                0x1F28_8598_0000_0000,
            ],
            [
                0x0A00_01C7_01BE_0072,
                0x00A8_0000_0002_E38C,
                0x00CA_AA0B_FFFF_ABEA,
                0x00CA_B535_FFFF_9596,
                0x06FA_0130_0001_0000,
                0x0006_002C_0000_0000,
                0x832A_0015_0000_0000,
                0x88E8_36B8_0000_0000,
                0xFFEA_FFFF_0000_0000,
                0xFFED_000E_0000_0000,
                0xF9AC_FFD6_0000_0000,
                0x1F28_8598_0000_0000,
            ],
        ];
        assert_eq!(words(Rev::V1_03, 0xB100_0000, 0x0517_0000, 0x0400_0017), old);
    }

    #[test]
    fn a_turned_sprite_whose_edges_1_03_moves_is_left_to_the_exact_rsp() {
        let step = |rev, mode| {
            let mut ram = Ram(vec![0; 0x1000]);
            for (i, half) in [400u16, 1024, 512, 0, 200, 1024, 512, 0, 4].iter().enumerate() {
                ram.0[OBJECT + i * 2..][..2].copy_from_slice(&half.to_be_bytes());
            }
            let (words, lens) = (&mut Vec::new(), &mut Vec::new());
            let mut env = Env { segments: &[0; 16], copies: false, bus: &mut ram, words, lens };
            let mut s2dex = S2dex::new(rev);
            s2dex.exec(0xB100_0000, mode, &mut env);
            s2dex.exec(0x0400_0017, OBJECT as u32, &mut env)
        };
        assert_eq!(step(Rev::V1_03, 0x02), Step::Unsupported);
        assert_eq!(step(Rev::V1_03, 0x04), Step::Done);
        assert_eq!(step(Rev::V1_06, 0x02), Step::Done);
    }

    #[test]
    fn a_turned_sprite_is_cut_beside_its_highest_corner() {
        // Turned by 45 degrees to the left, so that the upper right corner is the highest.
        let object = [0, 1024, 512, 0, 0, 1024, 512, 0, 4, 0, 2, 0];
        let turn = [0, 0xB505, 0, 0xB505, 0xFFFF, 0x4AFB, 0, 0xB505, 400, 400, 1024, 1024];
        let got = run(
            Rev::V2,
            &[(OBJECT, &object), (MATRIX, &turn)],
            &[(0x0B00_0000, 8), (0xDC17_0000, MATRIX as u32), (0x0200_0017, OBJECT as u32)],
            &[0x0A],
        );
        let ends = |t: &[u64]| [t[0] >> 32 & 0x3FFF, t[0] >> 16 & 0x3FFF, t[0] & 0x3FFF];
        assert_eq!(got.len(), 2);
        // Both have the level line through the other two corners as their edge.
        assert_eq!(ends(&got[0])[0], ends(&got[0])[1]);
        assert_eq!(ends(&got[1])[1], ends(&got[1])[2]);
    }

    #[test]
    fn a_rectangle_that_comes_with_a_load_is_moved_by_the_matrix_in_1_03() {
        let load = [0, 0x1033, 0x10, 0, 0, 127, 0x200, 0, 0, 1, 0, 1];
        let object = [300, 1024, 512, 0, 200, 1024, 512, 0, 4, 0, 2, 0];
        let matrix = [1, 0, 0, 0, 0, 0, 1, 0, 100, 60, 1024, 1024];
        let rect = |rev| {
            let data = [(OBJECT, &load[..]), (OBJECT + 24, &object), (MATRIX, &matrix)];
            let commands =
                [(0xB100_0000, 8), (0x0517_0000, MATRIX as u32), (0xC300_002F, OBJECT as u32)];
            run(rev, &data, &commands, &[0x24])[0][0] & 0xFF_FFFF
        };
        assert_eq!(rect(Rev::V1_03), 398 << 12 | 258);
        assert_eq!(rect(Rev::V1_06), 298 << 12 | 198);
    }

    #[test]
    fn a_background_that_ends_near_its_images_edge_loads_the_edge_apart() {
        // 32.25 and 32.5 texels wide, 32 of them shown.
        let loads = |width: u16| {
            let object =
                [0, width, 0, 128, 0, 33, 0, 32, 0x10, 0, 0x33, 2, 0, 0, 1024, 1024, 0, 0, 0, 0];
            run(
                Rev::V2,
                &[(OBJECT, &object)],
                &[(0xED00_0000, 0x50_03C0), (0x0B00_0000, 8), (0x0900_0000, OBJECT as u32)],
                &[0x34],
            )
            .concat()
        };
        assert_eq!(
            loads(129),
            [
                0x3400_0000_0709_0007,
                0x3400_0000_0701_0007,
                0x3400_0000_0707_0007,
                0x3400_0000_0709_001B,
            ]
        );
        assert_eq!(loads(130), [0x3400_0000_0709_0007, 0x3400_0000_0709_001F]);
    }

    #[test]
    fn a_texture_is_loaded_only_when_its_status_differs() {
        let texture = [0, 0x1033, 0, 0x0400, 0, 7, 0x800, 0, 0, 1, 0xFFFF, 0xFFFF];
        let load = (0x0500_0017, OBJECT as u32);
        let got = run(Rev::V2, &[(OBJECT, &texture)], &[load, load], &[0x33]);
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn what_is_outside_the_scissor_draws_nothing_and_keeps_the_tile() {
        let outside = [(-400i16) as u16, 1024, 512, 0, 50, 1024, 512, 0, 4, 0, 2, 0];
        let inside = [400, 1024, 512, 0, 50, 1024, 512, 0, 4, 0, 2, 0];
        let got = run(
            Rev::V2,
            &[(OBJECT, &outside), (MATRIX, &inside)],
            &[(0x0100_0017, OBJECT as u32), (0x0100_0017, MATRIX as u32)],
            &[0x24],
        );
        assert_eq!(got.iter().map(|c| c[0] >> 24 & 7).collect::<Vec<_>>(), [0]);
    }
}
