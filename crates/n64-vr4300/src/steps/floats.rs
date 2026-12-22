//! **Floating point numbers that are made from a value that moves by a step,** as a game makes seconds from Count and compares them with how long it wants
//! to wait.
//!
//! Such a number does not move by a step, as it is rounded. But each operation here is **monotone** in the operand that moves, also after rounding, while the
//! other one stays the same. So all of them together are, from the integer on. What decides something is then the same up to some round, and is
//! not the same again after it, so that round is found by halving, with the same arithmetic that the instructions use ([`crate::arithmetic`]). In every round up to it:
//!
//! - each number is a normal one with the same sign, so nothing overflows, and no operation ends early or traps. For a multiplication, which ends early with a power of two,
//!   the exponent is the same too;
//! - each comparison with a number that stays the same has the same result.
//!
//! A round can begin between the instructions that make a number and those that use it. Such a number is what the round before left in the register ([`Made::Before`]).
//!
//! What the numbers are in the last round comes from that round, which is run as usual. The flag for inexact results has to be set already, so
//! that it does not matter which round sets it.

use crate::arithmetic::{self as fpu, Flags, Mode, Outcome as Answer};
use crate::cop1::Cop1;
use crate::timing;

/// How many numbers a round may make.
const NODES: usize = 48;
/// How many rounds are looked at, at the most.
const FURTHEST: u64 = 1 << 36;

/// What is known of 32 bits of a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    /// They are the same in each round.
    Same,
    /// They were something else in the round before, and nothing used them yet.
    Changed,
    /// They are this part of a number that moves.
    Part(u16, Part),
    /// Nothing is known of them in later rounds.
    Unknown,
}

/// A part of a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// All of a single or of a word.
    Single,
    /// The lower and the upper half of a double or a long.
    Low,
    High,
}

/// An operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operand {
    Number(u16),
    Same(u64),
}

/// How a number is made.
#[derive(Clone, Copy, Debug)]
enum Made {
    /// From an integer register: what it is in the round that is followed, and its step.
    Integer(i64, i64),
    /// By an instruction with this function from numbers in this format, with the rounding of that time.
    By(u32, u32, Operand, Operand, Mode),
    /// By the round before, which left it in this half of a register, and in the upper one of the same register too if it is wide.
    /// `Some(true)` if it is used as an integer.
    Before(usize, Option<bool>),
}

#[derive(Clone, Copy, Debug)]
struct Number {
    made: Made,
    /// It has 64 bits.
    wide: bool,
}

/// The registers of CP1, and the numbers in them.
#[derive(Clone, Debug)]
pub struct Floats {
    /// The registers at the start of the round.
    start: [u64; 32],
    /// The lower half of each register, and then the upper ones.
    halves: [Half; 64],
    /// Those whose value from before the round was used, and those that were written.
    used: u64,
    written: u64,
    numbers: Vec<Number>,
    /// Comparisons of a number with one that stays the same, of 64 or 32 bits.
    compared: Vec<(u16, u64)>,
    /// The condition bit.
    condition: Half,
    /// CFC1 or CTC1 was there.
    controls: bool,
}

/// What an instruction with this format and function makes.
fn compute(format: u32, function: u32, a: u64, b: u64, mode: Mode) -> Option<u64> {
    let single = |answer: Answer<u32>| (u64::from(answer.bits), answer.flags);
    let double = |answer: Answer<u64>| (answer.bits, answer.flags);
    let (x, y) = (a as u32, b as u32);
    let (bits, flags) = match (format, function) {
        (16, 0) => single(fpu::add_s(x, y, mode)),
        (16, 1) => single(fpu::sub_s(x, y, mode)),
        (16, 2) => single(fpu::mul_s(x, y, mode)),
        (16, 3) => single(fpu::div_s(x, y, mode)),
        (16, 5) => single(fpu::abs_s(x)),
        (16, 7) => single(fpu::neg_s(x)),
        (16, 33) => double(fpu::cvt_d_s(x)),
        (17, 0) => double(fpu::add_d(a, b, mode)),
        (17, 1) => double(fpu::sub_d(a, b, mode)),
        (17, 2) => double(fpu::mul_d(a, b, mode)),
        (17, 3) => double(fpu::div_d(a, b, mode)),
        (17, 5) => double(fpu::abs_d(a)),
        (17, 7) => double(fpu::neg_d(a)),
        (17, 32) => single(fpu::cvt_s_d(a, mode)),
        (20, 32) => single(fpu::cvt_s_w(x, mode.rounding)),
        (20, 33) => double(fpu::cvt_d_w(x)),
        (21, 32) => single(fpu::cvt_s_l(a, mode.rounding)),
        (21, 33) => double(fpu::cvt_d_l(a, mode.rounding)),
        _ => return None,
    };
    (flags.0 & !Flags::INEXACT.0 == 0).then_some(bits)
}

/// Whether the result has 64 bits.
const fn is_wide(format: u32, function: u32) -> bool {
    matches!((format, function), (17, 0..=7) | (16 | 20 | 21, 33))
}

const fn is_normal(bits: u64, wide: bool) -> bool {
    if wide { timing::is_normal_double(bits) } else { timing::is_normal_single(bits as u32) }
}

/// The sign and the exponent, and whether any other bit is set.
const fn power(bits: u64, wide: bool) -> (u64, bool) {
    let place = if wide { 52 } else { 23 };
    (bits >> place, bits & ((1 << place) - 1) != 0)
}

/// Whether the first one is less, and whether the second one is.
fn order(a: u64, b: u64, wide: bool) -> (bool, bool) {
    if wide {
        let (a, b) = (f64::from_bits(a), f64::from_bits(b));
        (a < b, b < a)
    } else {
        let (a, b) = (f32::from_bits(a as u32), f32::from_bits(b as u32));
        (a < b, b < a)
    }
}

impl Floats {
    /// The registers at the start of a round, and as they were one round before.
    pub fn new(now: &Cop1, before: &Cop1) -> Self {
        let half = |n: usize| {
            let shift = n / 32 * 32;
            let (a, b) = (now.registers[n % 32] >> shift, before.registers[n % 32] >> shift);
            if a as u32 == b as u32 { Half::Same } else { Half::Changed }
        };
        Self {
            start: now.registers,
            halves: std::array::from_fn(half),
            used: 0,
            written: 0,
            numbers: Vec::new(),
            compared: Vec::new(),
            condition: Half::Same,
            controls: false,
        }
    }

    /// The place of the half that MTC1 and LWC1 use.
    const fn place(number: usize, fr: bool) -> usize {
        if fr || number & 1 == 0 { number } else { number - 1 + 32 }
    }

    /// The register that arithmetic uses.
    const fn pair(number: usize, fr: bool) -> usize {
        if fr { number } else { number & 30 }
    }

    fn read(&mut self, at: usize) -> Half {
        if self.written >> at & 1 == 0 {
            self.used |= 1 << at;
        }
        if self.halves[at] == Half::Changed {
            self.halves[at] = self.number(Made::Before(at, None), false).unwrap_or(Half::Unknown);
        }
        self.halves[at]
    }

    fn write(&mut self, at: usize, half: Half) {
        self.written |= 1 << at;
        self.halves[at] = half;
    }

    pub fn read_half(&mut self, number: usize, fr: bool) -> Half {
        self.read(Self::place(number, fr))
    }

    pub fn write_half(&mut self, number: usize, fr: bool, half: Half) {
        self.write(Self::place(number, fr), half);
    }

    /// 64 bits, as [`Part::Low`] of a number if all of it is there.
    pub fn read_double(&mut self, number: usize, fr: bool) -> Half {
        let at = Self::pair(number, fr);
        let halves = (self.halves[at], self.halves[at + 32]);
        let is_first = (self.written | self.used) & (1 << at | 1 << (at + 32)) == 0;
        if is_first && matches!(halves, (Half::Changed, _) | (_, Half::Changed)) {
            let made = self.number(Made::Before(at, None), true).unwrap_or(Half::Unknown);
            self.used |= 1 << at | 1 << (at + 32);
            self.set_double(at, made);
        }
        match (self.read(at), self.read(at + 32)) {
            (Half::Same, Half::Same) => Half::Same,
            (Half::Part(a, Part::Low), Half::Part(b, Part::High)) if a == b => {
                Half::Part(a, Part::Low)
            }
            _ => Half::Unknown,
        }
    }

    pub fn write_double(&mut self, number: usize, fr: bool, value: Half) {
        let at = Self::pair(number, fr);
        self.written |= 1 << at | 1 << (at + 32);
        self.set_double(at, value);
    }

    fn set_double(&mut self, at: usize, value: Half) {
        let high = match value {
            Half::Part(number, Part::Low) => Half::Part(number, Part::High),
            Half::Part(..) => Half::Unknown,
            half => half,
        };
        let low = if high == Half::Unknown { Half::Unknown } else { value };
        self.halves[at] = low;
        self.halves[at + 32] = high;
    }

    /// An integer that moves by a step comes to CP1. `None` is a round with too many numbers.
    pub fn integer(&mut self, value: i64, step: i64, wide: bool) -> Option<Half> {
        self.number(Made::Integer(value, step), wide)
    }

    fn number(&mut self, made: Made, wide: bool) -> Option<Half> {
        if self.numbers.len() == NODES {
            return None;
        }
        self.numbers.push(Number { made, wide });
        let part = if wide { Part::Low } else { Part::Single };
        Some(Half::Part(self.numbers.len() as u16 - 1, part))
    }

    pub const fn control(&mut self) {
        self.controls = true;
    }

    /// Whether the condition bit is the same in each round.
    pub fn has_condition(&self) -> bool {
        self.condition == Half::Same
    }

    /// Follows an instruction with a format. `None` when it is not covered.
    pub fn follow(
        &mut self,
        cop1: &Cop1,
        fr: bool,
        (format, function): (u32, u32),
        [fs, ft, fd]: [usize; 3],
    ) -> Option<()> {
        let wide = matches!(format, 17 | 21);
        let get = |floats: &mut Self, number: usize| {
            if wide { floats.read_double(number, fr) } else { floats.read(Self::pair(number, fr)) }
        };
        let has_two = matches!(function, 0..=3 | 48..=63);
        let a = get(self, fs);
        let b = if has_two { get(self, ft) } else { Half::Same };
        // MOV
        if function == 6 && matches!(format, 16 | 17) {
            if wide {
                self.write_double(fd, fr, a);
            } else {
                self.write(Self::pair(fd, fr), a);
            }
            return Some(());
        }
        let makes_wide = match function {
            // To L and to W
            8..=11 | 37 => true,
            12..=15 | 36 => false,
            _ => is_wide(format, function),
        };
        let result = if (a, b) == (Half::Same, Half::Same) {
            Half::Same
        } else {
            let bits = |number: usize| {
                let bits = cop1.registers[Self::pair(number, fr)];
                if wide { bits } else { bits & 0xFFFF_FFFF }
            };
            // Integers are only converted, and only they are
            let converts = matches!(format, 20 | 21);
            let mut is_right = |n: u16| match &mut self.numbers[usize::from(n)].made {
                Made::Integer(..) => converts,
                Made::By(..) => !converts,
                Made::Before(_, is_integer) => *is_integer.get_or_insert(converts) == converts,
            };
            let mut operand = |half, number| match half {
                Half::Same => Some(Operand::Same(bits(number))),
                Half::Part(n, Part::Single) if !wide && is_right(n) => Some(Operand::Number(n)),
                Half::Part(n, Part::Low) if wide && is_right(n) => Some(Operand::Number(n)),
                _ => None,
            };
            let (a, b) = (operand(a, fs)?, operand(b, ft)?);
            // With two numbers that move, it is not monotone. What stays the same is an ordinary number
            match (has_two, a, b) {
                (false, ..) => {}
                (true, Operand::Number(_), Operand::Same(x))
                | (true, Operand::Same(x), Operand::Number(_))
                    if is_normal(x, wide)
                        || matches!(function, 0 | 1 | 48..)
                            && x << if wide { 1 } else { 33 } == 0 => {}
                _ => return None,
            }
            if function >= 48 {
                match (a, b) {
                    (Operand::Number(n), Operand::Same(x))
                    | (Operand::Same(x), Operand::Number(n)) => self.compared.push((n, x)),
                    _ => return None,
                }
                self.condition = Half::Same;
                return Some(());
            }
            // Conversions to integers and square roots are not covered
            if !matches!(function, 0..=3 | 5 | 7 | 32 | 33) {
                return None;
            }
            self.number(Made::By(format, function, a, b, cop1.mode()), makes_wide)?
        };
        if function >= 48 {
            self.condition = Half::Same;
        } else if makes_wide {
            self.write_double(fd, fr, result);
        } else {
            self.write(Self::pair(fd, fr), result);
        }
        Some(())
    }

    /// The number that a round leaves in this half of a register, and in the upper one too if it is wide.
    fn left_in(&self, at: usize, wide: bool) -> Option<usize> {
        match (self.halves[at], wide) {
            (Half::Part(n, Part::Single), false) => Some(n.into()),
            (Half::Part(n, Part::Low), true)
                if self.halves[at + 32] == Half::Part(n, Part::High) =>
            {
                Some(n.into())
            }
            _ => None,
        }
    }

    /// The numbers in a round after the one that is followed, if each is as this module's text says, seen by itself. `None` too if one is made from what the round before
    /// left, and that from what the one before it did.
    fn at(&self, round: i64, bits: &mut Vec<u64>) -> Option<()> {
        // What is left from the round before is not needed for a number that is made in this one alone
        let mut earlier = Vec::new();
        if self.numbers.iter().any(|number| matches!(number.made, Made::Before(..))) {
            self.made_in(round - 1, None, &mut earlier)?;
        }
        self.made_in(round, Some(&earlier), bits)
    }

    /// The numbers of a round. Without those of the round before, the ones that need them are 0.
    fn made_in(&self, round: i64, earlier: Option<&[u64]>, bits: &mut Vec<u64>) -> Option<()> {
        bits.clear();
        for number in &self.numbers {
            let value = match number.made {
                Made::Integer(value, step) => {
                    let value = i128::from(value) + i128::from(step) * i128::from(round);
                    // An L with more bits is not converted
                    let limit = if number.wide { 1 << 54 } else { 1 << 31 };
                    if value == 0 || value < -limit || value >= limit {
                        return None;
                    }
                    if number.wide { value as u64 } else { u64::from(value as u32) }
                }
                // An integer is not 0, and a number is a normal one, so 0 stands for one that is not known here
                Made::Before(at, _) => match earlier {
                    Some(earlier) => {
                        let bits = earlier[self.left_in(at, number.wide)?];
                        if bits == 0 {
                            return None;
                        }
                        bits
                    }
                    None => 0,
                },
                Made::By(format, function, a, b, mode) => {
                    let get = |operand| match operand {
                        Operand::Number(n) => bits[usize::from(n)],
                        Operand::Same(bits) => bits,
                    };
                    let is_missing = |operand| matches!(operand, Operand::Number(n) if bits[usize::from(n)] == 0);
                    if is_missing(a) || is_missing(b) {
                        bits.push(0);
                        continue;
                    }
                    let made = compute(format, function, get(a), get(b), mode)?;
                    if !is_normal(made, number.wide) {
                        return None;
                    }
                    made
                }
            };
            bits.push(value);
        }
        Some(())
    }

    /// Whether all of it is in a later round as at the start, and so in all rounds between them.
    fn is_as(&self, first: &[u64], later: &[u64]) -> bool {
        self.numbers.iter().enumerate().all(|(n, number)| {
            let sign = |bits: &[u64]| bits[n] >> if number.wide { 63 } else { 31 } & 1;
            let is_same = |operand: Operand, wide: bool| match operand {
                Operand::Number(n) => {
                    let (a, b) =
                        (power(first[usize::from(n)], wide), power(later[usize::from(n)], wide));
                    a.0 == b.0 && a.1 && b.1
                }
                Operand::Same(_) => true,
            };
            let ends_early = match number.made {
                Made::By(format @ (16 | 17), 2, a, b, _) => {
                    !is_same(a, format == 17) || !is_same(b, format == 17)
                }
                _ => false,
            };
            sign(first) == sign(later) && !ends_early
        }) && self.compared.iter().all(|&(n, with)| {
            let n = usize::from(n);
            let wide = self.numbers[n].wide;
            order(first[n], with, wide) == order(later[n], with, wide)
        })
    }

    /// The round is over. For how many rounds, with this one, everything here goes the same way, if it is certain for any.
    pub fn finish(&self, now: &Cop1, before: &Cop1) -> Option<u64> {
        for at in (0..64).filter(|at| self.used >> at & 1 != 0) {
            // What the round before made is looked at below
            let is_before = |number: &Number| match number.made {
                Made::Before(from, _) => from == at || number.wide && from + 32 == at,
                _ => false,
            };
            if self.numbers.iter().any(is_before) {
                continue;
            }
            if self.halves[at] != Half::Same || !self.is_kept(now, at) {
                return None;
            }
        }
        if self.numbers.is_empty() {
            return (now.control == before.control).then_some(u64::MAX);
        }
        // The last cause comes from the last round
        let differs = (now.control ^ before.control) & !Cop1::CAUSE != 0;
        let is_inexact = before.control & u32::from(Flags::INEXACT.0) << 2 != 0;
        if self.controls || differs || !is_inexact || now.mode().enabled.intersects(Flags::INEXACT)
        {
            return None;
        }
        let (mut first, mut later) = (Vec::new(), Vec::new());
        self.at(0, &mut first)?;
        // The round before left what this one began with, and it was made in the same way
        for (number, &bits) in self.numbers.iter().zip(&first) {
            let Made::Before(at, is_integer) = number.made else { continue };
            let from = &self.numbers[self.left_in(at, number.wide)?];
            let is_right = is_integer.is_none_or(|is| is == matches!(from.made, Made::Integer(..)));
            let (low, high) = (self.start[at % 32] >> (at / 32 * 32), self.start[at % 32]);
            let start = if number.wide { high } else { low & 0xFFFF_FFFF };
            if !is_right || start != bits {
                return None;
            }
        }
        let mut holds =
            |round: u64| self.at(round as i64, &mut later).is_some() && self.is_as(&first, &later);
        if !holds(0) {
            return None;
        }
        // It holds in `good`, and not in `bad`
        let (mut good, mut bad) = (0, 1);
        while bad < FURTHEST && holds(bad) {
            (good, bad) = (bad, bad * 2);
        }
        while bad - good > 1 {
            let middle = good + (bad - good) / 2;
            *(if holds(middle) { &mut good } else { &mut bad }) = middle;
        }
        Some(good + 1)
    }

    /// Whether the next round uses a number that this one made.
    pub fn is_carried(&self) -> bool {
        self.numbers.iter().any(|number| matches!(number.made, Made::Before(..)))
    }

    /// Writes what a round leaves for the next one. It has to be one of those that are certain.
    pub fn leave(&self, round: u64, registers: &mut [u64; 32]) {
        let mut bits = Vec::new();
        let is_certain = self.at(round as i64, &mut bits).is_some();
        debug_assert!(is_certain, "round {round} is not one that was looked at");
        for number in &self.numbers {
            let Made::Before(at, _) = number.made else { continue };
            let Some(from) = self.left_in(at, number.wide) else { continue };
            let register = &mut registers[at % 32];
            *register = match (number.wide, at / 32) {
                (true, _) => bits[from],
                (false, 0) => *register >> 32 << 32 | bits[from],
                (false, _) => *register & 0xFFFF_FFFF | bits[from] << 32,
            };
        }
    }

    /// Whether 32 bits are as they were at the start.
    fn is_kept(&self, now: &Cop1, at: usize) -> bool {
        let shift = at / 32 * 32;
        (now.registers[at % 32] >> shift) as u32 == (self.start[at % 32] >> shift) as u32
    }
}
