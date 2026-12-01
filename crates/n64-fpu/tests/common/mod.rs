//! Values to test with, and the operations as data.
#![allow(dead_code)]

use n64_fpu::{Flags, Mode, Outcome, Rounding};

/// All rounding modes.
pub const ROUNDINGS: [Rounding; 4] =
    [Rounding::Nearest, Rounding::Zero, Rounding::Up, Rounding::Down];

/// A mode without FS and with nothing enabled.
pub fn plain(rounding: Rounding) -> Mode {
    Mode { rounding, ..Mode::default() }
}

/// A mode with FS and with nothing enabled.
pub fn flushing(rounding: Rounding) -> Mode {
    Mode { rounding, flush: true, ..Mode::default() }
}

/// An operation with two operands.
pub type Binary<T> = fn(T, T, Mode) -> Outcome<T>;

/// An operation with one operand.
pub type Unary<T> = fn(T, Mode) -> Outcome<T>;

/// The four operations with two operands, in S.
pub const BINARY_S: [(&str, Binary<u32>); 4] = [
    ("add", n64_fpu::add_s),
    ("sub", n64_fpu::sub_s),
    ("mul", n64_fpu::mul_s),
    ("div", n64_fpu::div_s),
];

/// The four operations with two operands, in D.
pub const BINARY_D: [(&str, Binary<u64>); 4] = [
    ("add", n64_fpu::add_d),
    ("sub", n64_fpu::sub_d),
    ("mul", n64_fpu::mul_d),
    ("div", n64_fpu::div_d),
];

/// The shape of a format, written down once more and not taken from the crate.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub fraction_bits: u32,
    pub exponent_bits: u32,
}

pub const S: Shape = Shape { fraction_bits: 23, exponent_bits: 8 };

pub const D: Shape = Shape { fraction_bits: 52, exponent_bits: 11 };

impl Shape {
    pub fn sign(self) -> u64 {
        1 << (self.fraction_bits + self.exponent_bits)
    }

    pub fn infinity(self) -> u64 {
        ((1 << self.exponent_bits) - 1) << self.fraction_bits
    }

    pub fn min_normal(self) -> u64 {
        1 << self.fraction_bits
    }

    pub fn fraction(self) -> u64 {
        self.min_normal() - 1
    }

    pub fn bias(self) -> i32 {
        (1 << (self.exponent_bits - 1)) - 1
    }

    /// The power of two with this exponent, which has to be a normal number.
    pub fn power(self, exponent: i32) -> u64 {
        ((exponent + self.bias()) as u64) << self.fraction_bits
    }

    pub fn is_normal(self, bits: u64) -> bool {
        let exponent = bits & self.infinity();
        exponent != 0 && exponent != self.infinity()
    }

    pub fn is_denormal(self, bits: u64) -> bool {
        bits & self.infinity() == 0 && bits & self.fraction() != 0
    }

    pub fn is_nan(self, bits: u64) -> bool {
        bits & self.infinity() == self.infinity() && bits & self.fraction() != 0
    }

    /// A NaN is a signalling one if the highest bit of its fraction is set.
    pub fn is_signaling(self, bits: u64) -> bool {
        self.is_nan(bits) && bits & (self.min_normal() >> 1) != 0
    }

    pub fn is_quiet(self, bits: u64) -> bool {
        self.is_nan(bits) && !self.is_signaling(bits)
    }

    /// Values at the edges of each kind, and around them, with both signs.
    pub fn edges(self) -> Vec<u64> {
        let top = self.min_normal() >> 1;
        let emin = 1 - self.bias();
        let precision = self.fraction_bits as i32 + 1;
        let mut values = vec![
            0,
            1,
            2,
            top,
            self.fraction(),
            self.infinity() - 1,
            self.infinity() - 2,
            self.infinity(),
            self.infinity() | 1,
            self.infinity() | (top - 1),
            self.infinity() | top,
            self.infinity() | self.fraction(),
        ];
        for exponent in [
            emin,
            emin + 1,
            emin + precision,
            emin / 2,
            emin / 2 - 1,
            -precision - 1,
            -precision,
            -precision + 1,
            -2,
            -1,
            0,
            1,
            2,
            precision - 2,
            precision - 1,
            precision,
            precision + 1,
            30,
            31,
            52,
            53,
            54,
            55,
            62,
            63,
            self.bias() / 2,
            self.bias() / 2 + 1,
            self.bias() - 1,
            self.bias(),
        ] {
            let power = self.power(exponent);
            values.extend([power, power | 1, power | top, power | self.fraction()]);
        }
        values.sort_unstable();
        values.dedup();
        let negative: Vec<u64> = values.iter().map(|value| value | self.sign()).collect();
        values.extend(negative);
        values
    }
}

/// Numbers that look random and are the same each time (the xorshift64* generator).
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 32) % limit
    }

    /// A fraction with all kinds of bits, or only a few set or clear at either end, which makes ties.
    fn fraction(&mut self, shape: Shape) -> u64 {
        let random = self.next() & shape.fraction();
        let shift = self.below(u64::from(shape.fraction_bits) + 1);
        match self.below(6) {
            0 | 1 => random,
            2 => random >> shift,
            3 => (random << shift) & shape.fraction(),
            4 => shape.fraction() ^ (random >> shift),
            _ => (shape.fraction() << shift) & shape.fraction(),
        }
    }

    /// Any bits.
    pub fn any(&mut self, shape: Shape) -> u64 {
        let sign = if self.below(2) == 0 { 0 } else { shape.sign() };
        let exponent = self.next() & shape.infinity();
        sign | exponent | self.fraction(shape)
    }

    /// A normal number.
    pub fn normal(&mut self, shape: Shape) -> u64 {
        loop {
            let bits = self.any(shape);
            if shape.is_normal(bits) {
                return bits;
            }
        }
    }

    /// Two normal numbers: any two, two with exponents that are near each other, two of the smallest or the
    /// largest, or two whose product or quotient is near the largest or smallest number.
    pub fn pair(&mut self, shape: Shape) -> (u64, u64) {
        let a = self.normal(shape);
        let b = self.normal(shape);
        let precision = i64::from(shape.fraction_bits) + 4;
        let near = self.below(2 * precision as u64) as i64 - precision;
        let exponent = ((a & shape.infinity()) >> shape.fraction_bits) as i64;
        let bias = i64::from(shape.bias());
        let choice = self.below(6);
        if choice == 5 {
            // Both are near the same end.
            let end = if near < 0 { 1 } else { 2 * bias - 2 };
            let mut near_end = |bits: u64| {
                let exponent = (end + self.below(3) as i64) as u64;
                (bits & !shape.infinity()) | (exponent << shape.fraction_bits)
            };
            return (near_end(a), near_end(b));
        }
        let wanted = match choice {
            0 | 1 => exponent + near,
            2 => bias + bias - exponent + near.signum() * bias + near / 8,
            3 => exponent + near.signum() * bias + near / 8,
            _ => return (a, b),
        };
        let wanted = wanted.clamp(1, 2 * bias) as u64;
        (a, (b & !shape.infinity()) | (wanted << shape.fraction_bits))
    }

    /// Two numbers whose product is just below the smallest normal number.
    pub fn pair_below_normal(&mut self, shape: Shape) -> (u64, u64) {
        // The product of the two significands is just below an odd power of two.
        let a = self.next() & shape.fraction() | shape.min_normal() | 1;
        let b = ((1u128 << (2 * shape.fraction_bits + 1)) / u128::from(a)) as u64;
        let exponent = -1 - self.below(shape.bias() as u64 - 2) as i32;
        let other = -shape.bias() - exponent;
        (
            (a & shape.fraction()) | shape.power(exponent),
            (b & shape.fraction()) | shape.power(other),
        )
    }
}

/// The flags of a result that was left to software.
pub const E: Flags = Flags::UNIMPLEMENTED;
/// No flags.
pub const NONE: Flags = Flags(0);
/// The flags of an overflow.
pub const OI: Flags = Flags(4 | 1);
/// The flags of an underflow.
pub const UI: Flags = Flags(2 | 1);
