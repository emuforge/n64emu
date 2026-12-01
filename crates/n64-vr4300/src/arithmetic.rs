//! The arithmetic of floating point instructions, as `n64-fpu` has it.
//!
//! **This is a stand-in, until `n64-fpu` can be used.** Then all of this file but its first line is replaced with
//! `pub use n64_fpu::*;`, as the functions have the same names and types. It only knows the rounding
//! mode "nearest", and raises nothing but "division by zero", "invalid" for signaling NaNs, and "unimplemented" for quiet NaNs, denormal
//! numbers and what is too large for an integer. **No game may be judged by it.**

pub use n64_fpu::{Flags, Mode, Outcome, Rounding};

const fn ok<T>(bits: T) -> Outcome<T> {
    Outcome { bits, flags: Flags(0) }
}

const fn raised<T>(bits: T, flags: Flags) -> Outcome<T> {
    Outcome { bits, flags }
}

/// What an instruction gives that the unit does not have.
pub const fn unimplemented<T: Copy>(unused: T) -> Outcome<T> {
    raised(unused, Flags::UNIMPLEMENTED)
}

/// Whether the instruction takes an exception.
pub const fn traps<T>(outcome: &Outcome<T>, enabled: Flags) -> bool {
    outcome.flags.0 & (enabled.0 | Flags::UNIMPLEMENTED.0) != 0
}

macro_rules! format {
    ($float:ty, $bits:ty,
     $add:ident $sub:ident $mul:ident $div:ident $sqrt:ident $abs:ident $neg:ident $compare:ident $word:ident $long:ident) => {
        pub fn $add(fs: $bits, ft: $bits, _: Mode) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into(), ft.into()], || {
                ok((<$float>::from_bits(fs) + <$float>::from_bits(ft)).to_bits())
            })
        }
        pub fn $sub(fs: $bits, ft: $bits, _: Mode) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into(), ft.into()], || {
                ok((<$float>::from_bits(fs) - <$float>::from_bits(ft)).to_bits())
            })
        }
        pub fn $mul(fs: $bits, ft: $bits, _: Mode) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into(), ft.into()], || {
                ok((<$float>::from_bits(fs) * <$float>::from_bits(ft)).to_bits())
            })
        }
        pub fn $div(fs: $bits, ft: $bits, _: Mode) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into(), ft.into()], || {
                let (a, b) = (<$float>::from_bits(fs), <$float>::from_bits(ft));
                let flags = if b == 0.0 && a != 0.0 { Flags::DIVISION } else { Flags(0) };
                raised((a / b).to_bits(), flags)
            })
        }
        pub fn $sqrt(fs: $bits, _: Mode) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into()], || ok(<$float>::from_bits(fs).sqrt().to_bits()))
        }
        pub fn $abs(fs: $bits) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into()], || ok(fs & (<$bits>::MAX >> 1)))
        }
        pub fn $neg(fs: $bits) -> Outcome<$bits> {
            compute::<$bits>(&[fs.into()], || ok(fs ^ !(<$bits>::MAX >> 1)))
        }
        pub fn $compare(fs: $bits, ft: $bits, condition: u32) -> Outcome<bool> {
            let (a, b) = (<$float>::from_bits(fs), <$float>::from_bits(ft));
            let true_ = match a.partial_cmp(&b) {
                Some(core::cmp::Ordering::Less) => condition & 4 != 0,
                Some(core::cmp::Ordering::Equal) => condition & 2 != 0,
                Some(core::cmp::Ordering::Greater) => false,
                None => condition & 1 != 0,
            };
            let invalid = condition & 8 != 0 && a.partial_cmp(&b).is_none();
            raised(true_, if invalid { Flags::INVALID } else { Flags(0) })
        }
        pub fn $word(fs: $bits, rounding: Rounding) -> Outcome<u32> {
            let value = f64::from(<$float>::from_bits(fs));
            if value.is_nan() || value.abs() >= 2_147_483_647.0 {
                return unimplemented(0);
            }
            ok(round(value, rounding) as i32 as u32)
        }
        pub fn $long(fs: $bits, rounding: Rounding) -> Outcome<u64> {
            let value = f64::from(<$float>::from_bits(fs));
            if value.is_nan() || value.abs() >= 9_007_199_254_740_992.0 {
                return unimplemented(0);
            }
            ok(round(value, rounding) as i64 as u64)
        }
    };
}

/// What has bits that can be a floating point number's.
trait Bits: Copy + Into<u64> {
    const ZERO: Self;
    const QUIET: Self;
    fn kind(bits: u64) -> crate::timing::Operand;
    fn is_signaling(bits: u64) -> bool;
}

impl Bits for u32 {
    const ZERO: Self = 0;
    const QUIET: Self = 0x7FBF_FFFF;
    fn kind(bits: u64) -> crate::timing::Operand {
        crate::timing::Operand::single(bits as u32)
    }
    fn is_signaling(bits: u64) -> bool {
        bits & 0x7FC0_0000 == 0x7FC0_0000
    }
}

impl Bits for u64 {
    const ZERO: Self = 0;
    const QUIET: Self = 0x7FF7_FFFF_FFFF_FFFF;
    fn kind(bits: u64) -> crate::timing::Operand {
        crate::timing::Operand::double(bits)
    }
    fn is_signaling(bits: u64) -> bool {
        bits & 0x7FF8_0000_0000_0000 == 0x7FF8_0000_0000_0000
    }
}

fn compute<T: Bits>(operands: &[u64], result: impl FnOnce() -> Outcome<T>) -> Outcome<T> {
    let is_signaling = |&bits: &u64| T::is_signaling(bits);
    if operands.iter().any(is_signaling) {
        return raised(T::QUIET, Flags::INVALID);
    }
    if operands.iter().any(|&bits| T::kind(bits) == crate::timing::Operand::Exception) {
        return unimplemented(T::ZERO);
    }
    let outcome = result();
    let bits: u64 = outcome.bits.into();
    match T::kind(bits) {
        crate::timing::Operand::Exception if T::is_signaling(bits) => {
            raised(T::QUIET, Flags::INVALID)
        }
        crate::timing::Operand::Exception => unimplemented(T::ZERO),
        _ => outcome,
    }
}

fn round(value: f64, rounding: Rounding) -> f64 {
    match rounding {
        Rounding::Nearest => value.round_ties_even(),
        Rounding::Zero => value.trunc(),
        Rounding::Up => value.ceil(),
        Rounding::Down => value.floor(),
    }
}

format!(f32, u32, add_s sub_s mul_s div_s sqrt_s abs_s neg_s compare_s cvt_w_s cvt_l_s);
format!(f64, u64, add_d sub_d mul_d div_d sqrt_d abs_d neg_d compare_d cvt_w_d cvt_l_d);

pub fn cvt_s_d(fs: u64, _: Mode) -> Outcome<u32> {
    match compute::<u64>(&[fs], || ok(fs)) {
        Outcome { bits, flags: Flags(0) } => {
            let bits = (f64::from_bits(bits) as f32).to_bits();
            compute::<u32>(&[], || ok(bits))
        }
        Outcome { flags, .. } => raised(u32::QUIET, flags),
    }
}

pub fn cvt_d_s(fs: u32) -> Outcome<u64> {
    match compute::<u32>(&[fs.into()], || ok(fs)) {
        Outcome { bits, flags: Flags(0) } => ok(f64::from(f32::from_bits(bits)).to_bits()),
        Outcome { flags, .. } => raised(u64::QUIET, flags),
    }
}

pub const fn cvt_s_w(fs: u32, _: Rounding) -> Outcome<u32> {
    ok((fs as i32 as f32).to_bits())
}

pub const fn cvt_d_w(fs: u32) -> Outcome<u64> {
    ok((fs as i32 as f64).to_bits())
}

pub const fn cvt_s_l(fs: u64, _: Rounding) -> Outcome<u32> {
    if crate::timing::is_trivial_long(fs) && fs != 0 {
        return unimplemented(0);
    }
    ok((fs as i64 as f32).to_bits())
}

pub const fn cvt_d_l(fs: u64, _: Rounding) -> Outcome<u64> {
    if crate::timing::is_trivial_long(fs) && fs != 0 {
        return unimplemented(0);
    }
    ok((fs as i64 as f64).to_bits())
}
