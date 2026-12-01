//! The operations with a result in the format of their operands.
//!
//! NEC's manual says that a result is the infinitely precise one, rounded (17.1). So each function finds the
//! exact significand, with everything below its lowest bit put into that bit, and rounds once.
//! What zeros and infinities give is IEEE 754's, as the manual only names the invalid cases (8.2.3) and the
//! division by zero (8.2.4).

use crate::format::{
    Format, Kind, Number, exact, invalid, is_normal, kind, sign, source_exception,
};
use crate::{Flags, Mode, Outcome, Rounding};

/// `a + b`.
#[inline(always)]
pub(crate) fn add<F: Format>(a: u64, b: u64, mode: Mode) -> Outcome<u64> {
    if !(is_normal::<F>(a) && is_normal::<F>(b)) {
        return add_special::<F>(a, b, mode);
    }
    // A larger magnitude has larger bits.
    let (a, b) = if a & !F::SIGN >= b & !F::SIGN { (a, b) } else { (b, a) };
    let large = Number::from_normal::<F>(a);
    let small = Number::from_normal::<F>(b);
    // One bit is left free at the top, for a carry. At least ten are free at the bottom. So the smaller number
    // only loses bits when it is far below the larger one. Then their difference moves up by two bits at
    // most, and the lowest bit, which stands for what was lost, stays below the bit that decides a tie.
    let top = large.significand >> 1;
    let low = shift_right(small.significand >> 1, large.exponent - small.exponent);
    let sum = if large.negative == small.negative { top + low } else { top - low };
    if sum == 0 {
        return exact(cancelled::<F>(mode.rounding));
    }
    let zeros = sum.leading_zeros();
    Number {
        negative: large.negative,
        exponent: large.exponent + 1 - zeros as i32,
        significand: sum << zeros,
    }
    .round::<F>(mode)
}

/// `a + b`, where one of them is no normal number.
#[cold]
fn add_special<F: Format>(a: u64, b: u64, mode: Mode) -> Outcome<u64> {
    let kinds = [kind::<F>(a), kind::<F>(b)];
    if let Some(outcome) = source_exception::<F>(&kinds) {
        return outcome;
    }
    let same_sign = (a ^ b) & F::SIGN == 0;
    match kinds {
        [Kind::Infinite, Kind::Infinite] if !same_sign => invalid::<F>(),
        [Kind::Zero, Kind::Zero] if !same_sign => exact(cancelled::<F>(mode.rounding)),
        [Kind::Infinite, _] | [_, Kind::Zero] => exact(a),
        _ => exact(b),
    }
}

/// The zero that is left when two numbers cancel out: a negative one only when rounding down (IEEE 754).
fn cancelled<F: Format>(rounding: Rounding) -> u64 {
    sign::<F>(rounding == Rounding::Down)
}

/// Shifts to the right, and puts everything that is shifted out into the lowest bit.
#[inline(always)]
fn shift_right(value: u64, by: i32) -> u64 {
    if by == 0 {
        value
    } else if by < 63 {
        (value >> by) | u64::from(value << (64 - by) != 0)
    } else {
        u64::from(value != 0)
    }
}

/// `a - b`.
#[inline(always)]
pub(crate) fn sub<F: Format>(a: u64, b: u64, mode: Mode) -> Outcome<u64> {
    add::<F>(a, b ^ F::SIGN, mode)
}

/// `a * b`.
#[inline(always)]
pub(crate) fn mul<F: Format>(a: u64, b: u64, mode: Mode) -> Outcome<u64> {
    if !(is_normal::<F>(a) && is_normal::<F>(b)) {
        return mul_special::<F>(a, b);
    }
    let (a, b) = (Number::from_normal::<F>(a), Number::from_normal::<F>(b));
    let product = u128::from(a.significand) * u128::from(b.significand);
    let high = (product >> 64) as u64;
    let zeros = high.leading_zeros(); // 0 or 1
    Number {
        negative: a.negative != b.negative,
        exponent: a.exponent + b.exponent + 1 - zeros as i32,
        // The lowest bit stands for the product's whole low half, also when the shift would have
        // brought up the highest bit of it.
        significand: (high << zeros) | u64::from(product as u64 != 0),
    }
    .round::<F>(mode)
}

/// `a * b`, where one of them is no normal number.
#[cold]
fn mul_special<F: Format>(a: u64, b: u64) -> Outcome<u64> {
    let kinds = [kind::<F>(a), kind::<F>(b)];
    if let Some(outcome) = source_exception::<F>(&kinds) {
        return outcome;
    }
    let sign = (a ^ b) & F::SIGN;
    match kinds {
        [Kind::Infinite, Kind::Zero] | [Kind::Zero, Kind::Infinite] => invalid::<F>(),
        [Kind::Infinite, _] | [_, Kind::Infinite] => exact(sign | F::INFINITY),
        _ => exact(sign),
    }
}

/// `a / b`.
#[inline(always)]
pub(crate) fn div<F: Format>(a: u64, b: u64, mode: Mode) -> Outcome<u64> {
    if !(is_normal::<F>(a) && is_normal::<F>(b)) {
        return div_special::<F>(a, b);
    }
    let (a, b) = (Number::from_normal::<F>(a), Number::from_normal::<F>(b));
    // The quotient of the significands is between 1/2 and 2, so this one has 63 or 64 bits.
    let dividend = u128::from(a.significand) << 63;
    let divisor = u128::from(b.significand);
    let quotient = (dividend / divisor) as u64;
    let exact = u128::from(quotient) * divisor == dividend;
    let zeros = quotient.leading_zeros(); // 0 or 1
    Number {
        negative: a.negative != b.negative,
        exponent: a.exponent - b.exponent - zeros as i32,
        significand: (quotient << zeros) | u64::from(!exact),
    }
    .round::<F>(mode)
}

/// `a / b`, where one of them is no normal number.
#[cold]
fn div_special<F: Format>(a: u64, b: u64) -> Outcome<u64> {
    let kinds = [kind::<F>(a), kind::<F>(b)];
    if let Some(outcome) = source_exception::<F>(&kinds) {
        return outcome;
    }
    let sign = (a ^ b) & F::SIGN;
    match kinds {
        [Kind::Infinite, Kind::Infinite] | [Kind::Zero, Kind::Zero] => invalid::<F>(),
        // Only a finite number that is not zero raises it (8.2.4).
        [Kind::Normal, Kind::Zero] => Outcome { bits: sign | F::INFINITY, flags: Flags::DIVISION },
        [Kind::Infinite, _] => exact(sign | F::INFINITY),
        _ => exact(sign),
    }
}

/// The square root of `a`.
pub(crate) fn sqrt<F: Format>(a: u64, mode: Mode) -> Outcome<u64> {
    let kind = kind::<F>(a);
    if let Some(outcome) = source_exception::<F>(&[kind]) {
        return outcome;
    }
    if kind == Kind::Zero {
        return exact(a); // -0 gives -0 (the page of SQRT.fmt).
    }
    if a & F::SIGN != 0 {
        return invalid::<F>(); // Minus infinity is less than zero too (8.2.3).
    }
    if kind == Kind::Infinite {
        return exact(a);
    }
    let number = Number::from_normal::<F>(a);
    // With an even exponent below it, the significand is 1 to 4 times 2^126, and its root 1 to 2 times 2^63.
    let odd = number.exponent & 1;
    let square = u128::from(number.significand) << (63 + odd);
    let root = square.isqrt();
    Number {
        negative: false,
        exponent: (number.exponent - odd) >> 1,
        significand: root as u64 | u64::from(root * root != square),
    }
    .round::<F>(mode)
}

/// What an operation gives that only changes the sign: `changed`, if `a` raises nothing.
#[inline(always)]
pub(crate) fn change_sign<F: Format>(a: u64, changed: u64) -> Outcome<u64> {
    match source_exception::<F>(&[kind::<F>(a)]) {
        Some(outcome) => outcome,
        None => exact(changed),
    }
}

/// Compares `a` with `b`. The condition's bits say when the result is true: 0 if they cannot be compared,
/// 1 if they are equal, and 2 if `a` is less. With bit 3, values that cannot be compared are
/// invalid (the page of C.cond.fmt, and table 17-2).
///
/// Denormal numbers and quiet NaNs are compared, and not left to software (8.2.7).
///
/// **A signalling NaN is invalid with each condition.** 8.2.3, table 8-2 and IEEE 754 say so. The page of
/// C.cond.fmt and table 17-2 have only bit 3.
#[inline(always)]
pub(crate) fn compare<F: Format>(a: u64, b: u64, condition: u32) -> Outcome<bool> {
    let (size_a, size_b) = (a & !F::SIGN, b & !F::SIGN);
    if size_a > F::INFINITY || size_b > F::INFINITY {
        let signaling = kind::<F>(a) == Kind::SignalingNan || kind::<F>(b) == Kind::SignalingNan;
        return Outcome {
            bits: condition & 1 != 0,
            flags: if signaling || condition & 8 != 0 { Flags::INVALID } else { Flags::default() },
        };
    }
    // As signed numbers, values are in order, and both zeros are the same.
    let signed = |bits: u64, size: u64| {
        if bits & F::SIGN != 0 { -(size as i64) } else { size as i64 }
    };
    let (a, b) = (signed(a, size_a), signed(b, size_b));
    exact((condition & 4 != 0 && a < b) || (condition & 2 != 0 && a == b))
}
