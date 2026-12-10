//! The arithmetic of the VR4300's floating point unit (COP1): what an operation gives for its operands,
//! its rounding mode and its flush bit, and which exceptions it raises.
//!
//! **It has no state and no time.** The registers, the control register, traps and cycles are
//! `n64-vr4300`'s. It never uses the host's floating point unit for a result unless a test shows that
//! the bits and the flags are the same, as rounding modes and NaNs differ between machines.
//!
//! # How it is used
//!
//! There is a function for each instruction and format, such as [`add_s`] and [`cvt_l_d`]. Operands and
//! results are the registers' bits: `u32` for S and W, and `u64` for D and L. A function has a [`Mode`],
//! a [`Rounding`] or neither, whichever its result depends on.
//!
//! - [`Outcome::flags`] is what the instruction leaves in the Cause field. The processor does not add to it.
//! - When [`Outcome::traps`] is true, the instruction writes no result, and the Flag field stays as it was.
//!   Otherwise the result is written, and `flags` is or-ed into the Flag field.
//! - ROUND, TRUNC, CEIL and FLOOR are the `cvt_w_` and `cvt_l_` functions with [`Rounding::Nearest`],
//!   [`Rounding::Zero`], [`Rounding::Up`] and [`Rounding::Down`]. CVT.W and CVT.L have the control
//!   register's.
//! - MOV.S and MOV.D have no function. They copy the bits, raise nothing, and leave the Cause and Flag
//!   fields as they were (NEC's manual, 7.2.4, "Cause, Flag, and Enable Fields").
//! - An instruction with a format that it does not have (such as CVT.S.S) gives [`unimplemented()`].
#![forbid(unsafe_code)]

mod arithmetic;
mod convert;
mod format;

use format::{Double, Format, Single};

/// How a result is rounded, as the control register's RM field has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rounding {
    /// To the nearest value, and to the even one of two.
    #[default]
    Nearest,
    /// Towards zero.
    Zero,
    /// Towards plus infinity.
    Up,
    /// Towards minus infinity.
    Down,
}

impl Rounding {
    /// The mode for the control register's RM field (its lowest two bits). The other bits are ignored.
    #[must_use]
    pub const fn from_rm(rm: u32) -> Self {
        match rm & 3 {
            0 => Self::Nearest,
            1 => Self::Zero,
            2 => Self::Up,
            _ => Self::Down,
        }
    }
}

/// What an operation depends on, besides its operands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mode {
    /// The rounding mode.
    pub rounding: Rounding,
    /// The control register's FS bit.
    pub flush: bool,
    /// Which of [`Flags`] trap. It is here as it can change what happens with a denormal result.
    pub enabled: Flags,
}

/// The exceptions, with the bits in the order of the control register's fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags(pub u8);

impl Flags {
    /// The result is not exact.
    pub const INEXACT: Self = Self(1);
    /// The result is too small.
    pub const UNDERFLOW: Self = Self(2);
    /// The result is too large.
    pub const OVERFLOW: Self = Self(4);
    /// A number was divided by zero.
    pub const DIVISION: Self = Self(8);
    /// The operation has no result.
    pub const INVALID: Self = Self(16);
    /// The processor leaves the operation to software. It cannot be turned off.
    pub const UNIMPLEMENTED: Self = Self(32);

    /// Whether any of `other` is here too.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl core::ops::BitOr for Flags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A result's bits, and what the operation raised. The bits mean nothing when it traps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome<T> {
    /// The result's bits.
    pub bits: T,
    /// What was raised.
    pub flags: Flags,
}

impl<T> Outcome<T> {
    /// Whether the instruction takes a floating point exception, with these exceptions enabled:
    /// something that it raised is enabled, or it is [`Flags::UNIMPLEMENTED`], which always traps.
    #[must_use]
    pub const fn traps(&self, enabled: Flags) -> bool {
        self.flags.0 & (enabled.0 | Flags::UNIMPLEMENTED.0) != 0
    }
}

/// What an instruction gives that the unit does not have, such as one with a format that does not exist.
#[must_use]
pub const fn unimplemented<T: Copy>(unused: T) -> Outcome<T> {
    Outcome { bits: unused, flags: Flags::UNIMPLEMENTED }
}

/// Whether `bits` is a finite single strictly larger in magnitude than `f32::MIN_POSITIVE`
/// (so a subnormal result could not have rounded up into it).
#[inline(always)]
const fn is_strictly_normal_s(bits: u32) -> bool {
    (bits & 0x7FFF_FFFF).wrapping_sub(0x0080_0001) < (0x7F80_0000 - 0x0080_0001)
}

/// Whether `bits` is `+0.0` or `-0.0` in format S.
#[inline(always)]
const fn is_zero_s(bits: u32) -> bool {
    bits & 0x7FFF_FFFF == 0
}

/// Whether `bits` is `+0.0` or `-0.0` in format D.
#[inline(always)]
const fn is_zero_d(bits: u64) -> bool {
    bits & !Double::SIGN == 0
}

/// Whether `bits` is a normal single or `±0.0` (so it raises no source exception).
#[inline(always)]
const fn is_normal_or_zero_s(bits: u32) -> bool {
    let exp = bits & 0x7F80_0000;
    is_zero_s(bits) || (exp != 0 && exp != 0x7F80_0000)
}

/// Whether `bits` is a normal double or `±0.0` (so it raises no source exception).
#[inline(always)]
const fn is_normal_or_zero_d(bits: u64) -> bool {
    let exp = bits & 0x7FF0_0000_0000_0000;
    is_zero_d(bits) || (exp != 0 && exp != 0x7FF0_0000_0000_0000)
}

/// ADD.S: `fs + ft`.
#[inline]
#[must_use]
pub fn add_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    if mode.rounding == Rounding::Nearest
        && format::is_normal::<Single>(u64::from(fs))
        && format::is_normal::<Single>(u64::from(ft))
    {
        let ea = (fs >> 23 & 0xFF) as i32;
        let eb = (ft >> 23 & 0xFF) as i32;
        if (ea - eb).abs() <= 27 {
            let exact = f64::from(f32::from_bits(fs)) + f64::from(f32::from_bits(ft));
            let rounded = exact as f32;
            let bits = rounded.to_bits();
            if is_strictly_normal_s(bits) {
                let flags =
                    if f64::from(rounded) != exact { Flags::INEXACT } else { Flags::default() };
                return Outcome { bits, flags };
            }
            if exact == 0.0 {
                return Outcome { bits: 0, flags: Flags::default() };
            }
        }
    }
    if is_zero_s(ft) && format::is_normal::<Single>(u64::from(fs)) {
        return Outcome { bits: fs, flags: Flags::default() };
    }
    if is_zero_s(fs) {
        if format::is_normal::<Single>(u64::from(ft)) {
            return Outcome { bits: ft, flags: Flags::default() };
        }
        if is_zero_s(ft) {
            let bits =
                if mode.rounding == Rounding::Down { (fs | ft) & 0x8000_0000 } else { fs & ft };
            return Outcome { bits, flags: Flags::default() };
        }
    }
    add_s_slow(fs, ft, mode)
}

#[cold]
#[inline(never)]
fn add_s_slow(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    narrow(arithmetic::add::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// SUB.S: `fs - ft`.
#[inline]
#[must_use]
pub fn sub_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    add_s(fs, ft ^ 0x8000_0000, mode)
}

/// MUL.S: `fs * ft`.
#[inline]
#[must_use]
pub fn mul_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    if mode.rounding == Rounding::Nearest
        && format::is_normal::<Single>(u64::from(fs))
        && format::is_normal::<Single>(u64::from(ft))
    {
        let exact = f64::from(f32::from_bits(fs)) * f64::from(f32::from_bits(ft));
        let rounded = exact as f32;
        let bits = rounded.to_bits();
        if is_strictly_normal_s(bits) {
            let flags = if f64::from(rounded) != exact { Flags::INEXACT } else { Flags::default() };
            return Outcome { bits, flags };
        }
    }
    if (is_zero_s(fs) || is_zero_s(ft)) && is_normal_or_zero_s(fs) && is_normal_or_zero_s(ft) {
        return Outcome { bits: (fs ^ ft) & 0x8000_0000, flags: Flags::default() };
    }
    mul_s_slow(fs, ft, mode)
}

#[cold]
#[inline(never)]
fn mul_s_slow(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    narrow(arithmetic::mul::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// DIV.S: `fs / ft`.
#[inline]
#[must_use]
pub fn div_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    if mode.rounding == Rounding::Nearest
        && format::is_normal::<Single>(u64::from(fs))
        && format::is_normal::<Single>(u64::from(ft))
    {
        let (fa, fb) = (f64::from(f32::from_bits(fs)), f64::from(f32::from_bits(ft)));
        let rounded = (fa / fb) as f32;
        let bits = rounded.to_bits();
        if is_strictly_normal_s(bits) {
            let flags =
                if f64::from(rounded) * fb != fa { Flags::INEXACT } else { Flags::default() };
            return Outcome { bits, flags };
        }
    }
    if is_zero_s(fs) && format::is_normal::<Single>(u64::from(ft)) {
        return Outcome { bits: (fs ^ ft) & 0x8000_0000, flags: Flags::default() };
    }
    div_s_slow(fs, ft, mode)
}

#[cold]
#[inline(never)]
fn div_s_slow(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    narrow(arithmetic::div::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// SQRT.S: the square root of `fs`.
#[inline]
#[must_use]
pub fn sqrt_s(fs: u32, mode: Mode) -> Outcome<u32> {
    if is_zero_s(fs) {
        return Outcome { bits: fs, flags: Flags::default() };
    }
    if mode.rounding == Rounding::Nearest
        && fs & 0x8000_0000 == 0
        && format::is_normal::<Single>(u64::from(fs))
    {
        let fa = f64::from(f32::from_bits(fs));
        let rounded = f32::from_bits(fs).sqrt();
        let r64 = f64::from(rounded);
        let flags = if r64 * r64 != fa { Flags::INEXACT } else { Flags::default() };
        return Outcome { bits: rounded.to_bits(), flags };
    }
    sqrt_s_slow(fs, mode)
}

#[cold]
#[inline(never)]
fn sqrt_s_slow(fs: u32, mode: Mode) -> Outcome<u32> {
    narrow(arithmetic::sqrt::<Single>(u64::from(fs), mode))
}

/// ABS.S: `fs` without its sign. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[inline]
#[must_use]
pub fn abs_s(fs: u32) -> Outcome<u32> {
    if is_normal_or_zero_s(fs) {
        return Outcome { bits: fs & 0x7FFF_FFFF, flags: Flags::default() };
    }
    let fs = u64::from(fs);
    narrow(arithmetic::change_sign::<Single>(fs, fs & !Single::SIGN))
}

/// NEG.S: `fs` with its sign changed. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[inline]
#[must_use]
pub fn neg_s(fs: u32) -> Outcome<u32> {
    if is_normal_or_zero_s(fs) {
        return Outcome { bits: fs ^ 0x8000_0000, flags: Flags::default() };
    }
    let fs = u64::from(fs);
    narrow(arithmetic::change_sign::<Single>(fs, fs ^ Single::SIGN))
}

/// C.cond.S: compares `fs` with `ft`. `condition` is the instruction's lowest four bits, and higher bits
/// are ignored. `bits` is the new C bit, when the instruction does not trap. If it does, the C bit stays as it was.
#[inline]
#[must_use]
pub fn compare_s(fs: u32, ft: u32, condition: u32) -> Outcome<bool> {
    arithmetic::compare::<Single>(u64::from(fs), u64::from(ft), condition)
}

/// ADD.D: `fs + ft`.
#[inline]
#[must_use]
pub fn add_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    if mode.rounding == Rounding::Nearest {
        let ea = (fs >> 52 & 0x7FF) as u32;
        let eb = (ft >> 52 & 0x7FF) as u32;
        // Exponents in [60, 1985]: guaranteed normal operands and no overflow/underflow in TwoSum.
        if ea.wrapping_sub(60) < 1926 && eb.wrapping_sub(60) < 1926 {
            let (fa, fb) = (f64::from_bits(fs), f64::from_bits(ft));
            let s = fa + fb;
            let v = s - fa;
            let e = (fa - (s - v)) + (fb - v);
            let flags = if e != 0.0 { Flags::INEXACT } else { Flags::default() };
            return Outcome { bits: s.to_bits(), flags };
        }
    }
    if is_zero_d(ft) && format::is_normal::<Double>(fs) {
        return Outcome { bits: fs, flags: Flags::default() };
    }
    if is_zero_d(fs) {
        if format::is_normal::<Double>(ft) {
            return Outcome { bits: ft, flags: Flags::default() };
        }
        if is_zero_d(ft) {
            let bits =
                if mode.rounding == Rounding::Down { (fs | ft) & Double::SIGN } else { fs & ft };
            return Outcome { bits, flags: Flags::default() };
        }
    }
    add_d_slow(fs, ft, mode)
}

#[cold]
#[inline(never)]
fn add_d_slow(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    arithmetic::add::<Double>(fs, ft, mode)
}

/// SUB.D: `fs - ft`.
#[inline]
#[must_use]
pub fn sub_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    add_d(fs, ft ^ Double::SIGN, mode)
}

/// MUL.D: `fs * ft`.
#[inline]
#[must_use]
pub fn mul_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    if mode.rounding == Rounding::Nearest {
        let ea = (fs >> 52 & 0x7FF) as u32;
        let eb = (ft >> 52 & 0x7FF) as u32;
        if ea.wrapping_sub(1) < 2046 && eb.wrapping_sub(1) < 2046 {
            let esum = ea + eb;
            // Result exponent is esum - 1023 (or +1): [1025, 3067] guarantees strictly normal result (exp in [2, 2045]).
            if esum.wrapping_sub(1025) < 2043 {
                let bits = (f64::from_bits(fs) * f64::from_bits(ft)).to_bits();
                let ma = (fs & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
                let mb = (ft & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
                let p = u128::from(ma) * u128::from(mb);
                let shift = 52 + ((p >> 105) as u32);
                let flags =
                    if p.trailing_zeros() < shift { Flags::INEXACT } else { Flags::default() };
                return Outcome { bits, flags };
            }
        }
    }
    if (is_zero_d(fs) || is_zero_d(ft)) && is_normal_or_zero_d(fs) && is_normal_or_zero_d(ft) {
        return Outcome { bits: (fs ^ ft) & Double::SIGN, flags: Flags::default() };
    }
    mul_d_slow(fs, ft, mode)
}

#[cold]
#[inline(never)]
fn mul_d_slow(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    arithmetic::mul::<Double>(fs, ft, mode)
}

/// DIV.D: `fs / ft`.
#[inline]
#[must_use]
pub fn div_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    if mode.rounding == Rounding::Nearest {
        let ea = (fs >> 52 & 0x7FF) as u32;
        let eb = (ft >> 52 & 0x7FF) as u32;
        if ea.wrapping_sub(1) < 2046 && eb.wrapping_sub(1) < 2046 {
            let ediff = ea as i32 - eb as i32;
            // Result exponent is ediff + 1023 (or -1): [-1020, 1021] guarantees strictly normal result (exp in [2, 2044]).
            if ((ediff + 1020) as u32) <= 2041 {
                let bits = (f64::from_bits(fs) / f64::from_bits(ft)).to_bits();
                let ma = (fs & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
                let mb = (ft & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
                let mq = (bits & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
                let exact = u128::from(mq) * u128::from(mb)
                    == (u128::from(ma) << (52 + u32::from(ma < mb)));
                let flags = if exact { Flags::default() } else { Flags::INEXACT };
                return Outcome { bits, flags };
            }
        }
    }
    if is_zero_d(fs) && format::is_normal::<Double>(ft) {
        return Outcome { bits: (fs ^ ft) & Double::SIGN, flags: Flags::default() };
    }
    div_d_slow(fs, ft, mode)
}

#[cold]
#[inline(never)]
fn div_d_slow(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    arithmetic::div::<Double>(fs, ft, mode)
}

/// SQRT.D: the square root of `fs`.
#[inline]
#[must_use]
pub fn sqrt_d(fs: u64, mode: Mode) -> Outcome<u64> {
    if is_zero_d(fs) {
        return Outcome { bits: fs, flags: Flags::default() };
    }
    if mode.rounding == Rounding::Nearest
        && fs & Double::SIGN == 0
        && format::is_normal::<Double>(fs)
    {
        let bits = f64::from_bits(fs).sqrt().to_bits();
        let odd = (((fs >> 52) as u32) & 1) ^ 1;
        let ma = (fs & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
        let mr = (bits & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000;
        let exact = u128::from(mr) * u128::from(mr) == (u128::from(ma) << (52 + odd));
        let flags = if exact { Flags::default() } else { Flags::INEXACT };
        return Outcome { bits, flags };
    }
    sqrt_d_slow(fs, mode)
}

#[cold]
#[inline(never)]
fn sqrt_d_slow(fs: u64, mode: Mode) -> Outcome<u64> {
    arithmetic::sqrt::<Double>(fs, mode)
}

/// ABS.D: `fs` without its sign. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[inline]
#[must_use]
pub fn abs_d(fs: u64) -> Outcome<u64> {
    if is_normal_or_zero_d(fs) {
        return Outcome { bits: fs & !Double::SIGN, flags: Flags::default() };
    }
    arithmetic::change_sign::<Double>(fs, fs & !Double::SIGN)
}

/// NEG.D: `fs` with its sign changed. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[inline]
#[must_use]
pub fn neg_d(fs: u64) -> Outcome<u64> {
    if is_normal_or_zero_d(fs) {
        return Outcome { bits: fs ^ Double::SIGN, flags: Flags::default() };
    }
    arithmetic::change_sign::<Double>(fs, fs ^ Double::SIGN)
}

/// C.cond.D: compares `fs` with `ft`. `condition` is the instruction's lowest four bits, and higher bits
/// are ignored. `bits` is the new C bit, when the instruction does not trap. If it does, the C bit stays as it was.
#[inline]
#[must_use]
pub fn compare_d(fs: u64, ft: u64, condition: u32) -> Outcome<bool> {
    arithmetic::compare::<Double>(fs, ft, condition)
}

/// CVT.S.D.
#[inline]
#[must_use]
pub fn cvt_s_d(fs: u64, mode: Mode) -> Outcome<u32> {
    if is_zero_d(fs) {
        return Outcome { bits: (fs >> 32) as u32, flags: Flags::default() };
    }
    if mode.rounding == Rounding::Nearest && format::is_normal::<Double>(fs) {
        let d = f64::from_bits(fs);
        let s = d as f32;
        let bits = s.to_bits();
        if is_strictly_normal_s(bits) {
            let flags = if f64::from(s) != d { Flags::INEXACT } else { Flags::default() };
            return Outcome { bits, flags };
        }
    }
    cvt_s_d_slow(fs, mode)
}

#[cold]
#[inline(never)]
fn cvt_s_d_slow(fs: u64, mode: Mode) -> Outcome<u32> {
    narrow(convert::convert::<Double, Single>(fs, mode))
}

/// CVT.D.S. It is always exact.
#[inline]
#[must_use]
pub fn cvt_d_s(fs: u32) -> Outcome<u64> {
    if is_normal_or_zero_s(fs) {
        return Outcome { bits: f64::from(f32::from_bits(fs)).to_bits(), flags: Flags::default() };
    }
    cvt_d_s_slow(fs)
}

#[cold]
#[inline(never)]
fn cvt_d_s_slow(fs: u32) -> Outcome<u64> {
    convert::convert::<Single, Double>(u64::from(fs), Mode::default())
}

/// CVT.S.W.
#[inline]
#[must_use]
pub fn cvt_s_w(fs: u32, rounding: Rounding) -> Outcome<u32> {
    if rounding == Rounding::Nearest {
        let i = fs as i32;
        let s = i as f32;
        let flags = if f64::from(s) != f64::from(i) { Flags::INEXACT } else { Flags::default() };
        return Outcome { bits: s.to_bits(), flags };
    }
    narrow(convert::from_word::<Single>(fs, rounding))
}

/// CVT.S.L.
#[inline]
#[must_use]
pub fn cvt_s_l(fs: u64, rounding: Rounding) -> Outcome<u32> {
    narrow(convert::from_long::<Single>(fs, rounding))
}

/// CVT.D.W. It is always exact.
#[inline]
#[must_use]
pub fn cvt_d_w(fs: u32) -> Outcome<u64> {
    Outcome { bits: f64::from(fs as i32).to_bits(), flags: Flags::default() }
}

/// CVT.D.L.
#[inline]
#[must_use]
pub fn cvt_d_l(fs: u64, rounding: Rounding) -> Outcome<u64> {
    convert::from_long::<Double>(fs, rounding)
}

/// CVT.W.S, ROUND.W.S, TRUNC.W.S, CEIL.W.S and FLOOR.W.S, which differ only in their rounding.
#[inline]
#[must_use]
pub fn cvt_w_s(fs: u32, rounding: Rounding) -> Outcome<u32> {
    if is_zero_s(fs) {
        return Outcome { bits: 0, flags: Flags::default() };
    }
    if format::is_normal::<Single>(u64::from(fs)) && (fs >> 23 & 0xFF) < 158 {
        let f = f32::from_bits(fs);
        let r = match rounding {
            Rounding::Nearest => f.round_ties_even(),
            Rounding::Zero => f.trunc(),
            Rounding::Up => f.ceil(),
            Rounding::Down => f.floor(),
        };
        let v = r as i64;
        if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
            let flags = if r != f { Flags::INEXACT } else { Flags::default() };
            return Outcome { bits: v as u32, flags };
        }
    }
    narrow(convert::to_integer::<Single>(u64::from(fs), rounding, convert::WORD))
}

/// CVT.L.S, ROUND.L.S, TRUNC.L.S, CEIL.L.S and FLOOR.L.S, which differ only in their rounding.
#[inline]
#[must_use]
pub fn cvt_l_s(fs: u32, rounding: Rounding) -> Outcome<u64> {
    if is_zero_s(fs) {
        return Outcome { bits: 0, flags: Flags::default() };
    }
    convert::to_integer::<Single>(u64::from(fs), rounding, convert::LONG)
}

/// CVT.W.D, ROUND.W.D, TRUNC.W.D, CEIL.W.D and FLOOR.W.D, which differ only in their rounding.
#[inline]
#[must_use]
pub fn cvt_w_d(fs: u64, rounding: Rounding) -> Outcome<u32> {
    if is_zero_d(fs) {
        return Outcome { bits: 0, flags: Flags::default() };
    }
    if format::is_normal::<Double>(fs) && (fs >> 52 & 0x7FF) < 1054 {
        let f = f64::from_bits(fs);
        let r = match rounding {
            Rounding::Nearest => f.round_ties_even(),
            Rounding::Zero => f.trunc(),
            Rounding::Up => f.ceil(),
            Rounding::Down => f.floor(),
        };
        let v = r as i64;
        if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
            let flags = if r != f { Flags::INEXACT } else { Flags::default() };
            return Outcome { bits: v as u32, flags };
        }
    }
    narrow(convert::to_integer::<Double>(fs, rounding, convert::WORD))
}

/// CVT.L.D, ROUND.L.D, TRUNC.L.D, CEIL.L.D and FLOOR.L.D, which differ only in their rounding.
#[inline]
#[must_use]
pub fn cvt_l_d(fs: u64, rounding: Rounding) -> Outcome<u64> {
    if is_zero_d(fs) {
        return Outcome { bits: 0, flags: Flags::default() };
    }
    convert::to_integer::<Double>(fs, rounding, convert::LONG)
}

/// A result in the format S or W, which is in the low half.
#[inline(always)]
fn narrow(outcome: Outcome<u64>) -> Outcome<u32> {
    Outcome { bits: outcome.bits as u32, flags: outcome.flags }
}
