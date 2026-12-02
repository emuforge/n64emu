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
mod fast;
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

/// ADD.S: `fs + ft`.
#[must_use]
pub fn add_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    if mode.rounding == Rounding::Nearest
        && let Some(outcome) = fast::add_s(fs, ft)
    {
        return outcome;
    }
    narrow(arithmetic::add::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// SUB.S: `fs - ft`.
#[must_use]
pub fn sub_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    if mode.rounding == Rounding::Nearest
        && let Some(outcome) = fast::add_s(fs, ft ^ Single::SIGN as u32)
    {
        return outcome;
    }
    narrow(arithmetic::sub::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// MUL.S: `fs * ft`.
#[must_use]
pub fn mul_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    if mode.rounding == Rounding::Nearest
        && let Some(outcome) = fast::mul_s(fs, ft)
    {
        return outcome;
    }
    narrow(arithmetic::mul::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// DIV.S: `fs / ft`.
#[must_use]
pub fn div_s(fs: u32, ft: u32, mode: Mode) -> Outcome<u32> {
    narrow(arithmetic::div::<Single>(u64::from(fs), u64::from(ft), mode))
}

/// SQRT.S: the square root of `fs`.
#[must_use]
pub fn sqrt_s(fs: u32, mode: Mode) -> Outcome<u32> {
    narrow(arithmetic::sqrt::<Single>(u64::from(fs), mode))
}

/// ABS.S: `fs` without its sign. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[must_use]
pub fn abs_s(fs: u32) -> Outcome<u32> {
    let fs = u64::from(fs);
    narrow(arithmetic::change_sign::<Single>(fs, fs & !Single::SIGN))
}

/// NEG.S: `fs` with its sign changed. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[must_use]
pub fn neg_s(fs: u32) -> Outcome<u32> {
    let fs = u64::from(fs);
    narrow(arithmetic::change_sign::<Single>(fs, fs ^ Single::SIGN))
}

/// C.cond.S: compares `fs` with `ft`. `condition` is the instruction's lowest four bits, and higher bits
/// are ignored. `bits` is the new C bit, when the instruction does not trap. If it does, the C bit stays as it was.
#[must_use]
pub fn compare_s(fs: u32, ft: u32, condition: u32) -> Outcome<bool> {
    arithmetic::compare::<Single>(u64::from(fs), u64::from(ft), condition)
}

/// ADD.D: `fs + ft`.
#[must_use]
pub fn add_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    if mode.rounding == Rounding::Nearest
        && let Some(outcome) = fast::add_d(fs, ft)
    {
        return outcome;
    }
    arithmetic::add::<Double>(fs, ft, mode)
}

/// SUB.D: `fs - ft`.
#[must_use]
pub fn sub_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    if mode.rounding == Rounding::Nearest
        && let Some(outcome) = fast::add_d(fs, ft ^ Double::SIGN)
    {
        return outcome;
    }
    arithmetic::sub::<Double>(fs, ft, mode)
}

/// MUL.D: `fs * ft`.
#[must_use]
pub fn mul_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    if mode.rounding == Rounding::Nearest
        && let Some(outcome) = fast::mul_d(fs, ft)
    {
        return outcome;
    }
    arithmetic::mul::<Double>(fs, ft, mode)
}

/// DIV.D: `fs / ft`.
#[must_use]
pub fn div_d(fs: u64, ft: u64, mode: Mode) -> Outcome<u64> {
    arithmetic::div::<Double>(fs, ft, mode)
}

/// SQRT.D: the square root of `fs`.
#[must_use]
pub fn sqrt_d(fs: u64, mode: Mode) -> Outcome<u64> {
    arithmetic::sqrt::<Double>(fs, mode)
}

/// ABS.D: `fs` without its sign. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[must_use]
pub fn abs_d(fs: u64) -> Outcome<u64> {
    arithmetic::change_sign::<Double>(fs, fs & !Double::SIGN)
}

/// NEG.D: `fs` with its sign changed. It is arithmetic, so it raises what a NaN or a denormal operand does.
#[must_use]
pub fn neg_d(fs: u64) -> Outcome<u64> {
    arithmetic::change_sign::<Double>(fs, fs ^ Double::SIGN)
}

/// C.cond.D: compares `fs` with `ft`. `condition` is the instruction's lowest four bits, and higher bits
/// are ignored. `bits` is the new C bit, when the instruction does not trap. If it does, the C bit stays as it was.
#[must_use]
pub fn compare_d(fs: u64, ft: u64, condition: u32) -> Outcome<bool> {
    arithmetic::compare::<Double>(fs, ft, condition)
}

/// CVT.S.D.
#[must_use]
pub fn cvt_s_d(fs: u64, mode: Mode) -> Outcome<u32> {
    narrow(convert::convert::<Double, Single>(fs, mode))
}

/// CVT.D.S. It is always exact.
#[must_use]
pub fn cvt_d_s(fs: u32) -> Outcome<u64> {
    convert::convert::<Single, Double>(u64::from(fs), Mode::default())
}

/// CVT.S.W.
#[must_use]
pub fn cvt_s_w(fs: u32, rounding: Rounding) -> Outcome<u32> {
    narrow(convert::from_word::<Single>(fs, rounding))
}

/// CVT.S.L.
#[must_use]
pub fn cvt_s_l(fs: u64, rounding: Rounding) -> Outcome<u32> {
    narrow(convert::from_long::<Single>(fs, rounding))
}

/// CVT.D.W. It is always exact.
#[must_use]
pub fn cvt_d_w(fs: u32) -> Outcome<u64> {
    convert::from_word::<Double>(fs, Rounding::Nearest)
}

/// CVT.D.L.
#[must_use]
pub fn cvt_d_l(fs: u64, rounding: Rounding) -> Outcome<u64> {
    convert::from_long::<Double>(fs, rounding)
}

/// CVT.W.S, ROUND.W.S, TRUNC.W.S, CEIL.W.S and FLOOR.W.S, which differ only in their rounding.
#[must_use]
pub fn cvt_w_s(fs: u32, rounding: Rounding) -> Outcome<u32> {
    narrow(convert::to_integer::<Single>(u64::from(fs), rounding, convert::WORD))
}

/// CVT.L.S, ROUND.L.S, TRUNC.L.S, CEIL.L.S and FLOOR.L.S, which differ only in their rounding.
#[must_use]
pub fn cvt_l_s(fs: u32, rounding: Rounding) -> Outcome<u64> {
    convert::to_integer::<Single>(u64::from(fs), rounding, convert::LONG)
}

/// CVT.W.D, ROUND.W.D, TRUNC.W.D, CEIL.W.D and FLOOR.W.D, which differ only in their rounding.
#[must_use]
pub fn cvt_w_d(fs: u64, rounding: Rounding) -> Outcome<u32> {
    narrow(convert::to_integer::<Double>(fs, rounding, convert::WORD))
}

/// CVT.L.D, ROUND.L.D, TRUNC.L.D, CEIL.L.D and FLOOR.L.D, which differ only in their rounding.
#[must_use]
pub fn cvt_l_d(fs: u64, rounding: Rounding) -> Outcome<u64> {
    convert::to_integer::<Double>(fs, rounding, convert::LONG)
}

/// A result in the format S or W, which is in the low half.
#[inline(always)]
fn narrow(outcome: Outcome<u64>) -> Outcome<u32> {
    Outcome { bits: outcome.bits as u32, flags: outcome.flags }
}
