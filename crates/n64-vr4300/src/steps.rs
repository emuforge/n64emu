//! **Rounds of a loop in which values only move by a fixed step.** A game that waits for a time reads Count again and again, and an idle loop
//! can count its rounds. Such a round is not the same as the one before, but it can be known how each one differs from it.
//!
//! **What is shown.** One round is followed, instruction by instruction, and each value has its step beside it: what it moves by from one round
//! to the next. In round `n` after this one, the value is `value + n * step`. At the start, the steps are what the round before moved each register and
//! each word of the data cache by, and Count's is half the cycles of a round. Each instruction then gives the step of its result:
//!
//! - Sums, moves and shifts give a step, as they are linear.
//! - A comparison, and anything else that is not linear, gives the same in each round only as long as its operands stay on the same side of something.
//!   That is so for a number of rounds, and the least of these numbers is the [`Steps::bound`].
//! - Floating point numbers that are made from such a value have their own way to a bound ([`floats`]).
//! - What gives neither is [`Value::Unknown`]. **It may not decide anything:** an address, a branch, what goes to the bus, to CP0 or to CP1.
//!
//! At the end of the round, each value that the round used from before it has to have moved by its step, with the same step as at the start. Then the next
//! round is the same in all that decides where it goes and how long it takes, and so on, as long as the bound allows, by induction. A value that the round
//! writes before it reads it does not matter: it is written again in the next round before anything reads it. So after some rounds were passed, one
//! more is always run, inside of the bound, and it leaves these values as they would have been.
//!
//! **Some values do not move by a step, and decide nothing** ([`made`]). Which ones these are is found from two rounds that moved them by different steps, and then one more
//! round is followed, in which nothing is said of what these values are. They may only become what the same few instructions give from them in each round.
//!
//! Anything that is not covered here ends the look at the loop, and it is run as usual.

mod floats;
mod made;

use crate::cache::DataCache;
use crate::cop0::register;
use crate::cop1::Cop1;
use crate::instruction::Instruction;
use crate::processor::{Registers, Vr4300};
use crate::space::Segment;
use crate::{Size, alu};
use floats::{Floats, Half};
use made::{Id, Made, Operand, Operation};

/// HI and LO, after the general registers.
const HI: usize = 32;
const LO: usize = 33;
/// How many registers there are here.
const REGISTERS: usize = 34;
/// How many words of the data cache are followed at most.
const CELLS: usize = 160;

/// How a value differs from round to round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    /// It moves by this, modulo 2^64.
    Step(u64),
    /// It is what this gives in each round.
    Made(Id),
    /// Bits of a floating point number.
    Float(Half),
    /// Nothing is known of it in later rounds.
    Unknown,
}

/// It is the same in each round.
const SAME: Value = Value::Step(0);

/// Where a value is: a register, or a word of the data cache after all of them.
type Place = u16;
/// The first word's place.
const WORDS: Place = 64;

/// The values that did not move by the same step in two rounds.
#[derive(Clone, Debug, Default)]
pub struct Wild {
    /// One bit for each register.
    registers: u64,
    /// Words of the data cache.
    words: Vec<u16>,
}

/// A word of the data cache, or two of them that hold one value.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The first word's place in the cache.
    at: u16,
    wide: bool,
    /// The round used what it had before.
    used: bool,
    /// What it had at the start of the round, and its step then. Only for one that was used.
    start: u64,
    start_step: u64,
    value: Value,
}

/// A line of the data cache as it was at the start of the round before.
#[derive(Clone, Copy, Debug, Default)]
pub struct Line {
    /// The line's number.
    pub line: u16,
    /// Its tag.
    pub tag: u32,
    /// Its words.
    pub words: [u32; 4],
}

/// Something that moves by a step in each round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moving {
    /// A general register, or HI and LO after them.
    Register(u8, u64),
    /// A word of the data cache.
    Word(u16, u32),
    /// Two words that hold one value.
    Double(u16, u64),
}

/// What moves in each round.
#[derive(Clone, Debug, Default)]
pub struct Moves {
    steps: Vec<Moving>,
    made: Made,
    /// The numbers of CP1, if a round uses one that the round before made.
    floats: Option<Floats>,
    /// For how many rounds after the one that was followed it is certain.
    pub rounds: u64,
}

/// A round that is being followed.
#[derive(Clone, Debug)]
pub struct Steps {
    /// The registers at its start, and by what the round before moved them.
    start: [u64; REGISTERS],
    start_step: [u64; REGISTERS],
    values: [Value; REGISTERS],
    /// The registers whose value from before the round was used, and those that were written, one bit for each.
    used: u64,
    written: u64,
    cells: Vec<Cell>,
    /// The lines that the round before wrote to, as they were before it.
    before: Vec<Line>,
    wild: Wild,
    made: Made,
    floats: Floats,
    /// What Count moves by.
    count: u64,
    /// For how many rounds everything goes the same way, with this one.
    bound: u64,
    failed: bool,
    /// The instruction that was looked at last: its number and its address.
    last: (u64, u64),
}

/// A register's value, or HI or LO.
const fn value_in(registers: &Registers, n: usize) -> u64 {
    match n {
        HI => registers.hi,
        LO => registers.lo,
        _ => registers.general[n],
    }
}

fn registers(processor: &Vr4300) -> [u64; REGISTERS] {
    std::array::from_fn(|n| value_in(&processor.registers, n))
}

/// Two words of the data cache as one value.
fn double(words: &[u32]) -> u64 {
    u64::from(words[0]) << 32 | u64::from(words[1])
}

impl Steps {
    /// Follows the round that begins now. `before` has the registers a round ago, and `lines` what the round since then wrote to, as it was before.
    /// `cycles` is how long that round was. It is even if the loop reads Count.
    pub fn new(
        processor: &Vr4300,
        (before, cop1): (&Registers, &Cop1),
        lines: &[Line],
        cycles: u64,
        wild: Wild,
    ) -> Self {
        let start = registers(processor);
        let start_step: [u64; REGISTERS] =
            std::array::from_fn(|n| start[n].wrapping_sub(value_in(before, n)));
        let mut made = Made::default();
        let values = std::array::from_fn(|n| {
            if wild.registers >> n & 1 != 0 {
                made.start(n as Place).map_or(Value::Unknown, Value::Made)
            } else {
                Value::Step(start_step[n])
            }
        });
        Self {
            start,
            start_step,
            values,
            used: 0,
            written: 0,
            cells: Vec::new(),
            before: lines.to_vec(),
            wild,
            made,
            floats: Floats::new(&processor.cop1, cop1),
            count: cycles / 2,
            bound: u64::MAX,
            failed: false,
            last: (0, 0),
        }
    }

    /// **After a round that was no wait: which values moved by another step than in the round before.** `lines` is what the round that was followed wrote to, as it was
    /// before. Nothing if there are none, or if they were known for this round.
    pub fn wild(&self, processor: &Vr4300, lines: &[Line]) -> Option<Wild> {
        if self.wild.registers != 0 || !self.wild.words.is_empty() {
            return None;
        }
        let mut wild = Wild::default();
        for (n, now) in registers(processor).into_iter().enumerate() {
            let differs = now != self.start[n].wrapping_add(self.start_step[n]);
            wild.registers |= u64::from(differs) << n;
        }
        for line in lines {
            for (n, &middle) in line.words.iter().enumerate() {
                let at = usize::from(line.line) * 4 + n;
                let now = processor.data.words[at];
                let old = self.before.iter().find(|old| old.line == line.line);
                let old = old.map_or(middle, |old| old.words[n]);
                if now.wrapping_sub(middle) != middle.wrapping_sub(old) {
                    wild.words.push(at as u16);
                }
            }
        }
        (wild.registers != 0 || !wild.words.is_empty()).then_some(wild)
    }

    /// Whether something was seen that this does not cover, or something decides that changes at once.
    pub const fn has_failed(&self) -> bool {
        self.failed || self.bound < 3
    }

    /// The round is over. What moves in each one, and for how many rounds after it that is certain. Nothing if it is not certain for any.
    pub fn finish(&self, processor: &Vr4300, before: &Cop1) -> Option<Moves> {
        if self.has_failed() {
            return None;
        }
        let bound = self.bound.min(self.floats.finish(&processor.cop1, before)?);
        let (mut moving, mut made) = (Vec::new(), self.made.clone());
        for (n, now) in registers(processor).into_iter().enumerate() {
            let is_new = self.written >> n & 1 != 0 && self.used >> n & 1 == 0;
            if is_new {
                continue;
            }
            if self.wild.registers >> n & 1 != 0 {
                let id = Self::made(&mut made, now, self.values[n])?;
                made.result(n as Place, id);
                continue;
            }
            let step = self.start_step[n];
            if self.values[n] != Value::Step(step) || now != self.start[n].wrapping_add(step) {
                return None;
            }
            if step != 0 {
                moving.push(Moving::Register(n as u8, step));
            }
        }
        for cell in self.cells.iter().filter(|cell| cell.used) {
            let words = &processor.data.words;
            let at = usize::from(cell.at);
            if !cell.wide && self.wild.words.contains(&cell.at) {
                let now = alu::word(words[at].into());
                let id = Self::made(&mut made, now, cell.value)?;
                made.result(WORDS + cell.at, id);
                continue;
            }
            let (step, same) = if cell.wide {
                let moved = cell.start.wrapping_add(cell.start_step);
                (cell.start_step, double(&words[at..at + 2]) == moved)
            } else {
                let moved = (cell.start as u32).wrapping_add(cell.start_step as u32);
                (cell.start_step, words[at] == moved)
            };
            if cell.value != Value::Step(step) || !same {
                return None;
            }
            match (step, cell.wide) {
                (0, _) => {}
                (_, true) => moving.push(Moving::Double(cell.at, step)),
                (_, false) => moving.push(Moving::Word(cell.at, step as u32)),
            }
        }
        (bound > 2).then(|| Moves {
            steps: moving,
            made: made.only_needed(),
            floats: self.floats.is_carried().then(|| self.floats.clone()),
            rounds: bound - 1,
        })
    }

    /// A value that has this at the end of the round, as something that is made in each one.
    fn made(made: &mut Made, now: u64, value: Value) -> Option<Id> {
        match value {
            Value::Made(id) => Some(id),
            Value::Step(step) => made.moves(now, step),
            Value::Float(_) | Value::Unknown => None,
        }
    }

    /// What an operation makes of two values. If any of it is not known, the result is not.
    fn make(&mut self, operation: Operation, (a, x): (u64, Value), (b, y): (u64, Value)) -> Value {
        let id = Self::made(&mut self.made, a, x).and_then(|x| {
            let y = Self::made(&mut self.made, b, y)?;
            self.made.by(operation, x, y)
        });
        id.map_or(Value::Unknown, Value::Made)
    }

    /// This loop is not covered.
    pub const fn fail(&mut self) {
        self.failed = true;
    }

    // Bounds

    /// `value` moves by `step` in each round, without a carry, and everything holds while it is from `low` to `high`, as it is now.
    fn stays(&mut self, value: i128, step: u64, low: i128, high: i128) {
        debug_assert!((low..=high).contains(&value));
        let step = i128::from(step as i64);
        let rounds = match step {
            0 => return,
            1.. => (high - value) / step,
            _ => (value - low) / -step,
        };
        let rounds = u64::try_from(rounds).unwrap_or(u64::MAX).saturating_add(1);
        self.bound = self.bound.min(rounds);
    }

    /// The step of a 32-bit result, whose sign is extended: it holds while there is no carry to its sign.
    fn word(&mut self, result: u64, step: u64) -> Value {
        let step = alu::word(step);
        let value = i128::from(result as i64);
        self.stays(value, step, i32::MIN.into(), i32::MAX.into());
        Value::Step(step)
    }

    /// Something that is the same as long as the upper bits of a value are, without the lowest `by`.
    fn upper(&mut self, value: u64, step: u64, by: u32) {
        if step != 0 && by < 64 {
            let low = value >> by << by;
            self.stays(value.into(), step, low.into(), (low | !(u64::MAX << by)).into());
        }
    }

    /// `a < b`, with or without a sign.
    fn less(&mut self, (a, x): (u64, Value), (b, y): (u64, Value), signed: bool) -> Value {
        let (Value::Step(x), Value::Step(y)) = (x, y) else { return Value::Unknown };
        if x == 0 && y == 0 {
            return SAME;
        }
        let (low, high) =
            if signed { (i64::MIN.into(), i64::MAX.into()) } else { (0, i128::from(u64::MAX)) };
        let real = |value: u64| if signed { i128::from(value as i64) } else { i128::from(value) };
        let (a, b) = (real(a), real(b));
        self.stays(a, x, low, high);
        self.stays(b, y, low, high);
        let (x, y) = (i128::from(x as i64), i128::from(y as i64));
        let (apart, step) = (a - b, x - y);
        // How long the difference has the same sign, where 0 is not less
        let rounds = match step {
            0 => return SAME,
            1.. if apart < 0 => (-1 - apart) / step,
            ..0 if apart >= 0 => apart / -step,
            _ => return SAME,
        };
        let rounds = u64::try_from(rounds).unwrap_or(u64::MAX).saturating_add(1);
        self.bound = self.bound.min(rounds);
        SAME
    }

    /// Whether two values are the same decides something.
    fn equal(&mut self, (a, x): (u64, Value), (b, y): (u64, Value)) {
        let (Value::Step(x), Value::Step(y)) = (x, y) else { return self.fail() };
        let (apart, step) = (a.wrapping_sub(b) as i64, x.wrapping_sub(y));
        match apart {
            0 => self.stays(0, step, 0, 0),
            1.. => self.stays(apart.into(), step, 1, i64::MAX.into()),
            _ => self.stays(apart.into(), step, i64::MIN.into(), -1),
        }
    }

    /// Something has to be the same in each round.
    fn same(&mut self, value: Value) {
        if value != SAME {
            self.fail();
        }
    }

    // Registers

    fn read(&mut self, n: usize) -> Value {
        if n == 0 {
            return SAME;
        }
        if self.written >> n & 1 == 0 {
            self.used |= 1 << n;
        }
        self.values[n]
    }

    fn write(&mut self, n: usize, value: Value) {
        if n != 0 {
            self.written |= 1 << n;
            self.values[n] = value;
        }
    }

    // The data cache

    fn find(&self, at: usize, wide: bool) -> Option<usize> {
        self.cells.iter().position(|cell| usize::from(cell.at) == at && cell.wide == wide)
    }

    fn add(&mut self, cell: Cell) {
        if self.cells.len() < CELLS {
            self.cells.push(cell);
        } else {
            self.fail();
        }
    }

    /// What two words had a round ago.
    fn old(&self, processor: &Vr4300, at: usize) -> [u32; 2] {
        let line = self.before.iter().find(|line| usize::from(line.line) == at / 4);
        let from = at & !1;
        match line {
            Some(line) => [line.words[from & 3], line.words[from & 3 | 1]],
            None => [processor.data.words[from], processor.data.words[from | 1]],
        }
    }

    /// The value that a word has at the start, and its step.
    fn first(&mut self, processor: &Vr4300, at: usize) -> (Value, u64) {
        let word = processor.data.words[at];
        let step = alu::word(word.wrapping_sub(self.old(processor, at)[at & 1]).into());
        if self.wild.words.contains(&(at as u16)) {
            let start = self.made.start(WORDS + at as Place);
            return (start.map_or(Value::Unknown, Value::Made), step);
        }
        (Value::Step(step), step)
    }

    fn load_word(&mut self, processor: &Vr4300, at: usize) -> Value {
        if let Some(cell) = self.find(at, false) {
            return self.cells[cell].value;
        }
        if let Some(cell) = self.find(at & !1, true) {
            let is_same = self.cells[cell].value == SAME;
            return if is_same { SAME } else { Value::Unknown };
        }
        let word = processor.data.words[at];
        let (value, step) = self.first(processor, at);
        let at = at as u16;
        self.add(Cell { at, wide: false, used: true, start: word.into(), start_step: step, value });
        value
    }

    fn load_double(&mut self, processor: &Vr4300, at: usize) -> Value {
        if let Some(cell) = self.find(at, true) {
            return self.cells[cell].value;
        }
        let known = self.find(at, false).is_some() || self.find(at + 1, false).is_some();
        let words = double(&processor.data.words[at..at + 2]);
        let step = words.wrapping_sub(double(&self.old(processor, at)));
        let is_wild = |at: usize| self.wild.words.contains(&(at as u16));
        if known || step == 0 || is_wild(at) || is_wild(at + 1) {
            let both = (self.load_word(processor, at), self.load_word(processor, at + 1));
            return if both == (SAME, SAME) { SAME } else { Value::Unknown };
        }
        let value = Value::Step(step);
        let at = at as u16;
        self.add(Cell { at, wide: true, used: true, start: words, start_step: step, value });
        value
    }

    fn store_word(&mut self, at: usize, value: Value) {
        let value = match value {
            Value::Step(step) => Value::Step(alu::word(step)),
            other => other,
        };
        if let Some(cell) = self.find(at & !1, true) {
            let cell = &mut self.cells[cell];
            if cell.value != SAME || value != SAME {
                cell.value = Value::Unknown;
            }
        } else if let Some(cell) = self.find(at, false) {
            self.cells[cell].value = value;
        } else {
            let at = at as u16;
            self.add(Cell { at, wide: false, used: false, start: 0, start_step: 0, value });
        }
    }

    fn store_double(&mut self, at: usize, value: Value) {
        if let Some(cell) = self.find(at, true) {
            self.cells[cell].value = value;
            return;
        }
        if value == SAME {
            self.store_word(at, SAME);
            self.store_word(at + 1, SAME);
        } else if self.find(at, false).is_some() || self.find(at + 1, false).is_some() {
            self.store_word(at, Value::Unknown);
            self.store_word(at + 1, Value::Unknown);
        } else {
            let at = at as u16;
            self.add(Cell { at, wide: true, used: false, start: 0, start_step: 0, value });
        }
    }

    /// The word of the data cache that a load or a store uses, or `None` for one that goes around it. **What the bus gives is the same each time, or
    /// the round is no wait** ([`crate::wait`]). All else that is not in the cache now is not covered.
    fn place(&mut self, processor: &Vr4300, address: u64) -> Option<usize> {
        let at = processor.cached_word(address);
        if at.is_none()
            && !matches!(processor.scratch.space.segment(address), Segment::Direct(_, false))
        {
            self.fail();
        }
        at
    }

    fn load(&mut self, processor: &Vr4300, address: u64, size: Size, signed: bool) -> Value {
        let Some(at) = self.place(processor, address) else { return SAME };
        match size {
            Size::Double => self.load_double(processor, at & !1),
            Size::Word => match self.load_word(processor, at) {
                Value::Step(0) => SAME,
                Value::Step(step) => {
                    let word = processor.data.words[at];
                    if signed {
                        return self.word(alu::word(word.into()), step);
                    }
                    self.stays(word.into(), step, 0, u32::MAX.into());
                    Value::Step(step)
                }
                value @ Value::Made(_) => self.make(Operation::Word(signed), (0, value), (0, SAME)),
                other => other,
            },
            Size::Byte | Size::Half => match self.load_word(processor, at) {
                SAME => SAME,
                _ => Value::Unknown,
            },
        }
    }

    fn store(&mut self, processor: &Vr4300, address: u64, size: Size, value: Value) {
        let Some(at) = self.place(processor, address) else { return self.same(value) };
        match size {
            Size::Double => self.store_double(at & !1, value),
            Size::Word => self.store_word(at, value),
            // The rest of the word stays as it is, so it is used
            Size::Byte | Size::Half => {
                let old = self.load_word(processor, at);
                let is_same = old == SAME && value == SAME;
                self.store_word(at, if is_same { SAME } else { Value::Unknown });
            }
        }
    }

    // Instructions

    /// The result of `a & b`, where only `a` moves.
    fn masked(&mut self, a: u64, step: u64, mask: u64) -> Value {
        if mask == 0 {
            return SAME;
        }
        if mask & mask.wrapping_add(1) == 0 {
            // The lowest bits: they move as the value does, without a carry out of them
            let low = a & !mask;
            self.stays(a.into(), step, low.into(), (low | mask).into());
            return Value::Step(step);
        }
        self.upper(a, step, mask.trailing_zeros());
        SAME
    }

    fn and(&mut self, (a, x): (u64, Value), (b, y): (u64, Value)) -> Value {
        match (x, y) {
            (SAME, SAME) => SAME,
            (Value::Step(step), SAME) => self.masked(a, step, b),
            (SAME, Value::Step(step)) => self.masked(b, step, a),
            _ => Value::Unknown,
        }
    }

    /// The result of `a | b` or `a ^ b`: a move, or two parts that have no bit in common.
    fn or(&mut self, (a, x): (u64, Value), (b, y): (u64, Value)) -> Value {
        let (value, step, other) = match (x, y) {
            (SAME, SAME) => return SAME,
            // A move
            (value @ (Value::Made(_) | Value::Float(_)), SAME) if b == 0 => return value,
            (SAME, value @ (Value::Made(_) | Value::Float(_))) if a == 0 => return value,
            (Value::Step(step), SAME) => (a, step, b),
            (SAME, Value::Step(step)) => (b, step, a),
            _ => return Value::Unknown,
        };
        if other == 0 {
            return Value::Step(step);
        }
        // The value is below the lowest bit of the other, and stays there
        let end = 1u64 << other.trailing_zeros();
        if value < end {
            self.stays(value.into(), step, 0, i128::from(end - 1));
            return Value::Step(step);
        }
        Value::Unknown
    }

    /// Shifts to the left by a number of bits that is always the same.
    fn left(&mut self, result: u64, step: Value, by: u32, wide: bool) -> Value {
        match step {
            SAME => SAME,
            Value::Step(step) if wide => Value::Step(step << by),
            Value::Step(step) => self.word(result, step << by),
            _ => Value::Unknown,
        }
    }

    /// Shifts to the right, with or without a sign.
    fn right(&mut self, value: u64, step: Value, by: u32, signed: bool, wide: bool) -> Value {
        let step = match step {
            SAME => return SAME,
            Value::Step(step) => step,
            _ => return Value::Unknown,
        };
        // What is shifted, as a number
        let (number, low, high) = match (wide, signed) {
            (true, true) => (i128::from(value as i64), i64::MIN.into(), i64::MAX.into()),
            (true, false) => (i128::from(value), 0, i128::from(u64::MAX)),
            // A register whose upper bits are not its sign is not covered
            (false, _) if alu::word(value) != value || alu::word(step) != step => {
                return Value::Unknown;
            }
            (false, true) => (i128::from(value as i64), i32::MIN.into(), i32::MAX.into()),
            // Without a sign, a carry to the sign's place would change the upper bits of the register, which are not used
            (false, false) => (i128::from(value as u32), 0, i128::from(u32::MAX)),
        };
        let step = if wide { step } else { alu::word(step) };
        if step & !(u64::MAX << by) == 0 {
            self.stays(number, step, low, high);
            let step = (step as i64 >> by) as u64;
            return if wide {
                Value::Step(step)
            } else {
                let result = alu::word((number >> by) as u64);
                self.word(result, step)
            };
        }
        // The same as long as nothing is carried into what is left
        let floor = number >> by << by;
        self.stays(number, step, floor.max(low), (floor + (1 << by) - 1).min(high));
        SAME
    }

    /// HI and LO of a multiplication. `a` moves, and `b` does not.
    fn multiply(&mut self, function: u32, a: u64, step: u64, b: u64) -> (Value, Value) {
        let result = match function {
            0x18 => alu::mult(a, b),
            0x19 => alu::multu(a, b),
            0x1C => alu::dmult(a, b),
            _ => alu::dmultu(a, b),
        };
        if function >= 0x1C {
            return (Value::Unknown, Value::Step(step.wrapping_mul(b)));
        }
        // Only a register that has a 32-bit number is covered
        if alu::word(a) != a || alu::word(b) != b {
            return (Value::Unknown, Value::Unknown);
        }
        let lo = self.word(result.lo, step.wrapping_mul(b));
        (Value::Unknown, lo)
    }

    /// Follows the current instruction, before it is run.
    pub fn follow(&mut self, processor: &Vr4300) {
        // One that needs more time is looked at again, and comes here again
        let place = (processor.instructions, processor.pipe.pc);
        if self.failed || place == self.last {
            return;
        }
        self.last = place;
        let i = Instruction(processor.pipe.word);
        let (rs, rt) = (processor.get(i.rs()), processor.get(i.rt()));
        let (signed, unsigned) = (i.signed(), i.unsigned());
        let calculates = made::operation(i).map(|(operation, a, b, to)| {
            let operand = |operand| match operand {
                Operand::Register(n) => (processor.get(n), self.values[n]),
                Operand::Number(number) => (number, SAME),
            };
            (operation, operand(a), operand(b), to)
        });
        match i.opcode() {
            0x00 => self.special(i, rs, rt),
            // Branches on a sign, and traps
            0x01 => {
                let value = self.read(i.rs());
                match i.rt() {
                    0..=3 | 0x10..=0x13 => {
                        if self.less((rs, value), (0, SAME), true) == Value::Unknown {
                            self.fail();
                        }
                    }
                    _ => self.same(value),
                }
                if i.rt() >= 0x10 {
                    self.write(31, SAME);
                }
            }
            0x02 => {}
            0x03 => self.write(31, SAME),
            0x04 | 0x05 | 0x14 | 0x15 => {
                let (a, b) = (self.read(i.rs()), self.read(i.rt()));
                self.equal((rs, a), (rt, b));
            }
            // BLEZ and BGTZ: whether 0 is less
            0x06 | 0x07 | 0x16 | 0x17 => {
                let value = self.read(i.rs());
                if self.less((0, SAME), (rs, value), true) == Value::Unknown {
                    self.fail();
                }
            }
            // ADDI and DADDI can raise an exception
            0x08 | 0x18 => {
                let value = self.read(i.rs());
                self.same(value);
                self.write(i.rt(), SAME);
            }
            0x09 => {
                let result = alu::word(rs.wrapping_add(signed));
                let value = self.read(i.rs());
                let value = self.sum(result, value, SAME, false, false);
                self.write(i.rt(), value);
            }
            0x0A | 0x0B => {
                let value = self.read(i.rs());
                let result = self.less((rs, value), (signed, SAME), i.opcode() == 0x0A);
                self.write(i.rt(), result);
            }
            0x0C => {
                let value = self.read(i.rs());
                let result = self.and((rs, value), (unsigned, SAME));
                self.write(i.rt(), result);
            }
            0x0D | 0x0E => {
                let value = self.read(i.rs());
                let result = self.or((rs, value), (unsigned, SAME));
                self.write(i.rt(), result);
            }
            0x0F => self.write(i.rt(), SAME),
            0x10 => self.system(processor, i),
            0x11 => self.float(processor, i, rt),
            0x19 => {
                let value = self.read(i.rs());
                let value = self.sum(0, value, SAME, false, true);
                self.write(i.rt(), value);
            }
            0x20..=0x21 | 0x23..=0x25 | 0x27 | 0x31 | 0x35 | 0x37 => self.loads(processor, i, rs),
            0x28 | 0x29 | 0x2B | 0x39 | 0x3D | 0x3F => self.stores(processor, i, rs),
            // Loads and stores of parts, and all else
            _ => self.fail(),
        }
        if let Some((operation, a, b, to)) = calculates
            && self.values[to] == Value::Unknown
        {
            self.values[to] = self.make(operation, a, b);
        }
    }

    /// A sum or a difference of two values.
    fn sum(&mut self, result: u64, x: Value, y: Value, minus: bool, wide: bool) -> Value {
        match (x, y) {
            (Value::Step(x), Value::Step(y)) => {
                let step = if minus { x.wrapping_sub(y) } else { x.wrapping_add(y) };
                if wide || step == 0 { Value::Step(step) } else { self.word(result, step) }
            }
            _ => Value::Unknown,
        }
    }

    fn loads(&mut self, processor: &Vr4300, i: Instruction, rs: u64) {
        let base = self.read(i.rs());
        self.same(base);
        let address = processor.address(rs, i.signed());
        let size = match i.opcode() {
            0x20 | 0x24 => Size::Byte,
            0x21 | 0x25 => Size::Half,
            0x23 | 0x27 | 0x31 => Size::Word,
            _ => Size::Double,
        };
        let value = self.load(processor, address, size, i.opcode() != 0x27);
        if matches!(i.opcode(), 0x31 | 0x35) {
            let fr = processor.has_wide_floats();
            let wide = i.opcode() == 0x35;
            let bits = match processor.cached_word(address) {
                Some(at) if wide => double(&processor.data.words[at & !1..][..2]),
                Some(at) => processor.data.words[at].into(),
                None => 0,
            };
            let half = self.for_float(bits, value, wide);
            if wide {
                self.floats.write_double(i.rt(), fr, half);
            } else {
                self.floats.write_half(i.rt(), fr, half);
            }
        } else {
            self.write(i.rt(), value);
        }
    }

    fn stores(&mut self, processor: &Vr4300, i: Instruction, rs: u64) {
        let base = self.read(i.rs());
        self.same(base);
        let address = processor.address(rs, i.signed());
        let size = match i.opcode() {
            0x28 => Size::Byte,
            0x29 => Size::Half,
            0x2B | 0x39 => Size::Word,
            _ => Size::Double,
        };
        let fr = processor.has_wide_floats();
        let value = match i.opcode() {
            0x39 => Self::from_float(self.floats.read_half(i.rt(), fr)),
            0x3D => Self::from_float(self.floats.read_double(i.rt(), fr)),
            _ => self.read(i.rt()),
        };
        self.store(processor, address, size, value);
    }

    /// CP0's instructions. Reads of Random, and those of the TLB, are effects that no wait may have.
    fn system(&mut self, processor: &Vr4300, i: Instruction) {
        match i.rs() {
            0 | 1 if i.rd() == register::COUNT => {
                // It can be read some cycles later than now, after an interlock
                let count = i128::from(processor.system(register::COUNT) as i64);
                let high = i128::from(i32::MAX) - 1000;
                if count > high {
                    return self.fail();
                }
                self.stays(count, self.count, i32::MIN.into(), high);
                self.write(i.rt(), Value::Step(self.count));
            }
            0 | 1 => self.write(i.rt(), SAME),
            4 | 5 => {
                let value = self.read(i.rt());
                self.same(value);
            }
            _ => {}
        }
    }

    fn special(&mut self, i: Instruction, rs: u64, rt: u64) {
        let function = i.function();
        let (a, b, d) = (i.rs(), i.rt(), i.rd());
        let value = match function {
            // Shifts, by a number in the instruction or in a register
            0x00 | 0x02 | 0x03 | 0x04 | 0x06 | 0x07 | 0x14 | 0x16 | 0x17 | 0x38 | 0x3A | 0x3B
            | 0x3C | 0x3E | 0x3F => {
                let wide = function >= 0x14;
                let step = self.read(b);
                let by = if matches!(function, 0x04 | 0x06 | 0x07 | 0x14 | 0x16 | 0x17) {
                    if self.read(a) != SAME {
                        return self.write(d, Value::Unknown);
                    }
                    rs as u32 & if wide { 63 } else { 31 }
                } else {
                    i.sa() | if wide { (function & 4) << 3 } else { 0 }
                };
                match function & 3 {
                    0 => {
                        let result = if wide { rt << by } else { alu::sll(rt, by) };
                        self.left(result, step, by, wide)
                    }
                    kind => self.right(rt, step, by, kind == 3, wide),
                }
            }
            0x08 | 0x09 => {
                let target = self.read(a);
                self.same(target);
                if function == 0x08 {
                    return;
                }
                SAME
            }
            // SYNC
            0x0F => return,
            0x10 => self.read(HI),
            0x12 => self.read(LO),
            0x11 | 0x13 => {
                let value = self.read(a);
                return self.write(if function == 0x11 { HI } else { LO }, value);
            }
            0x18..=0x1F => return self.multiply_or_divide(function, (rs, a), (rt, b)),
            // ADD, SUB, DADD and DSUB can raise an exception, and the traps too
            0x20 | 0x22 | 0x2C | 0x2E | 0x30..=0x34 | 0x36 => {
                let (x, y) = (self.read(a), self.read(b));
                self.same(x);
                self.same(y);
                if function >= 0x30 {
                    return;
                }
                SAME
            }
            0x21 | 0x23 | 0x2D | 0x2F => {
                let (x, y) = (self.read(a), self.read(b));
                let minus = matches!(function, 0x23 | 0x2F);
                let result = if minus { rs.wrapping_sub(rt) } else { rs.wrapping_add(rt) };
                self.sum(alu::word(result), x, y, minus, function >= 0x2D)
            }
            0x24 => {
                let (x, y) = (self.read(a), self.read(b));
                self.and((rs, x), (rt, y))
            }
            0x25 | 0x26 => {
                let (x, y) = (self.read(a), self.read(b));
                self.or((rs, x), (rt, y))
            }
            0x27 => match (self.read(a), self.read(b)) {
                (SAME, SAME) => SAME,
                _ => Value::Unknown,
            },
            0x2A | 0x2B => {
                let (x, y) = (self.read(a), self.read(b));
                self.less((rs, x), (rt, y), function == 0x2A)
            }
            _ => return self.fail(),
        };
        self.write(d, value);
    }

    fn multiply_or_divide(&mut self, function: u32, (rs, a): (u64, usize), (rt, b): (u64, usize)) {
        let (x, y) = (self.read(a), self.read(b));
        let (mut hi, mut lo) = match (x, y) {
            (SAME, SAME) => (SAME, SAME),
            _ if function & 2 != 0 => (Value::Unknown, Value::Unknown),
            (Value::Step(step), SAME) => self.multiply(function, rs, step, rt),
            (SAME, Value::Step(step)) => self.multiply(function, rt, step, rs),
            _ => (Value::Unknown, Value::Unknown),
        };
        for (value, is_hi) in [(&mut hi, true), (&mut lo, false)] {
            if *value == Value::Unknown {
                *value = self.make(Operation::Multiplied(function, is_hi), (rs, x), (rt, y));
            }
        }
        self.write(HI, hi);
        self.write(LO, lo);
    }

    // CP1

    /// The bits of a register for CP1. They are 64, or the lower 32.
    fn for_float(&mut self, bits: u64, value: Value, wide: bool) -> Half {
        match value {
            SAME => Half::Same,
            Value::Float(half) => half,
            Value::Step(step) => {
                let (bits, step) =
                    if wide { (bits, step) } else { (alu::word(bits), alu::word(step)) };
                self.floats.integer(bits as i64, step as i64, wide).unwrap_or(Half::Unknown)
            }
            _ => Half::Unknown,
        }
    }

    const fn from_float(half: Half) -> Value {
        match half {
            Half::Same => SAME,
            half => Value::Float(half),
        }
    }

    fn float(&mut self, processor: &Vr4300, i: Instruction, rt: u64) {
        let fr = processor.has_wide_floats();
        match i.rs() {
            // MFC1 and DMFC1. What a number's bits are as an integer is not followed any further
            0 => {
                let half = self.floats.read_half(i.rd(), fr);
                self.write(i.rt(), if half == Half::Same { SAME } else { Value::Unknown });
            }
            1 => {
                let both = self.floats.read_double(i.rd(), fr);
                self.write(i.rt(), if both == Half::Same { SAME } else { Value::Unknown });
            }
            2 => {
                self.floats.control();
                self.write(i.rt(), SAME);
            }
            4 => {
                let value = self.read(i.rt());
                let half = self.for_float(rt, value, false);
                self.floats.write_half(i.rd(), fr, half);
            }
            5 => {
                let value = self.read(i.rt());
                let half = self.for_float(rt, value, true);
                self.floats.write_double(i.rd(), fr, half);
            }
            6 => {
                self.floats.control();
                let value = self.read(i.rt());
                self.same(value);
            }
            8 => {
                if !self.floats.has_condition() {
                    self.fail();
                }
            }
            format => {
                let registers = [i.rd(), i.rt(), i.sa() as usize];
                let what = (format as u32, i.function());
                if self.floats.follow(&processor.cop1, fr, what, registers).is_none() {
                    self.fail();
                }
            }
        }
    }
}

impl Registers {
    /// A register, or HI or LO.
    const fn at(&mut self, n: usize) -> &mut u64 {
        match n {
            HI => &mut self.hi,
            LO => &mut self.lo,
            n => &mut self.general[n & 31],
        }
    }
}

impl Vr4300 {
    /// Where the data cache has the word at an address, if a load finds it there at once.
    fn cached_word(&self, address: u64) -> Option<usize> {
        let is_there = self.hits(address, 0) || self.hits_user::<false>(address, 0);
        is_there.then_some((address >> 2 & 2047) as usize)
    }

    /// Moves all of it on by some rounds. `left` is for how many rounds it was still certain before that.
    pub(crate) fn move_all(&mut self, moves: &Moves, left: u64, rounds: u64) {
        let first = moves.rounds - left + 1;
        let now = |at: Place| match at {
            WORDS.. => alu::word(self.data.words[usize::from(at - WORDS)].into()),
            _ => value_in(&self.registers, at.into()),
        };
        let made =
            if moves.made.is_empty() { Vec::new() } else { moves.made.after(first, rounds, now) };
        if let Some(floats) = &moves.floats {
            floats.leave(first + rounds - 1, &mut self.cop1.registers);
        }
        for &what in &moves.steps {
            self.move_on(what, rounds);
        }
        for (to, value) in made {
            if to >= WORDS {
                self.data.words[usize::from(to - WORDS)] = value as u32;
            } else {
                *self.registers.at(to.into()) = value;
            }
        }
    }

    /// Moves something on by some rounds.
    fn move_on(&mut self, moving: Moving, rounds: u64) {
        match moving {
            Moving::Register(n, step) => {
                let by = step.wrapping_mul(rounds);
                let value = self.registers.at(n.into());
                *value = value.wrapping_add(by);
            }
            Moving::Word(at, step) => {
                let word = &mut self.data.words[usize::from(at)];
                *word = word.wrapping_add(step.wrapping_mul(rounds as u32));
            }
            Moving::Double(at, step) => {
                let at = usize::from(at);
                let value = double(&self.data.words[at..at + 2]);
                let value = value.wrapping_add(step.wrapping_mul(rounds));
                self.data.words[at] = (value >> 32) as u32;
                self.data.words[at + 1] = value as u32;
            }
        }
    }
}

const _: () = assert!(DataCache::EMPTY.words.len() == 2048);
