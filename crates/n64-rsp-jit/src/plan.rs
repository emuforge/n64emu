//! **What a unit is made of:** its nodes, each the steps from a place (a [key](crate::key)) up to a branch and its delay slot, or up to a
//! step that has to be the interpreter's. Each step is timed and paired when compiling, by the interpreter's own rules
//! ([`n64_rsp::recompile::plan_step`]), from the pipeline that the key has. Our own.
//!
//! **Which steps are the interpreter's** ([`is_contact`]): those that can call the console (the bus) or halt: BREAK, MTC0 to the DMA's
//! lengths, SP_STATUS or the RDP's registers, and MFC0 from the RDP's registers. A node ends before such a step, and the unit leaves
//! there: the interpreter runs it, with the console, and calls compiled code again after it. A branch whose delay slot is such a step, or
//! another branch, is left to the interpreter with its delay slot. A place whose first step is the interpreter's has no node.

use std::collections::{HashMap, HashSet};

use n64_rsp::decode::{BRANCH, Instruction, Op, UNSEEN};
use n64_rsp::pipeline::Pipeline;
use n64_rsp::recompile::plan_step;
use n64_rsp::transfer::Memory;

use crate::key;

/// The most steps in a node; a longer run goes on in the next node.
pub const LONGEST: usize = 32;

/// One step of a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// Where its first instruction is.
    pub pc: u16,
    /// The first instruction.
    pub first: Instruction,
    /// The second one, beside it.
    pub second: Option<Instruction>,
    /// Its cycles, as [`n64_rsp::recompile::Planned`] has them.
    pub cycles: u32,
    /// How many of its instructions have [`UNSEEN`].
    pub unseen: u32,
    /// The pipeline after it, if no branch was taken before it.
    pub after: Pipeline,
}

impl Step {
    /// Where the next step is, without a branch.
    #[must_use]
    pub fn next_pc(&self) -> u16 {
        (self.pc + if self.second.is_some() { 8 } else { 4 }) & 0xfff
    }

    /// The branch or jump of the step, if it has one, and its address.
    #[must_use]
    pub fn branch(&self) -> Option<(Instruction, u16)> {
        if self.first.has(BRANCH) {
            Some((self.first, self.pc))
        } else {
            self.second
                .filter(|second| second.has(BRANCH))
                .map(|second| (second, (self.pc + 4) & 0xfff))
        }
    }
}

/// Where a branch goes when it is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// An address known when compiling.
    Known(u16),
    /// The address in a register (JR, JALR).
    Register,
}

/// How a node ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It goes on at this key without a branch: the node was full, or the next step is the interpreter's.
    Fall(u64),
    /// Its last two steps are a branch and its delay slot.
    Branch {
        /// Where it goes when taken.
        target: Target,
        /// Whether it is always taken (J, JAL, JR, JALR).
        always: bool,
    },
}

/// A node: the steps from a key on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Its key.
    pub key: u64,
    /// Its steps: at least one.
    pub steps: Vec<Step>,
    /// How it ends.
    pub end: End,
    /// **The words of IMEM that planning it read,** by their addresses: each step's, the next one where pairing was looked at, and those
    /// of a step after it that it ended before. Code made from it is right wherever IMEM has these words.
    pub read: Vec<u16>,
}

impl Node {
    /// The cycles from its start to the start of its last step: **if fewer cycles than this are left, a step of it would start at or after
    /// the limit,** so the node is not entered then.
    #[must_use]
    pub fn before_last(&self) -> u32 {
        self.steps[..self.steps.len() - 1].iter().map(|step| step.cycles).sum()
    }

    /// The cycles of all of its steps, without the one more of a delay slot after a branch that is taken.
    #[must_use]
    pub fn cycles(&self) -> u32 {
        self.steps.iter().map(|step| step.cycles).sum()
    }

    /// The keys where it goes on in another node, when they are known when compiling.
    #[must_use]
    pub fn successors(&self) -> Vec<u64> {
        let last = self.steps[self.steps.len() - 1];
        match self.end {
            End::Fall(next) => vec![next],
            End::Branch { target, always } => {
                let mut next = Vec::new();
                if let Target::Known(target) = target
                    && let Some(key) = key::encode(target, &last.after.jumped(target))
                {
                    next.push(key);
                }
                if !always && let Some(key) = key::encode(last.next_pc(), &last.after) {
                    next.push(key);
                }
                next
            }
        }
    }
}

/// **Whether a step is the interpreter's:** it can call the console or halt. See the module's docs.
#[must_use]
pub fn is_contact(instruction: &Instruction) -> bool {
    let register = instruction.word >> 11 & 15;
    match instruction.op {
        Op::Break => true,
        Op::Mtc0 => matches!(register, 2..=4 | 8..),
        Op::Mfc0 => register >= 8,
        _ => false,
    }
}

/// Whether a step that was planned is the interpreter's.
fn step_is_contact(first: &Instruction, second: Option<&Instruction>) -> bool {
    is_contact(first) || second.is_some_and(is_contact)
}

/// Where a branch goes, and whether it is always taken.
fn target(branch: &Instruction, pc: u16) -> (Target, bool) {
    let word = branch.word;
    match branch.op {
        Op::J | Op::Jal => (Target::Known((word << 2 & 0xfff) as u16), true),
        Op::Jr | Op::Jalr => (Target::Register, true),
        _ => {
            let offset = (i32::from(word as u16 as i16) << 2).cast_unsigned();
            (Target::Known((u32::from(pc) + 4).wrapping_add(offset) as u16 & 0xfff), false)
        }
    }
}

/// **The node at a key,** or `None` if its first step is the interpreter's (or the key's address is no multiple of 4).
#[must_use]
pub fn node(imem: &Memory, at: u64) -> Option<Node> {
    let (start, mut pipeline) = key::decode(at);
    if start & 3 != 0 {
        return None;
    }
    let mut pc = start;
    let mut steps = Vec::new();
    let mut end = None;
    let mut read = Vec::new();
    // What `plan_step` reads: the word, and the next one when it looks at pairing.
    let reads = |read: &mut Vec<u16>, pc: u16, pipeline: &Pipeline, first: &Instruction| {
        read.push(pc & 0xffc);
        if !pipeline.single && !first.has(BRANCH) {
            read.push(pc.wrapping_add(4) & 0xffc);
        }
    };
    while steps.len() < LONGEST {
        let before = pipeline;
        let planned = plan_step(imem, pc, &mut pipeline);
        let step = Step {
            pc,
            first: planned.first,
            second: planned.second,
            cycles: planned.cycles,
            unseen: u32::from(planned.first.has(UNSEEN))
                + u32::from(planned.second.is_some_and(|second| second.has(UNSEEN))),
            after: pipeline,
        };
        let here = key::encode(pc, &before)?;
        reads(&mut read, pc, &before, &step.first);
        if step_is_contact(&step.first, step.second.as_ref()) {
            end = Some(End::Fall(here));
            break;
        }
        if let Some((branch, branch_pc)) = step.branch() {
            let mut slot_pipeline = pipeline;
            let slot_pc = step.next_pc();
            let slot_before = slot_pipeline;
            let slot = plan_step(imem, slot_pc, &mut slot_pipeline);
            reads(&mut read, slot_pc, &slot_before, &slot.first);
            if slot.second.is_some()
                || slot.first.has(BRANCH)
                || step_is_contact(&slot.first, slot.second.as_ref())
            {
                end = Some(End::Fall(here));
                break;
            }
            steps.push(step);
            steps.push(Step {
                pc: slot_pc,
                first: slot.first,
                second: None,
                cycles: slot.cycles,
                unseen: u32::from(slot.first.has(UNSEEN)),
                after: slot_pipeline,
            });
            let (target, always) = target(&branch, branch_pc);
            end = Some(End::Branch { target, always });
            break;
        }
        steps.push(step);
        pc = step.next_pc();
    }
    let end = match end {
        Some(end) => end,
        None => End::Fall(key::encode(pc, &pipeline)?),
    };
    read.sort_unstable();
    read.dedup();
    (!steps.is_empty()).then_some(Node { key: at, steps, end, read })
}

/// The most nodes in a unit. Places past them are left to other runs, as exits.
pub const MOST_NODES: usize = 4096;

/// **A unit's nodes:** all that can be reached from its entries by branches and jumps whose targets are known when compiling, up to
/// [`MOST_NODES`]. The first ones are those of the entries, in their order; an entry whose first step is the interpreter's has none.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// The nodes.
    pub nodes: Vec<Node>,
    /// Each node by its key.
    pub by_key: HashMap<u64, usize>,
    /// The keys whose first step is the interpreter's, that were found.
    pub interpreter: HashSet<u64>,
}

impl Plan {
    /// The words of IMEM that all of its nodes were planned from ([`Node::read`]), one bit for each of the 1024.
    #[must_use]
    pub fn read(&self) -> [u64; 16] {
        let mut words = [0u64; 16];
        for node in &self.nodes {
            for &at in &node.read {
                let word = usize::from(at >> 2) & 1023;
                words[word / 64] |= 1 << (word % 64);
            }
        }
        words
    }
}

/// Plans a unit with these entries.
#[must_use]
pub fn unit(imem: &Memory, entries: &[u64]) -> Plan {
    beside(imem, entries, &HashSet::new())
}

/// **Plans a piece of a unit** with these entries, beside other pieces that have entries at the keys `known`: code that goes on at
/// such a key leaves for it, and is not planned here again (but where it is one of `entries`).
#[must_use]
pub fn beside(imem: &Memory, entries: &[u64], known: &HashSet<u64>) -> Plan {
    let mut plan = Plan::default();
    let mut queue: Vec<u64> = entries.to_vec();
    let mut at = 0;
    while at < queue.len() {
        let key = queue[at];
        at += 1;
        if plan.by_key.contains_key(&key)
            || plan.interpreter.contains(&key)
            || at > entries.len() && known.contains(&key)
        {
            continue;
        }
        if plan.nodes.len() >= MOST_NODES {
            break;
        }
        match node(imem, key) {
            Some(node) => {
                queue.extend(node.successors());
                plan.by_key.insert(key, plan.nodes.len());
                plan.nodes.push(node);
            }
            None => {
                plan.interpreter.insert(key);
            }
        }
    }
    plan
}
