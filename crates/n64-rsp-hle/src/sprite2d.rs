//! The sprites of Fast3D 2.0H (commands `0x09`, `0xBE` and `0xBD`).
//!
//! The command numbers and the structure were a guess from general knowledge, and were confirmed by
//! giving the microcode of a game our own display lists (`n64emu-dev --gfx-probe`). No code of a
//! microcode was read. Sprites that are scaled, or that start inside a line, are left to the exact
//! RSP: it loads other rows for them, and by what rule is not known.

use crate::HleBus;
use crate::s2dex::{
    Env, LOAD_SYNC, PIPE_SYNC, Raw, Step, TILE_SYNC, rectangle, set_image, set_tile,
};

/// Coordinates stay on the image.
const CLAMP: u64 = 0x8_0200;

/// The sprite that the last commands described.
#[derive(Clone, Debug)]
pub(crate) struct Sprite2d {
    sprite: Raw<24>,
    scale: u32,
    flip: [bool; 2],
}

impl Sprite2d {
    /// `0x09`: the sprite's structure.
    pub fn new<B: HleBus>(address: u32, env: &mut Env<B>) -> Self {
        Self { sprite: env.read(address), scale: 0x0400_0400, flip: [false; 2] }
    }

    /// `0xBE`: its scale, and whether it is mirrored.
    pub fn scale_flip(&mut self, w0: u32, w1: u32) {
        self.scale = w1;
        self.flip = [w0 & 0xFF00 != 0, w0 & 0xFF != 0];
    }

    /// `0xBD` draws it: as many rows at a time as fit into TMEM. `mode` is the high word of the
    /// other modes, which gets the kind of palette.
    pub fn draw<B: HleBus>(&self, w1: u32, mode: &mut u32, low: u32, env: &mut Env<B>) -> Step {
        let s = &self.sprite;
        let at = [(w1 >> 16) as i16, w1 as i16].map(i32::from);
        let (stride, size) = (s.u16(8), [s.u16(10), s.u16(12)]);
        let (fmt, siz) = (s.u8(14) as u64 & 7, s.u8(15) as u64 & 3);
        let from = [s.u16(16), s.u16(18)];
        let indexed = fmt == 2;
        // 32-bit texels take half a word in each half of TMEM.
        let line = if siz == 3 { (size[0] + 3) >> 2 } else { ((size[0] << siz) + 15) >> 4 };
        let tmem = if indexed || siz == 3 { 256 } else { 512 };
        if self.scale != 0x0400_0400 || at[1] & 3 != 0 || line == 0 || line > tmem || size[1] == 0 {
            return Step::Unsupported;
        }
        let rows = tmem / line;

        if indexed {
            let last = if siz == 1 { 255 } else { 15 };
            env.push(&[set_image(1, s.u32(4) as i32)]);
            env.push(&[TILE_SYNC]);
            env.push(&[set_tile(7, 0, 0, 0, 256, 0, 0)]);
            env.push(&[LOAD_SYNC]);
            env.push(&[0x30 << 56 | 7 << 24 | last << 14]);
            env.push(&[PIPE_SYNC]);
        }
        *mode = *mode & !0xC000 | if indexed { 0x8000 } else { 0 };
        let mode = 0xEF00_0000_0000_0000 | u64::from(*mode & 0xFF_FFFF) << 32 | u64::from(low);
        env.push(&[mode]);

        // 4-bit images are loaded as 8-bit ones.
        let half = u32::from(siz == 0);
        let load_siz = siz.max(1);
        let image = (set_image(stride >> half, env.addr(s.u32(0)) as i32) & !(0xFF << 48))
            | fmt << 53
            | load_siz << 51;
        let right = at[0] + size[0] * 4;
        let mut first = 0;
        while first < size[1] {
            let count = rows.min(size[1] - first);
            let top = at[1] + first * 4;
            let row = from[1] + if self.flip[1] { size[1] - first - count } else { first };
            let field = |v: i32, shift: u32| (v as u64 & 0xFFF) << shift;
            let (lrs, lrt) = (field(size[0] * 4 - 4, 12), field(count * 4 - 4, 0));
            env.push(&[image]);
            env.push(&[set_tile(7, fmt, load_siz, line as u64, 0, 0, CLAMP)]);
            env.push(&[LOAD_SYNC]);
            env.push(&[0x34 << 56
                | 7 << 24
                | field((from[0] * 4) >> half, 44)
                | field(row * 4, 32)
                | field(((from[0] + size[0] - 1) * 4) >> half, 12)
                | field((row + count - 1) * 4, 0)]);
            env.push(&[PIPE_SYNC]);
            env.push(&[set_tile(0, fmt, siz, line as u64, 0, 0, CLAMP)]);
            env.push(&[0x32 << 56 | lrs | lrt]);
            // What is left of the screen or above it is skipped in the texture.
            let hidden = [0.max(-at[0]), 0.max(-top)];
            let bottom = top + count * 4;
            if right > 0 && bottom > 0 {
                let st = std::array::from_fn(|i| {
                    let last = [size[0], count][i] - 1;
                    let odd = if i == 0 { (from[0] & half as i32) * 32 } else { 0 };
                    let skipped = hidden[i] * 8;
                    odd + if self.flip[i] { last * 32 - skipped } else { skipped }
                });
                let slope = self.flip.map(|f| if f { 0xFC00 } else { 0x400 });
                env.push(&rectangle(0, [at[0].max(0), top.max(0), right, bottom], st, slope));
            }
            first += count;
        }
        Step::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram([u8; 24]);

    impl HleBus for Ram {
        fn rdram_read(&mut self, _: u32, dst: &mut [u8]) {
            dst.copy_from_slice(&self.0);
        }
        fn rdram_write(&mut self, _: u32, _: &[u8]) {}
        fn emit_rdp(&mut self, _: &[u64]) {}
        fn rdp_full_sync(&mut self) {}
    }

    /// Draws a 64 by 70 image of 16 bits at (10, 10): loads and rectangles, or none when refused.
    fn draw(flip: u32, scale: u32) -> Option<Vec<u64>> {
        let mut ram = Ram([0; 24]);
        ram.0[1] = 0x10;
        ram.0[9] = 64;
        ram.0[11] = 64;
        ram.0[13] = 70;
        ram.0[15] = 2;
        let (mut words, mut lens) = (Vec::new(), Vec::new());
        let mut env = Env {
            segments: &[0; 16],
            copies: false,
            bus: &mut ram,
            words: &mut words,
            lens: &mut lens,
        };
        let mut sprite = Sprite2d::new(0, &mut env);
        sprite.scale_flip(0xBE00_0000 | flip, scale);
        let step = sprite.draw(40 << 16 | 40, &mut 0, 0, &mut env);
        words.retain(|w| matches!(w >> 56, 0x24 | 0x34) || *w == 0x400_0400);
        (step == Step::Done).then_some(words)
    }

    #[test]
    fn a_large_sprite_is_drawn_in_strips_as_the_exact_rsp_does() {
        let expected = [
            0x3400_0000_070F_C07C,
            0x2412_80A8_0002_8028,
            0x0400_0400,
            0x3400_0080_070F_C0FC,
            0x2412_8128_0002_80A8,
            0x0400_0400,
            0x3400_0100_070F_C114,
            0x2412_8140_0002_8128,
            0x0400_0400,
        ];
        assert_eq!(draw(0, 0x0400_0400).unwrap(), expected);
    }

    #[test]
    fn a_sprite_upside_down_starts_with_the_last_rows() {
        let loads: Vec<_> =
            draw(1, 0x0400_0400).unwrap().into_iter().filter(|w| w >> 56 == 0x34).collect();
        assert_eq!(loads, [0x3400_0098_070F_C114, 0x3400_0018_070F_C094, 0x3400_0000_070F_C014]);
    }

    #[test]
    fn a_scaled_sprite_is_left_to_the_exact_rsp() {
        assert_eq!(draw(0, 0x0200_0200), None);
    }
}
