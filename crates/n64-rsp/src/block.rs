//! Blocks: the steps from an address up to a branch and its delay slot, found once with their pairs and cycles, and run again
//! without fetching, pairing or timing. Our own (step A of the plan for a recompiler, `docs/hw/rsp.md`).
//!
//! **Why it is the same as running each step:** which instructions run beside each other, and how many cycles a step takes, only
//! depend on the instructions and on the pipeline's state before the step ([`crate::pipeline`]). So a block is kept for an
//! address *and* the pipeline's state at its start, and it is found again only when both are the same. Its first step is never a delay
//! slot, so no step in it but the last one comes after a jump. The one thing that is only known when it runs is whether the branch
//! is taken: then the delay slot takes a cycle more, as in [`Rsp::run_to`]'s own steps, which is done the same way here.
//!
//! A block is forgotten when IMEM changes anywhere, as all are then. None of this is in a state, and no result depends on it.
//! [`Rsp::set_plain_steps`] runs each step in the plain way, for comparing.

use crate::decode::{BRANCH, Instruction, Op, UNSEEN};
use crate::pipeline::{Pipeline, Step};
use crate::{Bus, Rsp};

/// The most steps in a block. A longer run of instructions goes on in the next block.
const LONGEST: usize = 32;
/// Steps that can be kept at once. When they are all used, all blocks are forgotten.
const ROOM: usize = 4096;
/// Instructions in IMEM.
const COUNT: usize = 1024;

/// A step that was found ahead.
#[derive(Clone, Copy, Debug, Default)]
struct Planned {
    first: Op,
    second: Op,
    /// Whether there are two.
    paired: bool,
    /// Whether one of them is a branch, a jump or BREAK.
    branch: bool,
    /// How many of them have [`UNSEEN`].
    unseen: u8,
    /// Its cycles, if no branch was taken before it.
    cycles: u8,
    first_word: u32,
    second_word: u32,
    /// The pipeline after it, if no branch was taken before it.
    pipeline: Pipeline,
}

/// Where a block is, and what it is for.
#[derive(Clone, Copy, Debug, Default)]
struct Header {
    /// It is only valid with the same [`Blocks::generation`].
    generation: u32,
    /// The pipeline at its start.
    entry: Pipeline,
    /// Its steps, in [`Blocks::steps`].
    start: u16,
    length: u8,
}

/// The blocks that were found. All of them can be forgotten at any time.
pub(crate) struct Blocks {
    headers: Box<[Header]>,
    steps: Box<[Planned]>,
    /// The first step that is not used.
    used: usize,
    /// It goes on when IMEM changes. 0 is never valid.
    generation: u32,
    /// Each step runs in the plain way, for comparing.
    pub(crate) plain: bool,
    /// Where a block was left before its end, as the time was up: the address, the step in [`Blocks::steps`] that comes next, and
    /// the block's end. The RSP goes on there, also in a delay slot, as nothing else has changed since: a step that is not in a
    /// block, an access, a loaded state or a change of IMEM forgets it.
    resume: Option<(u16, usize, usize)>,
}

impl Default for Blocks {
    fn default() -> Self {
        Self {
            headers: vec![Header::default(); COUNT].into_boxed_slice(),
            steps: vec![Planned::default(); ROOM].into_boxed_slice(),
            used: 0,
            generation: 1,
            plain: false,
            resume: None,
        }
    }
}

/// A copy has none of them, as they can always be found again.
impl Clone for Blocks {
    fn clone(&self) -> Self {
        Self { plain: self.plain, ..Self::default() }
    }
}

/// It says nothing about the state.
impl PartialEq for Blocks {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Blocks {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Blocks")
    }
}

impl Blocks {
    /// IMEM changed, or something else that they rest on.
    #[inline]
    pub(crate) fn forget(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.used = 0;
        self.resume = None;
    }

    /// Something else may have changed the program counter or the pipeline.
    #[inline(always)]
    pub(crate) fn leave(&mut self) {
        self.resume = None;
    }

    /// Whether the RSP goes on in a block that it left at this address.
    #[inline(always)]
    pub(crate) fn resumes(&self, pc: u16) -> bool {
        self.resume.is_some_and(|(at, ..)| at == pc)
    }
}

impl Rsp {
    /// Runs each step in the plain way, if `true`, so that the result can be compared. It is not in a state.
    pub fn set_plain_steps(&mut self, plain: bool) {
        self.blocks.plain = plain;
    }

    /// Runs steps of the block that starts here, as [`Rsp::run_to`] would run them one by one, up to `at` and not at or after the DMA row's
    /// end. The program is not in a delay slot, or goes on in a block that it left there, and its address is a multiple of 4. At least
    /// the first step runs.
    #[inline(never)]
    pub(crate) fn run_block<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        let (start, end) = match self.blocks.resume.take() {
            Some((pc, next, end)) if pc == self.scalar.pc => (next, end),
            _ => {
                let index = usize::from(self.scalar.pc >> 2) % COUNT;
                let header = self.blocks.headers[index];
                let header = if header.generation == self.blocks.generation
                    && header.entry == self.pipeline
                {
                    header
                } else {
                    self.plan(index)
                };
                let start = usize::from(header.start);
                (start, start + usize::from(header.length))
            }
        };
        for n in start..end {
            let step = self.blocks.steps[n];
            let now = self.clock;
            let mut target = self.execute_word(step.first, step.first_word, now, bus);
            if step.paired {
                self.advance(target);
                target = self.execute_word(step.second, step.second_word, now, bus);
            }
            self.wait.unseen = self.wait.unseen.wrapping_add(u32::from(step.unseen));
            self.pipeline = step.pipeline;
            let cycles = u32::from(step.cycles) + self.advance(target);
            self.clock = now.saturating_add(u64::from(cycles));
            if step.branch && self.scalar.delay && self.scalar.next_pc < self.scalar.pc {
                self.arrive(at.saturating_add(1).min(self.dma.due), bus);
            }
            if self.status.halted || self.clock > at || self.clock >= self.dma.due {
                if n + 1 < end && !self.status.halted {
                    self.blocks.resume = Some((self.scalar.pc, n + 1, end));
                }
                return;
            }
        }
    }

    /// Finds the block that starts at this instruction with the pipeline as it is, and keeps it.
    #[cold]
    #[inline(never)]
    fn plan(&mut self, index: usize) -> Header {
        if self.blocks.used + LONGEST > ROOM {
            self.blocks.forget();
        }
        let start = self.blocks.used;
        let mut pipeline = self.pipeline;
        let mut pc = (index * 4) as u16;
        let mut length = 0;
        let mut after_branch = false;
        while length < LONGEST {
            let first = self.fetch(pc);
            let mut step = Step::default();
            step.issue(&first);
            let mut second = Instruction::default();
            let mut paired = false;
            if !pipeline.single && !first.has(BRANCH) {
                let next = self.fetch((pc + 4) & 0xfff);
                if first.pairs_with(&next) {
                    step.issue(&next);
                    second = next;
                    paired = true;
                }
            }
            let flags = first.flags | second.flags;
            let cycles = pipeline.finish(&step);
            self.blocks.steps[start + length] = Planned {
                first: first.op,
                second: second.op,
                paired,
                branch: flags & BRANCH != 0,
                unseen: u8::from(first.has(UNSEEN)) + u8::from(paired && second.has(UNSEEN)),
                cycles: cycles as u8,
                first_word: first.word,
                second_word: second.word,
                pipeline,
            };
            length += 1;
            pc = (pc + if paired { 8 } else { 4 }) & 0xfff;
            // The delay slot was the last one.
            if after_branch {
                break;
            }
            after_branch = flags & BRANCH != 0;
        }
        self.blocks.used += length;
        let header = Header {
            generation: self.blocks.generation,
            entry: self.pipeline,
            start: start as u16,
            length: length as u8,
        };
        self.blocks.headers[index] = header;
        header
    }
}
