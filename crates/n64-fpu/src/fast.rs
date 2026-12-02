//! A quicker way to the same result, on the host's floating point unit, where it has the same rules: rounding to the nearest number, with
//! operands and a result that are normal numbers (IEEE 754, which both follow there). It gives `None` for anything else, which the exact
//! way then does.
//!
//! **Only the inexact flag can be raised then,** and it is found exactly: from the rounding error of a sum (TwoSum, which is exact when
//! rounding to the nearest), from a product that fits into a double for S, and from what a fused multiply-add leaves for D. Results in the
//! lowest binade are left to the exact way, as are results that a fused multiply-add could leave a remainder too small for (see `TINY_D`).
//! The tests in this file compare it with the exact way on many random operands.

use crate::{Flags, Outcome};

/// The flags of a result that is exact, or not.
const fn inexact(is_inexact: bool) -> Flags {
    Flags(is_inexact as u8)
}

/// Whether a single is a normal number that is not in the lowest binade, so that no tininess can be in question.
#[inline(always)]
const fn is_plain_s(bits: u32) -> bool {
    let exponent = bits >> 23 & 0xFF;
    exponent > 1 && exponent < 0xFF
}

/// The same for a double.
#[inline(always)]
const fn is_plain_d(bits: u64) -> bool {
    let exponent = bits >> 52 & 0x7FF;
    exponent > 1 && exponent < 0x7FF
}

/// Whether a single operand is normal.
#[inline(always)]
const fn is_normal_s(bits: u32) -> bool {
    let exponent = bits >> 23 & 0xFF;
    exponent != 0 && exponent != 0xFF
}

/// Whether a double operand is normal.
#[inline(always)]
const fn is_normal_d(bits: u64) -> bool {
    let exponent = bits >> 52 & 0x7FF;
    exponent != 0 && exponent != 0x7FF
}

/// The lowest exponent of a product of doubles for which the remainder of a fused multiply-add is never below the smallest denormal.
/// The remainder is a multiple of the product of the operands' last bits, which is at least 2^(e - 104) for a product at 2^e. The smallest
/// denormal is 2^-1074. So e >= -970 is enough, which is a biased exponent of 53 and more. Some margin is left.
const TINY_D: u64 = 60;

/// ADD.S, or SUB.S with the sign of `ft` changed.
#[inline]
pub fn add_s(fs: u32, ft: u32) -> Option<Outcome<u32>> {
    if !is_normal_s(fs) || !is_normal_s(ft) {
        return None;
    }
    let (a, b) = (f32::from_bits(fs), f32::from_bits(ft));
    let sum = a + b;
    if !is_plain_s(sum.to_bits()) {
        return None;
    }
    // TwoSum: the rounding error of the sum, exactly.
    let b_part = sum - a;
    let error = (a - (sum - b_part)) + (b - b_part);
    Some(Outcome { bits: sum.to_bits(), flags: inexact(error != 0.0) })
}

/// MUL.S.
#[inline]
pub fn mul_s(fs: u32, ft: u32) -> Option<Outcome<u32>> {
    if !is_normal_s(fs) || !is_normal_s(ft) {
        return None;
    }
    // 24 and 24 bits fit into the 53 of a double, and so do the exponents: the product is exact there, and rounded once.
    let exact = f64::from(f32::from_bits(fs)) * f64::from(f32::from_bits(ft));
    let product = exact as f32;
    if !is_plain_s(product.to_bits()) {
        return None;
    }
    Some(Outcome { bits: product.to_bits(), flags: inexact(f64::from(product) != exact) })
}

/// ADD.D, or SUB.D with the sign of `ft` changed.
#[inline]
pub fn add_d(fs: u64, ft: u64) -> Option<Outcome<u64>> {
    if !is_normal_d(fs) || !is_normal_d(ft) {
        return None;
    }
    let (a, b) = (f64::from_bits(fs), f64::from_bits(ft));
    let sum = a + b;
    if !is_plain_d(sum.to_bits()) {
        return None;
    }
    let b_part = sum - a;
    let error = (a - (sum - b_part)) + (b - b_part);
    Some(Outcome { bits: sum.to_bits(), flags: inexact(error != 0.0) })
}

/// MUL.D.
#[inline]
pub fn mul_d(fs: u64, ft: u64) -> Option<Outcome<u64>> {
    if !is_normal_d(fs) || !is_normal_d(ft) {
        return None;
    }
    let (a, b) = (f64::from_bits(fs), f64::from_bits(ft));
    let product = a * b;
    let bits = product.to_bits();
    if !is_plain_d(bits) || bits >> 52 & 0x7FF < TINY_D {
        return None;
    }
    // What is left of the exact product, which a fused multiply-add rounds only once.
    let rest = a.mul_add(b, -product);
    Some(Outcome { bits, flags: inexact(rest != 0.0) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{Double, Single};
    use crate::{Mode, arithmetic};

    /// A generator of numbers that look random (xorshift64).
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// Bits with an exponent near `around`, or anywhere, or a special value, with random fractions.
        fn bits(&mut self, exponent_bits: u32, fraction_bits: u32, around: u64) -> u64 {
            let top = (1u64 << exponent_bits) - 1;
            let exponent = match self.next() % 8 {
                0 => self.next() % (top + 1),
                1 => [0, 1, 2, top - 1, top][(self.next() % 5) as usize],
                2 => self.next() % 4 + top - 4,
                3 => self.next() % 60,
                _ => (around + self.next() % 40).saturating_sub(20).min(top),
            };
            let fraction = match self.next() % 6 {
                0 => 0,
                1 => (1 << fraction_bits) - 1 - self.next() % 4,
                2 => self.next() >> (64 - 4) << (fraction_bits - 4),
                _ => self.next() & ((1 << fraction_bits) - 1),
            };
            (self.next() & 1) << (exponent_bits + fraction_bits)
                | exponent << fraction_bits
                | fraction
        }
    }

    const NEAREST: Mode =
        Mode { rounding: crate::Rounding::Nearest, flush: false, enabled: Flags(0) };

    #[test]
    fn singles_are_what_the_exact_way_gives_where_there_is_a_quick_one() {
        let (mut random, mut quick) = (Random(7), [0; 3]);
        for _ in 0..4_000_000 {
            let a = random.bits(8, 23, 127) as u32;
            // Sums that cancel out need operands of the same size.
            let b = if random.next() % 4 == 0 {
                a ^ 1 << 31 ^ (random.next() as u32 & 0xFFF)
            } else {
                random.bits(8, 23, 127) as u32
            };
            let exact = |o: Outcome<u64>| Outcome { bits: o.bits as u32, flags: o.flags };
            if let Some(outcome) = add_s(a, b) {
                quick[0] += 1;
                assert_eq!(
                    outcome,
                    exact(arithmetic::add::<Single>(a.into(), b.into(), NEAREST)),
                    "add {a:08x} {b:08x}"
                );
            }
            if let Some(outcome) = add_s(a, b ^ 1 << 31) {
                quick[1] += 1;
                assert_eq!(
                    outcome,
                    exact(arithmetic::sub::<Single>(a.into(), b.into(), NEAREST)),
                    "sub {a:08x} {b:08x}"
                );
            }
            if let Some(outcome) = mul_s(a, b) {
                quick[2] += 1;
                assert_eq!(
                    outcome,
                    exact(arithmetic::mul::<Single>(a.into(), b.into(), NEAREST)),
                    "mul {a:08x} {b:08x}"
                );
            }
        }
        // Most of them were quick, so that the comparisons mean something.
        assert!(quick.iter().all(|&count| count > 1_000_000), "{quick:?}");
    }

    #[test]
    fn doubles_are_what_the_exact_way_gives_where_there_is_a_quick_one() {
        let (mut random, mut quick) = (Random(8), [0; 3]);
        for _ in 0..4_000_000 {
            let a = random.bits(11, 52, 1023);
            let b = if random.next() % 4 == 0 {
                a ^ 1 << 63 ^ (random.next() & 0xFFFF_FFFF)
            } else {
                random.bits(11, 52, 1023)
            };
            if let Some(outcome) = add_d(a, b) {
                quick[0] += 1;
                assert_eq!(
                    outcome,
                    arithmetic::add::<Double>(a, b, NEAREST),
                    "add {a:016x} {b:016x}"
                );
            }
            if let Some(outcome) = add_d(a, b ^ 1 << 63) {
                quick[1] += 1;
                assert_eq!(
                    outcome,
                    arithmetic::sub::<Double>(a, b, NEAREST),
                    "sub {a:016x} {b:016x}"
                );
            }
            if let Some(outcome) = mul_d(a, b) {
                quick[2] += 1;
                assert_eq!(
                    outcome,
                    arithmetic::mul::<Double>(a, b, NEAREST),
                    "mul {a:016x} {b:016x}"
                );
            }
        }
        assert!(quick.iter().all(|&count| count > 1_000_000), "{quick:?}");
    }
}
