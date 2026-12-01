//! What the integer instructions compute (16.6). These are functions of their operands and nothing else.
//!
//! 32-bit instructions use the low 32 bits of their operands. The manual says that these "must be
//! sign-extended, 32-bit values" in 64-bit mode, and that the result is meaningless otherwise (3.2.2).
//! **What the processor gives for other values is not known. Here it is what the formulas in 16.6 give.**

/// The low 32 bits, with their sign extended. This is how a 32-bit result is kept.
#[inline]
#[must_use]
pub const fn word(value: u64) -> u64 {
    value as i32 as u64
}

/// ADD and ADDI. Nothing when it overflows.
#[inline]
#[must_use]
pub fn add(a: u64, b: u64) -> Option<u64> {
    (a as i32).checked_add(b as i32).map(|sum| sum as u64)
}

/// SUB. Nothing when it overflows.
#[inline]
#[must_use]
pub fn sub(a: u64, b: u64) -> Option<u64> {
    (a as i32).checked_sub(b as i32).map(|difference| difference as u64)
}

/// DADD and DADDI. Nothing when it overflows.
#[inline]
#[must_use]
pub fn dadd(a: u64, b: u64) -> Option<u64> {
    (a as i64).checked_add(b as i64).map(|sum| sum as u64)
}

/// DSUB. Nothing when it overflows.
#[inline]
#[must_use]
pub fn dsub(a: u64, b: u64) -> Option<u64> {
    (a as i64).checked_sub(b as i64).map(|difference| difference as u64)
}

/// SLL and SLLV.
#[inline]
#[must_use]
pub const fn sll(value: u64, by: u32) -> u64 {
    word(((value as u32) << (by & 31)) as u64)
}

/// SRL and SRLV.
#[inline]
#[must_use]
pub const fn srl(value: u64, by: u32) -> u64 {
    word((value as u32 >> (by & 31)) as u64)
}

/// SRA and SRAV. Copies of bit 31 come in.
#[inline]
#[must_use]
pub const fn sra(value: u64, by: u32) -> u64 {
    (value as i32 >> (by & 31)) as u64
}

/// A result in HI and LO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiLo {
    /// The upper half of a product, or a remainder.
    pub hi: u64,
    /// The lower half of a product, or a quotient.
    pub lo: u64,
}

/// MULT.
#[inline]
#[must_use]
pub const fn mult(a: u64, b: u64) -> HiLo {
    let product = (a as i32 as i64 * b as i32 as i64) as u64;
    HiLo { hi: word(product >> 32), lo: word(product) }
}

/// MULTU.
#[inline]
#[must_use]
pub const fn multu(a: u64, b: u64) -> HiLo {
    let product = a as u32 as u64 * b as u32 as u64;
    HiLo { hi: word(product >> 32), lo: word(product) }
}

/// DMULT.
#[inline]
#[must_use]
pub const fn dmult(a: u64, b: u64) -> HiLo {
    let product = a as i64 as i128 * b as i64 as i128;
    HiLo { hi: (product >> 64) as u64, lo: product as u64 }
}

/// DMULTU.
#[inline]
#[must_use]
pub const fn dmultu(a: u64, b: u64) -> HiLo {
    let product = a as u128 * b as u128;
    HiLo { hi: (product >> 64) as u64, lo: product as u64 }
}

/// DIV. By zero, it is as in B.1.6. The most negative number divided by -1 is "undefined", and
/// **that its quotient is that number again, with nothing left, is a guess.**
#[must_use]
pub const fn div(a: u64, b: u64) -> HiLo {
    let (a, b) = (a as i32, b as i32);
    if b == 0 {
        let lo = if a < 0 { 0x8000_0001 } else { 0x7FFF_FFFF };
        return HiLo { hi: a as u64, lo: word(lo) };
    }
    HiLo { hi: a.wrapping_rem(b) as u64, lo: a.wrapping_div(b) as u64 }
}

/// DIVU. **What it gives by zero is a guess:** B.1.6 does not name an instruction, and this is its value
/// for a dividend that is not negative.
#[must_use]
pub const fn divu(a: u64, b: u64) -> HiLo {
    let (a, b) = (a as u32, b as u32);
    if b == 0 {
        return HiLo { hi: word(a as u64), lo: 0x7FFF_FFFF };
    }
    HiLo { hi: word((a % b) as u64), lo: word((a / b) as u64) }
}

/// DDIV. **What it gives by zero is a guess:** the values of B.1.6, made 64 bits wide. So is the most
/// negative number divided by -1, as in [`div`].
#[must_use]
pub const fn ddiv(a: u64, b: u64) -> HiLo {
    let (a, b) = (a as i64, b as i64);
    if b == 0 {
        let lo = if a < 0 { 0x8000_0000_0000_0001 } else { 0x7FFF_FFFF_FFFF_FFFF };
        return HiLo { hi: a as u64, lo };
    }
    HiLo { hi: a.wrapping_rem(b) as u64, lo: a.wrapping_div(b) as u64 }
}

/// DDIVU. **What it gives by zero is a guess,** as in [`divu`].
#[must_use]
pub const fn ddivu(a: u64, b: u64) -> HiLo {
    if b == 0 {
        return HiLo { hi: a, lo: 0x7FFF_FFFF_FFFF_FFFF };
    }
    HiLo { hi: a % b, lo: a / b }
}

/// LWL: the bytes of the aligned `memory` from `byte` on go to the top of the low 32 bits. The sign is extended.
#[inline]
#[must_use]
pub const fn lwl(register: u64, memory: u32, byte: u64) -> u64 {
    let by = 8 * (byte & 3) as u32;
    word((memory << by | register as u32 & !(u32::MAX << by)) as u64)
}

/// LWR: the bytes of the aligned `memory` up to `byte` go to the bottom. When that is not the whole word,
/// the upper 32 bits stay as they are in 32-bit mode, and have the sign in 64-bit mode (the table at LWR).
#[inline]
#[must_use]
pub const fn lwr(register: u64, memory: u32, byte: u64, wide: bool) -> u64 {
    let by = 8 * (3 - (byte & 3)) as u32;
    let merged = memory >> by | register as u32 & !(u32::MAX >> by);
    if by == 0 || wide {
        word(merged as u64)
    } else {
        register & 0xFFFF_FFFF_0000_0000 | merged as u64
    }
}

/// LDL: as [`lwl`], with 64 bits.
#[inline]
#[must_use]
pub const fn ldl(register: u64, memory: u64, byte: u64) -> u64 {
    let by = 8 * (byte & 7) as u32;
    memory << by | register & !(u64::MAX << by)
}

/// LDR: as [`lwr`], with 64 bits.
#[inline]
#[must_use]
pub const fn ldr(register: u64, memory: u64, byte: u64) -> u64 {
    let by = 8 * (7 - (byte & 7)) as u32;
    memory >> by | register & !(u64::MAX >> by)
}

/// Some of the 8 bytes at an address that is a multiple of 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// The 8 bytes, the first one in the highest bits.
    pub value: u64,
    /// Which of them are written. Bit 7 is for the first one.
    pub mask: u8,
}

/// The bytes from the first one to the last one, as a [`Part::mask`].
const fn span(first: u64, last: u64) -> u8 {
    (0xFFu8 >> first) & (0xFFu8 << (7 - last))
}

/// A 32-bit value in the half of 8 bytes that `address` is in.
const fn half(value: u32, address: u64) -> u64 {
    if address & 4 == 0 { (value as u64) << 32 } else { value as u64 }
}

/// SWL: the top of the low 32 bits goes to the bytes from `address` to the end of its word.
#[inline]
#[must_use]
pub const fn swl(register: u64, address: u64) -> Part {
    let byte = address & 7;
    let value = register as u32 >> (8 * (byte & 3));
    Part { value: half(value, byte), mask: span(byte, byte | 3) }
}

/// SWR: the bottom goes to the bytes from the start of the word to `address`.
#[inline]
#[must_use]
pub const fn swr(register: u64, address: u64) -> Part {
    let byte = address & 7;
    let value = (register as u32) << (8 * (3 - (byte & 3)));
    Part { value: half(value, byte), mask: span(byte & 4, byte) }
}

/// SDL: as [`swl`], with 64 bits.
#[inline]
#[must_use]
pub const fn sdl(register: u64, address: u64) -> Part {
    let byte = address & 7;
    Part { value: register >> (8 * byte), mask: span(byte, 7) }
}

/// SDR: as [`swr`], with 64 bits.
#[inline]
#[must_use]
pub const fn sdr(register: u64, address: u64) -> Part {
    let byte = address & 7;
    Part { value: register << (8 * (7 - byte)), mask: span(0, byte) }
}
