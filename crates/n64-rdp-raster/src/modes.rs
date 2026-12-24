//! The RDP's mode bits, and what the renderer has to know of a combiner and a blender.
//!
//! The values are those of n64brew.dev's page "Reality Display Processor/Commands". `FMT_DEPTH` is the base's.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `shared/rt64_other_mode.h`, `shared/rt64_color_combiner.h`, `shared/rt64_blender.h` and
//! `shared/rt64_render_flags.h`. The shaders have the other half.

pub(crate) const FMT_RGBA: u8 = 0;
#[cfg(test)]
pub(crate) const FMT_CI: u8 = 2;
/// No format of the RDP: a depth image.
pub(crate) const FMT_DEPTH: u8 = 7;

pub(crate) const SIZ_4: u8 = 0;
pub(crate) const SIZ_8: u8 = 1;
pub(crate) const SIZ_16: u8 = 2;
pub(crate) const SIZ_32: u8 = 3;

pub(crate) const TILE_MIRROR: u8 = 1;
pub(crate) const TILE_CLAMP: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cycle {
    One,
    Two,
    Copy,
    Fill,
}

/// The other modes: the lower and the upper word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Modes {
    pub low: u32,
    pub high: u32,
}

/// What the renderer can do of a blender that the GPU's blending cannot: as the base numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Approximation {
    None,
    SquareMix,
    MultiplyMix,
}

/// One cycle's inputs of the blender: P, A, M and B.
#[derive(Clone, Copy)]
struct Inputs {
    p: u32,
    a: u32,
    m: u32,
    b: u32,
}

const PM_COLOR: u32 = 0;
const PM_MEMORY: u32 = 1;
const A_COMBINED: u32 = 0;
const A_ZERO: u32 = 3;
const B_ONE_MINUS_A: u32 = 0;
const B_ZERO: u32 = 3;

impl Inputs {
    fn passes(self) -> bool {
        self.a == A_ZERO || self.b == B_ZERO || (self.p == self.m && self.b == B_ONE_MINUS_A)
    }

    fn overflows(self) -> bool {
        !self.passes() && self.b != B_ONE_MINUS_A
    }

    fn memory(self) -> bool {
        self.p == PM_MEMORY || self.m == PM_MEMORY
    }

    fn alpha_blends(self, all: bool) -> bool {
        if all {
            (self.p == PM_MEMORY && self.a != A_ZERO) || (self.m == PM_MEMORY && self.b != B_ZERO)
        } else {
            self.p == PM_MEMORY
        }
    }
}

impl Modes {
    pub fn cycle(self) -> Cycle {
        match (self.high >> 20) & 3 {
            0 => Cycle::One,
            1 => Cycle::Two,
            2 => Cycle::Copy,
            _ => Cycle::Fill,
        }
    }

    /// 0 without a palette, and otherwise the two bits as they are.
    pub fn tlut(self) -> u32 {
        self.high & (3 << 14)
    }

    pub fn lod(self) -> bool {
        self.high & (1 << 16) != 0
    }

    pub fn perspective(self) -> bool {
        self.high & (1 << 19) != 0
    }

    pub fn rgb_dither(self) -> usize {
        ((self.high >> 6) & 3) as usize
    }

    pub fn depth_compare(self) -> bool {
        self.low & (1 << 4) != 0
    }

    pub fn depth_update(self) -> bool {
        self.low & (1 << 5) != 0
    }

    /// Only what is at the depth that is there already is drawn.
    pub fn decal(self) -> bool {
        self.depth_compare() && (self.low >> 10) & 3 == 3
    }

    /// Coverage adds up in memory: it wraps, or it is kept.
    pub fn coverage_adds(self) -> bool {
        matches!((self.low >> 8) & 3, 1 | 3)
    }

    fn force_blend(self) -> bool {
        self.low & (1 << 14) != 0
    }

    fn inputs(self, second: bool) -> Inputs {
        let inputs = self.low >> 16;
        let s = if second { 0 } else { 2 };
        Inputs {
            p: (inputs >> (12 + s)) & 3,
            a: (inputs >> (8 + s)) & 3,
            m: (inputs >> (4 + s)) & 3,
            b: (inputs >> s) & 3,
        }
    }

    /// Something of what is in the framebuffer stays.
    pub fn uses_alpha_blend(self) -> bool {
        let force = self.force_blend();
        match self.cycle() {
            Cycle::Two => {
                self.inputs(true).alpha_blends(force) || self.inputs(false).alpha_blends(true)
            }
            Cycle::One => self.inputs(false).alpha_blends(force),
            Cycle::Copy | Cycle::Fill => false,
        }
    }

    pub fn approximation(self) -> Approximation {
        let (first, second) = (self.inputs(false), self.inputs(true));
        if self.cycle() != Cycle::Two {
            return Approximation::None;
        }
        let simple = !(first.overflows() && first.memory())
            && !(first.memory() && !first.passes())
            && !(second.overflows() && second.memory());
        if simple {
            return Approximation::None;
        }
        let over = |i: Inputs| i.m == PM_MEMORY && i.b == B_ONE_MINUS_A;
        if !over(first) || !over(second) || second.p != PM_COLOR {
            return Approximation::None;
        }
        if first.p == PM_COLOR && first.a == A_COMBINED && second.a == A_COMBINED {
            Approximation::SquareMix
        } else if first.p != PM_MEMORY {
            Approximation::MultiplyMix
        } else {
            Approximation::None
        }
    }
}

/// The combiner's modes: the lower 24 bits of the command's first word, and its second word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Combine {
    pub low: u32,
    pub high: u32,
}

impl Combine {
    /// The color's inputs A, B, C and D.
    fn color(self, second: bool) -> [u32; 4] {
        let (l, h) = (self.low, self.high);
        if second {
            [(l >> 5) & 15, (h >> 24) & 15, l & 31, (h >> 6) & 7]
        } else {
            [(l >> 20) & 15, (h >> 28) & 15, (l >> 15) & 31, (h >> 15) & 7]
        }
    }

    fn alpha(self, second: bool) -> [u32; 4] {
        let (l, h) = (self.low, self.high);
        if second {
            [(h >> 21) & 7, (h >> 3) & 7, (h >> 18) & 7, h & 7]
        } else {
            [(l >> 12) & 7, (h >> 12) & 7, (l >> 9) & 7, (h >> 9) & 7]
        }
    }

    /// Texel `0` or `1` as this cycle selects it, in the color, as an alpha for the color, or in the alpha.
    fn selects(self, second: bool, texel: u32) -> bool {
        self.color(second)
            .iter()
            .enumerate()
            .any(|(i, &c)| c == 1 + texel || (i == 2 && c == 8 + texel))
            || self.alpha(second).contains(&(1 + texel))
    }

    /// Whether a call needs texel `index`. In one-cycle mode, texel 1 is the next pixel's texel 0. With `next_pixel` it counts as texel 1,
    /// and otherwise as texel 0, whose tile it has.
    pub fn uses_texel(self, modes: Modes, index: u32, next_pixel: bool) -> bool {
        match modes.cycle() {
            Cycle::Copy => index == 0,
            Cycle::Fill => false,
            Cycle::One if next_pixel => self.selects(true, index),
            Cycle::One => index == 0 && (self.selects(true, 0) || self.selects(true, 1)),
            // The second cycle has the two texels the other way around.
            Cycle::Two => self.selects(false, index) || self.selects(true, 1 - index),
        }
    }
}

/// What the shader has to know of a call beside its modes. `shaders/modes.glsl` reads the bits.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Flags {
    pub rect: bool,
    pub approximation: u32,
    pub dynamic_tiles: bool,
    pub raw_tmem: bool,
    pub cms: [u8; 2],
    pub cmt: [u8; 2],
    pub sampler: [u8; 2],
    pub texture: [bool; 2],
    pub upscale_2d: bool,
    pub deep_color: bool,
    /// Copy mode on a 16-bit image, where alpha compare looks at the texel's own alpha bit.
    pub alpha_bit: bool,
}

impl Flags {
    pub fn bits(self) -> u32 {
        u32::from(self.rect)
            | (self.approximation & 3) << 1
            | u32::from(self.dynamic_tiles) << 3
            | u32::from(self.raw_tmem) << 4
            | u32::from(self.cms[0] & 3) << 5
            | u32::from(self.cmt[0] & 3) << 7
            | u32::from(self.cms[1] & 3) << 9
            | u32::from(self.cmt[1] & 3) << 11
            | u32::from(self.texture[0]) << 13
            | u32::from(self.texture[1]) << 14
            | u32::from(self.sampler[0] & 15) << 15
            | u32::from(self.sampler[1] & 15) << 19
            | u32::from(self.upscale_2d) << 23
            | u32::from(self.deep_color) << 24
            | u32::from(self.alpha_bit) << 25
    }
}

/// The GPU's sampler for a way of addressing, from 1 to 9, as `shaders/sampler.glsl` numbers them.
pub(crate) fn native_sampler(cms: u8, cmt: u8) -> u8 {
    let axis = |c: u8| if c & TILE_CLAMP != 0 { 2 } else { c & TILE_MIRROR };
    1 + axis(cms) * 3 + axis(cmt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_combiner_names_the_texels_it_needs() {
        // Both cycles: (0 - 0) * 0 + texel 0.
        let texel0 = Combine { low: 0, high: (1 << 15) | (1 << 9) | (1 << 6) | 1 };
        let one = Modes::default();
        assert!(texel0.uses_texel(one, 0, false));
        assert!(!texel0.uses_texel(one, 1, false));
        // In two-cycle mode the second cycle's texel 0 is texel 1.
        let two = Modes { low: 0, high: 1 << 20 };
        assert!(texel0.uses_texel(two, 1, false));
        assert!(!texel0.uses_texel(Modes { low: 0, high: 3 << 20 }, 0, false));
    }

    #[test]
    fn a_blender_with_memory_in_it_blends() {
        // Color * alpha + memory * (1 - alpha), as transparent surfaces have it.
        let modes = Modes { low: (1 << 22) | (1 << 14), high: 0 };
        assert!(modes.uses_alpha_blend());
        assert!(!Modes::default().uses_alpha_blend());
    }

    #[test]
    fn nine_samplers_have_nine_numbers() {
        assert_eq!(native_sampler(0, 0), 1);
        assert_eq!(native_sampler(TILE_MIRROR, 0), 4);
        assert_eq!(native_sampler(TILE_CLAMP | TILE_MIRROR, TILE_CLAMP), 9);
    }
}
