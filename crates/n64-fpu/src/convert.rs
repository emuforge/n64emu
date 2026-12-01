//! The conversions between the two floating point formats and the two sizes of integers.

use crate::format::{Format, Kind, Number, exact, kind, rounds_up, sign, source_exception};
use crate::{Flags, Mode, Outcome, Rounding};

/// The results that CVT.W and its relatives can have.
pub(crate) const WORD: core::ops::RangeInclusive<i64> = i32::MIN as i64..=i32::MAX as i64;

/// The results that CVT.L and its relatives can have: bits 63 to 53 are all the same.
///
/// The instructions' pages say that the conversion is left to software "if any of bits 53 to 62 of the
/// result" is 1. Each negative result would have them. The other direction has the same
/// sentence about bits 55 to 62, and 7.5.2 and B.3.3 say what that means: "bits 63:55 of the 64-bit
/// integer must be all zeroes or ones". **That it means the same here is a guess.** It
/// decides only what -2^53 does.
pub(crate) const LONG: core::ops::RangeInclusive<i64> = -(1 << 53)..=(1 << 53) - 1;

/// Converts a floating point number to the other floating point format.
///
/// **An infinity gives an infinity, and a signalling NaN is invalid. Both are guesses.** 8.2.7, appendix D and the pages of
/// CVT.S.fmt and CVT.D.fmt list them among what is left to software. But table 8-2, with all causes
/// that the unit finds, has no infinite operand, and 8.2.3 has a signalling NaN in a "convert to
/// floating-point" as invalid. Here that list is read as one for conversions to integers, where the
/// first thing on it (an overflow) can only happen.
pub(crate) fn convert<From: Format, To: Format>(bits: u64, mode: Mode) -> Outcome<u64> {
    let kind = kind::<From>(bits);
    if let Some(outcome) = source_exception::<To>(&[kind]) {
        return outcome;
    }
    let sign = sign::<To>(bits & From::SIGN != 0);
    match kind {
        Kind::Zero => exact(sign),
        Kind::Infinite => exact(sign | To::INFINITY),
        _ => Number::from_normal::<From>(bits).round::<To>(mode),
    }
}

/// Converts a floating point number to an integer. What is outside of `range` after rounding is left to
/// software, and so is each NaN, infinity and denormal number (table 8-2, and 8.2.7 with its restrictions).
///
/// The instructions' pages also say that these are invalid and give the largest integer. Table 8-2 says that
/// this is only IEEE 754's way, so the restrictions on the same pages win.
#[inline(always)]
pub(crate) fn to_integer<F: Format>(
    bits: u64,
    rounding: Rounding,
    range: core::ops::RangeInclusive<i64>,
) -> Outcome<u64> {
    match kind::<F>(bits) {
        Kind::Zero => return exact(0),
        Kind::Normal => {}
        _ => return crate::unimplemented(0),
    }
    let Number { negative, exponent, significand } = Number::from_normal::<F>(bits);
    // In no range, and it would not fit below.
    if exponent >= 62 {
        return crate::unimplemented(0);
    }
    // The integer, and what is below it. A number below 1/4 only has to be something below 1/2.
    let (integer, rest) = if exponent >= 0 {
        (significand >> (63 - exponent), significand << (exponent + 1))
    } else if exponent == -1 {
        (0, significand)
    } else {
        (0, 1)
    };
    let up = rounds_up(rounding, negative, integer & 1 != 0, rest, 1 << 63);
    let magnitude = (integer + u64::from(up)) as i64;
    let value = if negative { -magnitude } else { magnitude };
    if !range.contains(&value) {
        return crate::unimplemented(0);
    }
    Outcome { bits: value as u64, flags: if rest != 0 { Flags::INEXACT } else { Flags::default() } }
}

/// Converts a 32-bit integer to a floating point number.
#[inline(always)]
pub(crate) fn from_word<F: Format>(word: u32, rounding: Rounding) -> Outcome<u64> {
    from_integer::<F>(i64::from(word as i32), rounding)
}

/// Converts a 64-bit integer to a floating point number. It is left to software unless its bits 63 to 55 are
/// all the same (7.5.2 and B.3.3).
#[inline(always)]
pub(crate) fn from_long<F: Format>(long: u64, rounding: Rounding) -> Outcome<u64> {
    let value = long as i64;
    if !matches!(value >> 55, 0 | -1) {
        return crate::unimplemented(0);
    }
    from_integer::<F>(value, rounding)
}

/// Converts an integer to a floating point number. Both formats hold numbers of this size, so FS and the
/// enabled exceptions change nothing.
#[inline(always)]
fn from_integer<F: Format>(value: i64, rounding: Rounding) -> Outcome<u64> {
    if value == 0 {
        return exact(0);
    }
    let magnitude = value.unsigned_abs();
    let zeros = magnitude.leading_zeros();
    Number { negative: value < 0, exponent: 63 - zeros as i32, significand: magnitude << zeros }
        .round::<F>(Mode { rounding, ..Mode::default() })
}
