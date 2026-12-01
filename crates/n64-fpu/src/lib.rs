//! The arithmetic of the VR4300's floating point unit (COP1): what an operation gives for its operands,
//! its rounding mode and its flush bit, and which exceptions it raises.
//!
//! **It has no state and no time.** The registers, the control register, traps and cycles are
//! `n64-vr4300`'s. It never uses the host's floating point unit for a result unless a test shows that
//! the bits and the flags are the same, as rounding modes and NaNs differ between machines.
#![forbid(unsafe_code)]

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
}

/// A result's bits, and what the operation raised. The bits mean nothing when it traps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome<T> {
    /// The result's bits.
    pub bits: T,
    /// What was raised.
    pub flags: Flags,
}
