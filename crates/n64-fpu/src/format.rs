//! The two floating point formats, what kind of value some bits are, and how a result is rounded into them.

use crate::{Flags, Mode, Outcome, Rounding};

/// A floating point format. Its values are in the low bits of a `u64`.
pub(crate) trait Format {
    /// The bits of the fraction.
    const FRACTION_BITS: u32;
    /// The bits of the exponent.
    const EXPONENT_BITS: u32;

    /// The sign.
    const SIGN: u64 = 1 << (Self::FRACTION_BITS + Self::EXPONENT_BITS);
    /// The fraction's bits.
    const FRACTION: u64 = (1 << Self::FRACTION_BITS) - 1;
    /// What is added to an exponent in the format. It is also the largest exponent (Emax).
    const BIAS: i32 = (1 << (Self::EXPONENT_BITS - 1)) - 1;
    /// The smallest exponent of a normal number (Emin).
    const EMIN: i32 = 1 - Self::BIAS;
    /// Infinity. These are also the exponent's bits.
    const INFINITY: u64 = ((1 << Self::EXPONENT_BITS) - 1) << Self::FRACTION_BITS;
    /// The smallest normal number.
    const MIN_NORMAL: u64 = 1 << Self::FRACTION_BITS;
    /// The largest finite number.
    const MAX_FINITE: u64 = Self::INFINITY - 1;
    /// The highest bit of the fraction. **A NaN that has it is a signalling one** (NEC's manual, 7.3),
    /// which is the other way round than in IEEE 754-2008.
    const SIGNALING: u64 = 1 << (Self::FRACTION_BITS - 1);
    /// The NaN that an invalid operation gives: quiet, with every other fraction bit set, and positive.
    ///
    /// **A guess.** NEC's manual only says that it is a quiet one (table 8-1), so the bit above is clear and
    /// another one is set. `docs/hw/fpu.md` says where this value is from.
    const DEFAULT_NAN: u64 = Self::INFINITY | (Self::SIGNALING - 1);
}

/// The format S.
pub(crate) struct Single;

impl Format for Single {
    const FRACTION_BITS: u32 = 23;
    const EXPONENT_BITS: u32 = 8;
}

/// The format D.
pub(crate) struct Double;

impl Format for Double {
    const FRACTION_BITS: u32 = 52;
    const EXPONENT_BITS: u32 = 11;
}

/// The kinds of values (NEC's manual, table 7-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Zero,
    Denormal,
    Normal,
    Infinite,
    QuietNan,
    SignalingNan,
}

/// What kind of value these bits are.
pub(crate) fn kind<F: Format>(bits: u64) -> Kind {
    let fraction = bits & F::FRACTION;
    match bits & F::INFINITY {
        0 if fraction == 0 => Kind::Zero,
        0 => Kind::Denormal,
        exponent if exponent != F::INFINITY => Kind::Normal,
        _ if fraction == 0 => Kind::Infinite,
        _ if fraction & F::SIGNALING != 0 => Kind::SignalingNan,
        _ => Kind::QuietNan,
    }
}

/// Whether these bits are a normal number. It is what nearly all operands are.
#[inline(always)]
pub(crate) fn is_normal<F: Format>(bits: u64) -> bool {
    (bits & F::INFINITY).wrapping_sub(F::MIN_NORMAL) < F::INFINITY - F::MIN_NORMAL
}

/// A number that is not zero: `significand * 2^(exponent - 63)`, with the significand's highest bit set.
///
/// Its lowest bit can also stand for everything below it. That changes no rounding, as both formats
/// drop more bits than that one.
#[derive(Clone, Copy)]
pub(crate) struct Number {
    pub negative: bool,
    pub exponent: i32,
    pub significand: u64,
}

impl Number {
    /// The number in these bits, which are those of a normal one.
    #[inline(always)]
    pub fn from_normal<F: Format>(bits: u64) -> Self {
        let biased = (bits & F::INFINITY) >> F::FRACTION_BITS;
        Self {
            negative: bits & F::SIGN != 0,
            exponent: biased as i32 - F::BIAS,
            significand: ((bits & F::FRACTION) | F::MIN_NORMAL) << (63 - F::FRACTION_BITS),
        }
    }

    /// Rounds it into a format, and raises what the size of the result asks for.
    #[inline(always)]
    pub fn round<F: Format>(self, mode: Mode) -> Outcome<u64> {
        let dropped = 63 - F::FRACTION_BITS;
        let rest = self.significand & ((1 << dropped) - 1);
        let mut kept = self.significand >> dropped;
        let mut exponent = self.exponent;
        if rounds_up(mode.rounding, self.negative, kept & 1 != 0, rest, 1 << (dropped - 1)) {
            kept += 1;
            if kept > F::FRACTION | F::MIN_NORMAL {
                kept >>= 1;
                exponent += 1;
            }
        }
        let sign = sign::<F>(self.negative);
        // The exponent is compared after rounding, as if it had no limits: 8.2.5 for an overflow, and 8.2.6
        // for an underflow ("The MIPS architecture detects an underflow after rounding").
        if exponent > F::BIAS {
            return overflow::<F>(self.negative, mode.rounding);
        }
        if exponent < F::EMIN {
            return underflow::<F>(self.negative, mode);
        }
        let biased = (exponent + F::BIAS) as u64;
        Outcome {
            bits: sign | (biased << F::FRACTION_BITS) | (kept & F::FRACTION),
            flags: if rest != 0 { Flags::INEXACT } else { Flags::default() },
        }
    }
}

/// Whether a magnitude becomes the next larger one, with `rest` dropped from below it.
/// `half` is a `rest` that is right in the middle (NEC's manual, table 7-3).
#[inline(always)]
pub(crate) fn rounds_up(
    rounding: Rounding,
    negative: bool,
    odd: bool,
    rest: u64,
    half: u64,
) -> bool {
    match rounding {
        Rounding::Nearest => rest > half || (rest == half && odd),
        Rounding::Zero => false,
        Rounding::Up => rest != 0 && !negative,
        Rounding::Down => rest != 0 && negative,
    }
}

/// The result when the rounded one is too large (table 8-1). It always raises both flags
/// (table 8-2, note 1).
#[cold]
fn overflow<F: Format>(negative: bool, rounding: Rounding) -> Outcome<u64> {
    let infinite = match rounding {
        Rounding::Nearest => true,
        Rounding::Zero => false,
        Rounding::Up => !negative,
        Rounding::Down => negative,
    };
    let magnitude = if infinite { F::INFINITY } else { F::MAX_FINITE };
    Outcome { bits: sign::<F>(negative) | magnitude, flags: Flags::OVERFLOW | Flags::INEXACT }
}

/// The result when the rounded one is not zero and below the smallest normal number.
///
/// With FS set and neither the underflow nor the inexact exception enabled, it is flushed, and raises
/// both. Otherwise the processor leaves it to software (8.2.6, and note 2 of table 8-2, which
/// stands at another row). 7.2.4 and 8.2.2 say "illegal" where these say "inexact".
///
/// **A result that a denormal number could hold exactly is no exception to this.** 7.2.4 and 8.2.7 speak of any
/// denormal result.
#[cold]
fn underflow<F: Format>(negative: bool, mode: Mode) -> Outcome<u64> {
    if !mode.flush || mode.enabled.intersects(Flags::UNDERFLOW | Flags::INEXACT) {
        return crate::unimplemented(0);
    }
    // Table 7-2.
    let away = match mode.rounding {
        Rounding::Nearest | Rounding::Zero => false,
        Rounding::Up => !negative,
        Rounding::Down => negative,
    };
    let magnitude = if away { F::MIN_NORMAL } else { 0 };
    Outcome { bits: sign::<F>(negative) | magnitude, flags: Flags::UNDERFLOW | Flags::INEXACT }
}

/// The sign bit of a negative value, or nothing.
#[inline(always)]
pub(crate) fn sign<F: Format>(negative: bool) -> u64 {
    if negative { F::SIGN } else { 0 }
}

/// A result that raises nothing.
#[inline(always)]
pub(crate) fn exact<T>(bits: T) -> Outcome<T> {
    Outcome { bits, flags: Flags::default() }
}

/// The result of an operation that has none.
pub(crate) fn invalid<F: Format>() -> Outcome<u64> {
    Outcome { bits: F::DEFAULT_NAN, flags: Flags::INVALID }
}

/// What the operands raise by themselves, in arithmetic and in conversions to a floating point format.
///
/// A denormal number or a quiet NaN is left to software, and a signalling NaN is invalid (table 8-2, 8.2.3
/// and 8.2.7).
///
/// **With one of each, it is left to software.** No page says so directly. It follows from B.1.5: when
/// an operation is left to software, no other cause bit is set.
pub(crate) fn source_exception<F: Format>(kinds: &[Kind]) -> Option<Outcome<u64>> {
    if kinds.iter().any(|kind| matches!(kind, Kind::Denormal | Kind::QuietNan)) {
        return Some(crate::unimplemented(0));
    }
    kinds.contains(&Kind::SignalingNan).then(invalid::<F>)
}
