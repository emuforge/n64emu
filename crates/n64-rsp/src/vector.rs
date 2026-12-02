// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/interpreter-vpu.cpp and rsp.hpp (the calculations and moves of the vector unit, and
// its registers).
//
// Copyright (c) 2004-2025 ares team, Near et al
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, as plain loops over lanes
// without branches or intrinsics. Accumulators are added in parts of 16 bits, and only one version
// of each calculation is here.

//! The vector unit: its registers, and what each of its calculations does. Which instruction
//! calls what is in [`Rsp::execute`](crate::Rsp::execute).
//!
//! **Each calculation is a plain loop over eight lanes without a branch,** so that the compiler
//! can do several lanes at once. The accumulator of a lane has 48 bits, in three parts of 16.
//! Flags are masks: all bits of a lane are set, or none.
#![allow(
    clippy::needless_range_loop,
    reason = "several registers are used in one loop, all by lane"
)]

use crate::divide;

/// A vector register: eight lanes of 16 bits. Lane 0 is the one that comes first in memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C, align(16))]
pub struct Lanes(pub [u16; 8]);

impl Lanes {
    /// All lanes are 0, or no flag is set.
    pub const ZERO: Self = Self([0; 8]);

    /// The register as 16 bytes, in the order that they have in memory.
    #[inline(always)]
    pub fn to_bytes(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        for (pair, lane) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(self.0) {
            pair.copy_from_slice(&lane.to_be_bytes());
        }
        bytes
    }

    /// The register with these bytes.
    #[inline(always)]
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        let mut lanes = [0; 8];
        for (lane, pair) in lanes.iter_mut().zip(bytes.as_chunks().0) {
            *lane = u16::from_be_bytes(*pair);
        }
        Self(lanes)
    }

    /// The lanes that an instruction's element field (0 to 15) selects from its last operand: all
    /// of them, or one for each two, four or eight lanes.
    #[inline(always)]
    pub fn select(&self, element: u32) -> Self {
        let v = &self.0;
        match element & 15 {
            0 | 1 => *self,
            2 => Self([v[0], v[0], v[2], v[2], v[4], v[4], v[6], v[6]]),
            3 => Self([v[1], v[1], v[3], v[3], v[5], v[5], v[7], v[7]]),
            4 => Self([v[0], v[0], v[0], v[0], v[4], v[4], v[4], v[4]]),
            5 => Self([v[1], v[1], v[1], v[1], v[5], v[5], v[5], v[5]]),
            6 => Self([v[2], v[2], v[2], v[2], v[6], v[6], v[6], v[6]]),
            7 => Self([v[3], v[3], v[3], v[3], v[7], v[7], v[7], v[7]]),
            one => Self([v[one as usize & 7]; 8]),
        }
    }

    /// Eight flags as bits. Lane 0 is bit 0.
    fn bits(&self) -> u32 {
        self.0.iter().enumerate().map(|(n, &lane)| u32::from(lane != 0) << n).sum()
    }

    /// Eight flags from bits.
    fn from_bits(bits: u32) -> Self {
        Self(core::array::from_fn(|n| mask(bits >> n & 1 != 0)))
    }
}

/// A flag as a mask.
#[inline(always)]
fn mask(flag: bool) -> u16 {
    u16::from(flag).wrapping_neg()
}

/// The first value where the mask is set, and else the second.
#[inline(always)]
fn pick(mask: u16, yes: u16, no: u16) -> u16 {
    yes & mask | no & !mask
}

/// A lane as a number with its sign.
#[inline(always)]
fn signed(lane: u16) -> i32 {
    i32::from(lane.cast_signed())
}

/// The nearest number that fits in 16 bits with a sign.
#[inline(always)]
fn clamp(value: i32) -> u16 {
    value.clamp(-0x8000, 0x7fff) as u16
}

/// All that the vector unit has.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Vector {
    /// The registers.
    pub r: [Lanes; 32],
    /// Bits 32 to 47 of the accumulators.
    pub high: Lanes,
    /// Bits 16 to 31.
    pub mid: Lanes,
    /// Bits 0 to 15.
    pub low: Lanes,
    /// VCO's upper half: "not equal".
    pub unequal: Lanes,
    /// VCO's lower half: the carry.
    pub carry: Lanes,
    /// VCC's upper half: "greater or equal", of a clip.
    pub greater: Lanes,
    /// VCC's lower half: a comparison, or "less or equal" of a clip.
    pub compare: Lanes,
    /// VCE.
    pub extension: Lanes,
    /// The upper half of the next division's input.
    pub divide_in: u16,
    /// The upper half of the last division's result.
    pub divide_out: u16,
    /// Whether the upper half of the input was given.
    pub divide_double: bool,
}

impl Default for Vector {
    fn default() -> Self {
        Self {
            r: [Lanes::ZERO; 32],
            high: Lanes::ZERO,
            mid: Lanes::ZERO,
            low: Lanes::ZERO,
            unequal: Lanes::ZERO,
            carry: Lanes::ZERO,
            greater: Lanes::ZERO,
            compare: Lanes::ZERO,
            extension: Lanes::ZERO,
            divide_in: 0,
            divide_out: 0,
            divide_double: false,
        }
    }
}

/// Three parts of 16 bits, each in a lane of 32, to add to the accumulators.
#[derive(Clone, Copy)]
struct Parts {
    low: [u32; 8],
    mid: [u32; 8],
    high: [u32; 8],
}

impl Parts {
    /// The products of each pair of lanes, as numbers of 32 bits.
    #[inline(always)]
    fn products(
        vs: &Lanes,
        vt: &Lanes,
        s: impl Fn(u16) -> i32,
        t: impl Fn(u16) -> i32,
    ) -> [i32; 8] {
        let mut products = [0i32; 8];
        for n in 0..8 {
            products[n] = s(vs.0[n]).wrapping_mul(t(vt.0[n]));
        }
        products
    }

    /// From numbers of 32 bits with a sign.
    #[inline(always)]
    fn of(values: [i32; 8]) -> Self {
        let mut parts = Self { low: [0; 8], mid: [0; 8], high: [0; 8] };
        for n in 0..8 {
            parts.low[n] = values[n] as u32 & 0xffff;
            parts.mid[n] = values[n] as u32 >> 16;
            parts.high[n] = (values[n] >> 31) as u32 & 0xffff;
        }
        parts
    }

    /// From twice these numbers. The double can need a bit more than 32 have.
    #[inline(always)]
    fn of_doubles(values: [i32; 8]) -> Self {
        let mut parts = Self { low: [0; 8], mid: [0; 8], high: [0; 8] };
        for n in 0..8 {
            parts.low[n] = (values[n] << 1) as u32 & 0xffff;
            parts.mid[n] = (values[n] >> 15) as u32 & 0xffff;
            parts.high[n] = (values[n] >> 31) as u32 & 0xffff;
        }
        parts
    }
}

/// A number from a register, without its sign.
#[inline(always)]
fn unsigned(lane: u16) -> i32 {
    i32::from(lane)
}

impl Vector {
    /// Puts a product into the accumulators.
    #[inline(always)]
    fn set(&mut self, parts: &Parts) {
        for n in 0..8 {
            self.low.0[n] = parts.low[n] as u16;
            self.mid.0[n] = parts.mid[n] as u16;
            self.high.0[n] = parts.high[n] as u16;
        }
    }

    /// Adds a product to the accumulators.
    #[inline(always)]
    fn add(&mut self, parts: &Parts) {
        for n in 0..8 {
            let low = u32::from(self.low.0[n]) + parts.low[n];
            let mid = u32::from(self.mid.0[n]) + parts.mid[n] + (low >> 16);
            let high = u32::from(self.high.0[n]) + parts.high[n] + (mid >> 16);
            self.low.0[n] = low as u16;
            self.mid.0[n] = mid as u16;
            self.high.0[n] = high as u16;
        }
    }

    /// The upper 32 bits of a lane's accumulator.
    #[inline(always)]
    fn upper(&self, n: usize) -> i32 {
        (u32::from(self.high.0[n]) << 16 | u32::from(self.mid.0[n])).cast_signed()
    }

    /// Bits 16 to 31 of the accumulators, clamped with their sign.
    #[inline(always)]
    fn clamp_mid(&self) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            result.0[n] = clamp(self.upper(n));
        }
        result
    }

    /// Bits 0 to 15 of the accumulators. Where the rest does not fit, they are 0 or `$FFFF`.
    #[inline(always)]
    fn clamp_low(&self) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let upper = self.upper(n);
            let fits = mask(upper >= -0x8000) & mask(upper <= 0x7fff);
            result.0[n] = pick(fits, self.low.0[n], mask(upper >= 0));
        }
        result
    }

    /// Bits 16 to 31 of the accumulators, as a number without a sign: 0 to `$FFFF`.
    #[inline(always)]
    fn clamp_unsigned(&self) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let upper = self.upper(n);
            result.0[n] = pick(mask(upper > 0x7fff), 0xffff, self.mid.0[n]) & mask(upper >= 0);
        }
        result
    }

    /// Bits 16 to 31 of twice the product of two signed fractions, rounded.
    #[inline(always)]
    fn multiply_rounded(&mut self, vs: &Lanes, vt: &Lanes) {
        let mut products = Parts::products(vs, vt, signed, signed);
        for product in &mut products {
            *product += 0x4000;
        }
        self.set(&Parts::of_doubles(products));
    }

    /// Adds twice the product of two signed fractions.
    #[inline(always)]
    fn add_doubled(&mut self, vs: &Lanes, vt: &Lanes) {
        self.add(&Parts::of_doubles(Parts::products(vs, vt, signed, signed)));
    }

    /// VMULF. As whole arrays, as [`Vector::vmudh`]: the same as [`Vector::multiply_rounded`] and then [`Vector::clamp_mid`].
    pub fn vmulf(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let products: [i32; 8] =
            core::array::from_fn(|n| signed(vs.0[n]) * signed(vt.0[n]) + 0x4000);
        self.low = Lanes(products.map(|product| (product << 1) as u16));
        self.mid = Lanes(products.map(|product| (product >> 15) as u16));
        self.high = Lanes(products.map(|product| (product >> 31) as u16));
        Lanes(core::array::from_fn(|n| {
            clamp((u32::from(self.high.0[n]) << 16 | u32::from(self.mid.0[n])).cast_signed())
        }))
    }

    /// VMULU.
    pub fn vmulu(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        self.multiply_rounded(vs, vt);
        self.clamp_unsigned()
    }

    /// VMACF.
    pub fn vmacf(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        self.add_doubled(vs, vt);
        self.clamp_mid()
    }

    /// VMACU.
    pub fn vmacu(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        self.add_doubled(vs, vt);
        self.clamp_unsigned()
    }

    /// VMULQ.
    pub fn vmulq(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let product = signed(vs.0[n]) * signed(vt.0[n]);
            let product = product + (product >> 31 & 31);
            self.high.0[n] = (product >> 16) as u16;
            self.mid.0[n] = product as u16;
            self.low.0[n] = 0;
            result.0[n] = clamp(product >> 1) & !15;
        }
        result
    }

    /// VMACQ. It has no operands.
    pub fn vmacq(&mut self) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let mut value = self.upper(n);
            if value & 0x20 == 0 {
                if value < 0 {
                    value += 32;
                } else if value >= 32 {
                    value -= 32;
                }
            }
            self.high.0[n] = (value >> 16) as u16;
            self.mid.0[n] = value as u16;
            result.0[n] = clamp(value >> 1) & !15;
        }
        result
    }

    /// VRNDP: adds where the accumulator is not negative. `shifted` is bit 0 of the field that
    /// is VS elsewhere.
    pub fn vrndp(&mut self, shifted: bool, vt: &Lanes) -> Lanes {
        self.round(shifted, vt, 0)
    }

    /// VRNDN: adds where the accumulator is negative.
    pub fn vrndn(&mut self, shifted: bool, vt: &Lanes) -> Lanes {
        self.round(shifted, vt, 0xffff)
    }

    /// Adds where the accumulator's sign is this.
    #[inline(always)]
    fn round(&mut self, shifted: bool, vt: &Lanes, sign: u16) -> Lanes {
        let mut values = [0; 8];
        for n in 0..8 {
            let value = signed(vt.0[n]) << if shifted { 16 } else { 0 };
            let applies = mask(signed(self.high.0[n]) < 0) ^ !sign;
            values[n] = value & signed(applies);
        }
        self.add(&Parts::of(values));
        self.clamp_mid()
    }

    /// VMUDL.
    pub fn vmudl(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.low.0[n] = ((u32::from(vs.0[n]) * u32::from(vt.0[n])) >> 16) as u16;
        }
        self.mid = Lanes::ZERO;
        self.high = Lanes::ZERO;
        self.low
    }

    /// VMUDM.
    pub fn vmudm(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        self.set(&Parts::of(Parts::products(vs, vt, signed, unsigned)));
        self.mid
    }

    /// VMUDN. As whole arrays of 16 bits, as [`Vector::vmudh`]: the same as setting the accumulators to [`Parts::of`] the products
    /// of VS without a sign and VT with one. The upper half of that product is the one of both with a sign, plus VT where VS's
    /// top bit is set.
    pub fn vmudn(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let low: [u16; 8] = core::array::from_fn(|n| vs.0[n].wrapping_mul(vt.0[n]));
        let mid: [u16; 8] = core::array::from_fn(|n| {
            let high = ((signed(vs.0[n]) * signed(vt.0[n])) >> 16) as u16;
            high.wrapping_add(vt.0[n] & mask(vs.0[n] & 0x8000 != 0))
        });
        self.low = Lanes(low);
        self.mid = Lanes(mid);
        self.high = Lanes(mid.map(|mid| mask(mid & 0x8000 != 0)));
        self.low
    }

    /// VMUDH. Written as whole arrays of 16 bits, so that LLVM uses eight lanes at once: the accumulator's bits 16 to 47 are the
    /// product, and the result is the product clamped, as [`Vector::clamp_mid`] would give it.
    pub fn vmudh(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let low: [u16; 8] = core::array::from_fn(|n| vs.0[n].wrapping_mul(vt.0[n]));
        let high: [u16; 8] =
            core::array::from_fn(|n| ((signed(vs.0[n]) * signed(vt.0[n])) >> 16) as u16);
        self.mid = Lanes(low);
        self.high = Lanes(high);
        self.low = Lanes::ZERO;
        Lanes(core::array::from_fn(|n| {
            clamp((u32::from(high[n]) << 16 | u32::from(low[n])).cast_signed())
        }))
    }

    /// VMADL.
    pub fn vmadl(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let mut parts = Parts { low: [0; 8], mid: [0; 8], high: [0; 8] };
        for n in 0..8 {
            parts.low[n] = (u32::from(vs.0[n]) * u32::from(vt.0[n])) >> 16;
        }
        self.add(&parts);
        self.clamp_low()
    }

    /// VMADM.
    pub fn vmadm(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        self.add(&Parts::of(Parts::products(vs, vt, signed, unsigned)));
        self.clamp_mid()
    }

    /// VMADN.
    pub fn vmadn(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        self.add(&Parts::of(Parts::products(vs, vt, unsigned, signed)));
        self.clamp_low()
    }

    /// VMADH.
    pub fn vmadh(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let sum = self.upper(n).wrapping_add(signed(vs.0[n]) * signed(vt.0[n]));
            self.mid.0[n] = sum as u16;
            self.high.0[n] = (sum >> 16) as u16;
        }
        self.clamp_mid()
    }

    /// Clears VCO.
    #[inline(always)]
    fn clear_vco(&mut self) {
        self.carry = Lanes::ZERO;
        self.unequal = Lanes::ZERO;
    }

    /// VADD.
    pub fn vadd(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let sum = signed(vs.0[n]) + signed(vt.0[n]) - signed(self.carry.0[n]);
            self.low.0[n] = sum as u16;
            result.0[n] = clamp(sum);
        }
        self.clear_vco();
        result
    }

    /// VSUB.
    pub fn vsub(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let difference = signed(vs.0[n]) - signed(vt.0[n]) + signed(self.carry.0[n]);
            self.low.0[n] = difference as u16;
            result.0[n] = clamp(difference);
        }
        self.clear_vco();
        result
    }

    /// VABS.
    pub fn vabs(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        let mut result = Lanes::ZERO;
        for n in 0..8 {
            let negative = mask(signed(vs.0[n]) < 0);
            let value = signed(vt.0[n] & mask(vs.0[n] != 0) ^ negative) - signed(negative);
            self.low.0[n] = value as u16;
            result.0[n] = clamp(value);
        }
        result
    }

    /// VADDC.
    pub fn vaddc(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let sum = vs.0[n].wrapping_add(vt.0[n]);
            self.low.0[n] = sum;
            self.carry.0[n] = mask(sum < vs.0[n]);
        }
        self.unequal = Lanes::ZERO;
        self.low
    }

    /// VSUBC.
    pub fn vsubc(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.low.0[n] = vs.0[n].wrapping_sub(vt.0[n]);
            self.carry.0[n] = mask(vs.0[n] < vt.0[n]);
            self.unequal.0[n] = mask(vs.0[n] != vt.0[n]);
        }
        self.low
    }

    /// The opcodes without an instruction: they give 0, and leave the sum in the accumulator.
    pub fn vzero(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.low.0[n] = vs.0[n].wrapping_add(vt.0[n]);
        }
        Lanes::ZERO
    }

    /// VSAR: a part of the accumulators, as the element field says.
    pub fn vsar(&self, element: u32) -> Lanes {
        match element {
            8 => self.high,
            9 => self.mid,
            10 => self.low,
            _ => Lanes::ZERO,
        }
    }

    /// Takes the first operand where the comparison is true. It clears the other flags. That it
    /// clears the upper half of VCC is marked as unverified in the base for VEQ, VNE and VGE.
    #[inline(always)]
    fn choose(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.low.0[n] = pick(self.compare.0[n], vs.0[n], vt.0[n]);
        }
        self.greater = Lanes::ZERO;
        self.clear_vco();
        self.low
    }

    /// VLT.
    pub fn vlt(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let less = mask(signed(vs.0[n]) < signed(vt.0[n]));
            let equal = mask(vs.0[n] == vt.0[n]);
            self.compare.0[n] = less | equal & self.carry.0[n] & self.unequal.0[n];
        }
        self.choose(vs, vt)
    }

    /// VEQ.
    pub fn veq(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.compare.0[n] = mask(vs.0[n] == vt.0[n]) & !self.unequal.0[n];
        }
        self.choose(vs, vt)
    }

    /// VNE.
    pub fn vne(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.compare.0[n] = mask(vs.0[n] != vt.0[n]) | self.unequal.0[n];
        }
        self.choose(vs, vt)
    }

    /// VGE.
    pub fn vge(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let greater = mask(signed(vs.0[n]) > signed(vt.0[n]));
            let equal = mask(vs.0[n] == vt.0[n]);
            self.compare.0[n] = greater | equal & !(self.carry.0[n] & self.unequal.0[n]);
        }
        self.choose(vs, vt)
    }

    /// VCL.
    pub fn vcl(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let (s, t) = (vs.0[n], vt.0[n]);
            let (opposite, unequal) = (self.carry.0[n], self.unequal.0[n]);
            let sum = s.wrapping_add(t);
            let no_carry = mask(sum >= s);
            let zero = mask(sum == 0);
            let less = pick(self.extension.0[n], zero | no_carry, zero & no_carry);
            let less = pick(opposite & !unequal, less, self.compare.0[n]);
            let greater = pick(opposite | unequal, self.greater.0[n], mask(s >= t));
            let negated = (t ^ opposite).wrapping_sub(opposite);
            self.low.0[n] = pick(pick(opposite, less, greater), negated, s);
            self.compare.0[n] = less;
            self.greater.0[n] = greater;
        }
        self.clear_vco();
        self.extension = Lanes::ZERO;
        self.low
    }

    /// VCH.
    pub fn vch(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let (s, t) = (vs.0[n], vt.0[n]);
            let opposite = mask(signed(s ^ t) < 0);
            let negative = mask(signed(t) < 0);
            let negated = (t ^ opposite).wrapping_sub(opposite);
            let difference = s.wrapping_sub(negated);
            let less = pick(opposite, mask(signed(difference) <= 0), negative);
            let greater = pick(opposite, negative, mask(signed(difference) >= 0));
            let extension = mask(difference == 0xffff) & opposite;
            self.low.0[n] = pick(pick(opposite, less, greater), negated, s);
            self.compare.0[n] = less;
            self.greater.0[n] = greater;
            self.carry.0[n] = opposite;
            self.unequal.0[n] = mask(difference != 0) & !extension;
            self.extension.0[n] = extension;
        }
        self.low
    }

    /// VCR.
    pub fn vcr(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            let (s, t) = (vs.0[n], vt.0[n]);
            let opposite = mask(signed(s ^ t) < 0);
            let negative = mask(signed(t) < 0);
            let less = pick(opposite, mask(signed(s) + signed(t) < 0), negative);
            let greater = pick(opposite, negative, mask(signed(s) >= signed(t)));
            self.low.0[n] = pick(pick(opposite, less, greater), t ^ opposite, s);
            self.compare.0[n] = less;
            self.greater.0[n] = greater;
        }
        self.clear_vco();
        self.extension = Lanes::ZERO;
        self.low
    }

    /// VMRG.
    pub fn vmrg(&mut self, vs: &Lanes, vt: &Lanes) -> Lanes {
        for n in 0..8 {
            self.low.0[n] = pick(self.compare.0[n], vs.0[n], vt.0[n]);
        }
        self.clear_vco();
        self.low
    }

    /// Any of VAND, VNAND, VOR, VNOR, VXOR and VNXOR.
    #[inline(always)]
    pub fn logic(&mut self, vs: &Lanes, vt: &Lanes, f: impl Fn(u16, u16) -> u16) -> Lanes {
        for n in 0..8 {
            self.low.0[n] = f(vs.0[n], vt.0[n]);
        }
        self.low
    }

    /// VMOV. `lane` is the one that is written, and `vt` is after its element was selected.
    pub fn vmov(&mut self, vd: usize, lane: usize, vt: &Lanes) {
        self.r[vd].0[lane & 7] = vt.0[lane & 7];
        self.low = *vt;
    }

    /// VRCP, VRCPL, VRSQ and VRSQL. `low` is for those with an L, and `f` is the function.
    pub fn divide(
        &mut self,
        vd: usize,
        lane: usize,
        vt: &Lanes,
        element: u32,
        low: bool,
        f: fn(i32) -> i32,
    ) {
        let value = vt.0[element as usize & 7];
        let input = if low && self.divide_double {
            i32::from(self.divide_in.cast_signed()) << 16 | i32::from(value)
        } else {
            signed(value)
        };
        let result = f(input);
        self.divide_double = false;
        self.divide_out = (result >> 16) as u16;
        self.low = vt.select(element);
        self.r[vd].0[lane & 7] = result as u16;
    }

    /// VRCPH and VRSQH.
    pub fn divide_high(&mut self, vd: usize, lane: usize, vt: &Lanes, element: u32) {
        self.low = vt.select(element);
        self.divide_double = true;
        self.divide_in = vt.0[element as usize & 7];
        self.r[vd].0[lane & 7] = self.divide_out;
    }

    /// CFC2: VCO, VCC or VCE as 16 bits with their sign. That number 3 is VCE as well is
    /// marked as unverified in the base.
    pub fn control(&self, register: usize) -> u32 {
        let (high, low) = match register & 3 {
            0 => (&self.unequal, &self.carry),
            1 => (&self.greater, &self.compare),
            _ => (&Lanes::ZERO, &self.extension),
        };
        i32::from(((high.bits() << 8 | low.bits()) as u16).cast_signed()).cast_unsigned()
    }

    /// CTC2.
    pub fn set_control(&mut self, register: usize, value: u32) {
        let (high, low) = (Lanes::from_bits(value >> 8), Lanes::from_bits(value));
        match register & 3 {
            0 => (self.unequal, self.carry) = (high, low),
            1 => (self.greater, self.compare) = (high, low),
            _ => self.extension = low,
        }
    }

    /// MFC2: two bytes from this one on, with their sign.
    pub fn bytes(&self, vs: usize, byte: usize) -> u32 {
        let bytes = self.r[vs].to_bytes();
        let value = i16::from_be_bytes([bytes[byte & 15], bytes[((byte & 15) + 1) & 15]]);
        i32::from(value).cast_unsigned()
    }

    /// MTC2. Byte 16 is not there, and nothing wraps to byte 0.
    pub fn set_bytes(&mut self, vs: usize, byte: usize, value: u32) {
        let mut bytes = self.r[vs].to_bytes();
        bytes[byte & 15] = (value >> 8) as u8;
        if byte & 15 != 15 {
            bytes[(byte & 15) + 1] = value as u8;
        }
        self.r[vs] = Lanes::from_bytes(bytes);
    }
}

/// The functions that [`Vector::divide`] can use.
pub const RECIPROCAL: fn(i32) -> i32 = divide::reciprocal;
/// One divided by the square root.
pub const INVERSE_ROOT: fn(i32) -> i32 = divide::inverse_root;
