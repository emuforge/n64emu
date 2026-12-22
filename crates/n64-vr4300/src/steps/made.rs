//! **Values that do not move by a step, and decide nothing,** as those of a game that draws random numbers while it waits.
//!
//! What such a value becomes in a round follows from what it and others were at the start of the round, through a few instructions that only calculate. These are kept
//! as [`Operation`]s, and to pass a round is to do them, without the rest of the loop. They use the interpreter's arithmetic ([`crate::alu`]).

use super::Place;
use crate::alu;
use crate::instruction::Instruction;

/// How many operands and results a round may have.
const NODES: usize = 96;

/// A place in [`Made::nodes`].
pub type Id = u16;

/// What an instruction calculates from `a` and `b`. Shifts have what is shifted in `a`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Add(bool),
    Subtract(bool),
    And,
    Or,
    Xor,
    Nor,
    Less,
    LessUnsigned,
    /// The kind is the lowest two bits of the function.
    Shift(u32, bool),
    /// HI, or LO with `false`, of the instruction with this function.
    Multiplied(u32, bool),
    /// The lower 32 bits, with or without a sign.
    Word(bool),
}

impl Operation {
    fn of(self, a: u64, b: u64) -> u64 {
        let result = |wide: bool, value: u64| if wide { value } else { alu::word(value) };
        match self {
            Self::Add(wide) => result(wide, a.wrapping_add(b)),
            Self::Subtract(wide) => result(wide, a.wrapping_sub(b)),
            Self::And => a & b,
            Self::Or => a | b,
            Self::Xor => a ^ b,
            Self::Nor => !(a | b),
            Self::Less => u64::from((a as i64) < b as i64),
            Self::LessUnsigned => u64::from(a < b),
            Self::Shift(0, false) => alu::sll(a, b as u32),
            Self::Shift(2, false) => alu::srl(a, b as u32),
            Self::Shift(_, false) => alu::sra(a, b as u32),
            Self::Shift(0, true) => a << (b & 63),
            Self::Shift(2, true) => a >> (b & 63),
            Self::Shift(_, true) => (a as i64 >> (b & 63)) as u64,
            Self::Multiplied(function, hi) => {
                let both = match function {
                    0x18 => alu::mult(a, b),
                    0x19 => alu::multu(a, b),
                    0x1A => alu::div(a, b),
                    0x1B => alu::divu(a, b),
                    0x1C => alu::dmult(a, b),
                    0x1D => alu::dmultu(a, b),
                    0x1E => alu::ddiv(a, b),
                    _ => alu::ddivu(a, b),
                };
                if hi { both.hi } else { both.lo }
            }
            Self::Word(true) => alu::word(a),
            Self::Word(false) => a & 0xFFFF_FFFF,
        }
    }
}

/// An operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Register(usize),
    Number(u64),
}

/// The operation of an instruction that only calculates one result, its operands, and where the result goes. Multiplications and divisions, which have two, are not here.
pub fn operation(i: Instruction) -> Option<(Operation, Operand, Operand, usize)> {
    use Operand::{Number, Register};
    let (rs, rt) = (Register(i.rs()), Register(i.rt()));
    let immediate = |operation, number| Some((operation, rs, Number(number), i.rt()));
    match i.opcode() {
        0x00 => {}
        0x09 | 0x19 => return immediate(Operation::Add(i.opcode() == 0x19), i.signed()),
        0x0A => return immediate(Operation::Less, i.signed()),
        0x0B => return immediate(Operation::LessUnsigned, i.signed()),
        0x0C => return immediate(Operation::And, i.unsigned()),
        0x0D => return immediate(Operation::Or, i.unsigned()),
        0x0E => return immediate(Operation::Xor, i.unsigned()),
        _ => return None,
    }
    let function = i.function();
    let operation = match function {
        0x00 | 0x02 | 0x03 | 0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => {
            let wide = function >= 0x38;
            let by = i.sa() | if wide { (function & 4) << 3 } else { 0 };
            let shift = Operation::Shift(function & 3, wide);
            return Some((shift, rt, Number(by.into()), i.rd()));
        }
        0x04 | 0x06 | 0x07 | 0x14 | 0x16 | 0x17 => {
            return Some((Operation::Shift(function & 3, function >= 0x14), rt, rs, i.rd()));
        }
        0x21 | 0x2D => Operation::Add(function == 0x2D),
        0x23 | 0x2F => Operation::Subtract(function == 0x2F),
        0x24 => Operation::And,
        0x25 => Operation::Or,
        0x26 => Operation::Xor,
        0x27 => Operation::Nor,
        0x2A => Operation::Less,
        0x2B => Operation::LessUnsigned,
        _ => return None,
    };
    Some((operation, rs, rt, i.rd()))
}

#[derive(Clone, Copy, Debug)]
enum Node {
    /// What a register or a word had at the start of the round. A word has its sign extended.
    Start(Place),
    /// What it is in the round that was followed, and what it moves by in each one after it.
    Moves(u64, u64),
    By(Operation, Id, Id),
}

/// The operations of a round, and where their results go.
#[derive(Clone, Debug, Default)]
pub struct Made {
    /// Each one comes after its operands.
    nodes: Vec<Node>,
    results: Vec<(Place, Id)>,
}

impl Made {
    fn add(&mut self, node: Node) -> Option<Id> {
        if self.nodes.len() == NODES {
            return None;
        }
        self.nodes.push(node);
        Some(self.nodes.len() as Id - 1)
    }

    pub fn start(&mut self, place: Place) -> Option<Id> {
        self.add(Node::Start(place))
    }

    pub fn moves(&mut self, value: u64, step: u64) -> Option<Id> {
        self.add(Node::Moves(value, step))
    }

    pub fn by(&mut self, operation: Operation, a: Id, b: Id) -> Option<Id> {
        self.add(Node::By(operation, a, b))
    }

    /// Where a round leaves a result.
    pub fn result(&mut self, place: Place, id: Id) {
        self.results.push((place, id));
    }

    pub const fn is_empty(&self) -> bool {
        self.results.is_empty()
    }

    /// Without what no result needs.
    pub fn only_needed(mut self) -> Self {
        let mut needed = vec![false; self.nodes.len()];
        for &(_, id) in &self.results {
            needed[usize::from(id)] = true;
        }
        for n in (0..self.nodes.len()).rev() {
            if let (true, Node::By(_, a, b)) = (needed[n], self.nodes[n]) {
                needed[usize::from(a)] = true;
                needed[usize::from(b)] = true;
            }
        }
        let mut places = Vec::with_capacity(needed.len());
        let mut next = 0;
        for &is_needed in &needed {
            places.push(next);
            next += Id::from(is_needed);
        }
        let place = |id: Id| places[usize::from(id)];
        let kept = self.nodes.iter().zip(&needed).filter(|(_, needed)| **needed);
        self.nodes = kept
            .map(|(&node, _)| match node {
                Node::By(operation, a, b) => Node::By(operation, place(a), place(b)),
                node => node,
            })
            .collect();
        for (_, id) in &mut self.results {
            *id = place(*id);
        }
        self
    }

    /// What the results are after some rounds. `first` is the number of the first one, where the round that was followed is 0, and `now` gives what is in a place.
    /// Each place that a round starts from is a result too.
    pub fn after(&self, first: u64, rounds: u64, now: impl Fn(Place) -> u64) -> Vec<(Place, u64)> {
        let mut state: Vec<_> = self.results.iter().map(|&(at, _)| (at, now(at))).collect();
        let index = |place| state.iter().position(|&(at, _)| at == place).unwrap_or(0);
        // A start has the place of its result here
        let nodes: Vec<_> =
            self.nodes
                .iter()
                .map(|&node| {
                    if let Node::Start(at) = node { Node::Start(index(at) as Place) } else { node }
                })
                .collect();
        let mut values = vec![0; nodes.len()];
        for round in 0..rounds {
            let round = first.wrapping_add(round);
            for (n, &node) in nodes.iter().enumerate() {
                values[n] = match node {
                    Node::Start(at) => state[usize::from(at)].1,
                    Node::Moves(value, step) => value.wrapping_add(step.wrapping_mul(round)),
                    Node::By(operation, a, b) => {
                        operation.of(values[usize::from(a)], values[usize::from(b)])
                    }
                };
            }
            for (to, &(at, id)) in state.iter_mut().zip(&self.results) {
                let value = values[usize::from(id)];
                to.1 = if at >= super::WORDS { alu::word(value) } else { value };
            }
        }
        state
    }
}
