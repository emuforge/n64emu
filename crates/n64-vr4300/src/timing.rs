//! How long things take, in the processor's cycles (PClock), in one place.
//!
//! What the manual gives is named with its section. **Everything else is a guess, and says so.** Those are to
//! be measured on a console, and `docs/hw/cpu.md` lists them.

/// The stage where a miss is found stands still (tables 11-1 and 11-2, the first row).
pub const MISS: u64 = 1;

/// The address goes to the write buffer (tables 11-1 and 11-2, the second row).
pub const TO_BUFFER: u64 = 1;

/// The address goes to the SysAD bus outside (tables 11-1 and 11-2, the fourth row).
pub const TO_SYSAD: u64 = 2;

/// What was read goes from the bus to the cache (tables 11-1 and 11-2, the row after the transfer). **That it takes
/// as long for a read that goes around the caches is a guess.**
pub const FROM_SYSAD: u64 = 1;

/// How long an address waits to meet SClock: 1 or 2 cycles (tables 11-1 and 11-2, the third row).
///
/// **It comes from the absolute time,** and not from when the last access was. The console's base time has 187.5 million
/// ticks a second. Cycle `c` here starts at tick `2c`, and SClock (62.5 MHz) has an edge at each tick `3r`. So the next edge
/// after the start of a cycle is 3, 1 or 2 ticks later, when the cycle's number divided by 3 leaves 0, 1 or 2. That is 1.5,
/// 0.5 or 1 cycles. **It is rounded up to whole cycles,** as the pipeline only moves at their starts. So it is 2, 1 and 1, which
/// is the table's "1 to 2".
///
/// **Guesses:** that both clocks start at tick 0, that a reset leaves the phase as it is, that an edge at the very start of
/// the cycle is too early, and the rounding.
#[inline]
#[must_use]
pub const fn to_sclock(cycle: u64) -> u64 {
    if cycle.is_multiple_of(3) { 2 } else { 1 }
}

/// How many of the write buffer's 4 doublewords a write of each kind needs (4.9). A byte to a doubleword needs one.
/// **The manual does not say more, so these are guesses:** a part of a doubleword needs one too, also when it goes out
/// as two writes (12.6.3), and a data line needs two, with an address for each.
pub const BUFFERED_LINE: u8 = 2;

/// How many doublewords the write buffer has (4.9).
pub const BUFFER: u8 = 4;

/// When a write could be on the bus at the earliest, if it goes to the buffer at `cycle`. **A guess:** it needs the
/// same time as a read's address does, after the stage that stood still (tables 11-1 and 11-2, rows 2 to 4). Its place in the buffer
/// is free when the bus has taken all of it, which is a guess too.
#[inline]
#[must_use]
pub const fn write(cycle: u64) -> u64 {
    address(cycle)
}

/// When an address is on the bus that starts on its way to the buffer at `cycle`, and does not have to wait
/// for the bus (tables 11-1 and 11-2, rows 2 to 4).
#[inline]
#[must_use]
pub const fn address(cycle: u64) -> u64 {
    let there = cycle + TO_BUFFER;
    there + to_sclock(there) + TO_SYSAD
}

/// From the first doubleword of a data line to its second one, which the pipeline does not wait for after a load (11.3.2).
/// **A guess:** two words, with one in each period of SClock (the fastest rate, 12.6.3).
pub const REST_OF_LINE: u64 = 3;

/// An instruction needs an address that is not in the micro-TLB, but is in the TLB (4.6.2).
pub const MICRO_TLB: u64 = 3;

/// An instruction uses the data cache right after a store wrote to it (4.6.7).
pub const DATA_BUSY: u64 = 1;

/// An exception stops the pipeline (4.7).
pub const EXCEPTION: u64 = 2;

/// The first instruction after an exception goes through IC, RF and EX before it is where the one that was
/// aborted was, in DC (figure 4-1).
pub const REFILL: u64 = 3;

/// How many cycles later than the next instruction would have been, the one that ERET goes to is. **This follows from
/// note α in chapter 19:** it is fetched in ERET's stage 4, the DC stage, as MFC0 also reads in stage 4
/// (table 19-1) and in DC (4.6.9). The two instructions after ERET are lost.
pub const RETURN: u64 = 2;

/// How many instructions after MTC0 and DMTC0 still see the old value: none. **Measured for Count on one console, the owner's**
/// (n64-bench/console/m2-2026-12-01.txt, our program `tools/console/m2.c`): MFC0 right after MTC0 to Count read the new value. CP0's
/// registers are written in WB and read in DC (4.6.9), which is the same cycle for the next instruction, and the write comes first. **That the
/// other registers are the same is a guess.** Chapter 19 says that MFC0 may not be the next one, as it has to be right for other processors
/// too.
pub const CP0_WRITE: u64 = 0;

/// How long CACHE stops the pipeline, besides the time that its accesses need. **A guess:** 4.6.8 only says that the
/// pipeline waits for an operation on the instruction cache to end, and for one on the data cache that needs the
/// cache for 2 cycles. This is one more cycle for all of them, but for reading a tag in the data cache.
///
/// `cache` is 0 for instructions and 1 for data, and `operation` is the instruction's bits 20 to 18.
#[must_use]
pub const fn cache_operation(cache: u32, operation: u32) -> u64 {
    if cache == 1 && operation == 1 { 0 } else { 1 }
}

/// MULT, MULTU, DIV, DIVU, DMULT, DMULTU, DDIV and DDIVU, by their function: how many cycles they are in EX (table 3-12).
///
/// **The manual calls these numbers both "stalled" and "required".** Here they are all of the cycles in EX. It is the
/// same number that a multiplication of the same width has in table 7-14, which lists all of the cycles.
#[inline]
#[must_use]
pub const fn multiply_divide(function: u32) -> u64 {
    match function {
        0x18 | 0x19 => 5,
        0x1A | 0x1B => 37,
        0x1C | 0x1D => 8,
        _ => 69,
    }
}

/// What matters of a floating point operand for how long an instruction takes (7.5.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    /// Zero.
    Zero,
    /// Infinity.
    Infinite,
    /// A NaN or a denormal number: the instruction ends with what 7.5.6 calls a source exception.
    Exception,
    /// A power of two, with either sign.
    Power,
    /// Any other number.
    Number,
}

impl Operand {
    /// What a single is.
    #[must_use]
    pub const fn single(bits: u32) -> Self {
        Self::of(bits >> 23 & 0xFF, 0xFF, (bits & 0x7F_FFFF) as u64)
    }

    /// What a double is.
    #[must_use]
    pub const fn double(bits: u64) -> Self {
        Self::of((bits >> 52 & 0x7FF) as u32, 0x7FF, bits & 0xF_FFFF_FFFF_FFFF)
    }

    const fn of(exponent: u32, highest: u32, fraction: u64) -> Self {
        match (exponent, fraction) {
            (0, 0) => Self::Zero,
            (0, _) => Self::Exception,
            (_, 0) if exponent == highest => Self::Infinite,
            (_, _) if exponent == highest => Self::Exception,
            (_, 0) => Self::Power,
            _ => Self::Number,
        }
    }

    /// Whether the result can be seen from this operand alone: it is zero, infinity, or an exception.
    const fn is_trivial(self) -> bool {
        matches!(self, Self::Zero | Self::Infinite | Self::Exception)
    }
}

/// What ends early ends in the second cycle (7.5.6).
const EARLY: u64 = 2;

/// ADD and SUB (7.5.6 and table 7-14).
#[must_use]
pub const fn add(a: Operand, b: Operand) -> u64 {
    if a.is_trivial() || b.is_trivial() { EARLY } else { 3 }
}

/// MUL, which takes `full` cycles if it cannot end early. It also does when an operand is a power of two (7.5.6).
#[must_use]
pub const fn multiply(a: Operand, b: Operand, full: u64) -> u64 {
    let power = matches!(a, Operand::Power) || matches!(b, Operand::Power);
    if power || a.is_trivial() || b.is_trivial() { EARLY } else { full }
}

/// DIV, which takes `full` cycles if it cannot end early (7.5.6).
#[must_use]
pub const fn divide(a: Operand, b: Operand, full: u64) -> u64 {
    if a.is_trivial() || b.is_trivial() { EARLY } else { full }
}

/// SQRT, which takes `full` cycles if it cannot end early. A negative number is a source exception (7.5.6, 8.2.3).
#[must_use]
pub const fn square_root(a: Operand, negative: bool, full: u64) -> u64 {
    if negative || a.is_trivial() { EARLY } else { full }
}

/// All conversions to and from W and L take 5 cycles (table 7-14), and 2 in "trivial cases" (7.5.6). **Which ones these are is a
/// guess:** zero, infinity, NaNs, denormal numbers, and an L that is too large to be converted.
#[must_use]
pub const fn convert(trivial: bool) -> u64 {
    if trivial { EARLY } else { 5 }
}

/// Whether converting this number to W or L is a trivial case of [`convert`].
#[must_use]
pub const fn is_trivial_source(operand: Operand) -> bool {
    operand.is_trivial()
}

/// Whether converting this L is a trivial case of [`convert`]: it is zero, or bits 63 to 55 are not all the same (7.5.2).
#[must_use]
pub const fn is_trivial_long(value: u64) -> bool {
    let top = value as i64 >> 55;
    value == 0 || (top != 0 && top != -1)
}

/// CVT.S.D (table 7-14).
pub const CVT_S_D: u64 = 2;
