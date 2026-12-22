//! Blocks: the steps from an address up to a branch and its delay slot, found once with their pairs and cycles, and run again
//! without fetching, pairing or timing. Our own. The recompiler (`n64-rsp-jit`) times its code with the same rules
//! ([`crate::recompile::plan_step`]), and runs in place of blocks where it has code.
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
use crate::run::{QUIET, SIGNAL};
use crate::{Bus, Rsp};

/// The most steps in a block. A longer run of instructions goes on in the next block.
const LONGEST: usize = 32;
/// Steps that can be kept at once. When they are all used, all blocks are forgotten.
const ROOM: usize = 4096;
/// Instructions in IMEM.
const COUNT: usize = 1024;

/// A step that was found ahead. The pipeline after it is apart, in [`Blocks::pipelines`], as it is only needed where a block is left.
#[derive(Clone, Copy, Debug, Default)]
struct Planned {
    first: Op,
    second: Op,
    /// [`PAIRED`] and the others, and how many of its instructions have [`UNSEEN`] in the lowest bits.
    flags: u8,
    /// Its cycles, if no branch was taken before it.
    cycles: u8,
    first_word: u32,
    second_word: u32,
}

/// How many of a step's instructions have [`UNSEEN`]: 0 to 2.
const UNSEEN_COUNT: u8 = 3;
/// There are two.
const PAIRED: u8 = 4;
/// One of them is a branch, a jump or BREAK.
const BRANCH_STEP: u8 = 8;
/// One of them can halt the RSP or start a DMA: BREAK or MTC0.
const SEEN_STEP: u8 = 16;
/// One of them can call the [`Bus`]: MFC0 or MTC0 with the RDP's registers, any other MTC0, or BREAK.
const CALL_STEP: u8 = 32;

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
    /// The pipeline after each step, if no branch was taken before it.
    pipelines: Box<[Pipeline]>,
    /// For [`Blocks::is_worth`]: the [`Blocks::generation`] in which each address was asked about.
    asked: Box<[u32]>,
    /// The first step that is not used.
    used: usize,
    /// It goes on when IMEM changes. 0 is never valid.
    generation: u32,
    /// It goes on whenever IMEM may have changed, and never wraps: [`Rsp::code_epoch`].
    pub(crate) epoch: u64,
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
            pipelines: vec![Pipeline::default(); ROOM].into_boxed_slice(),
            asked: vec![0; COUNT].into_boxed_slice(),
            used: 0,
            generation: 1,
            epoch: 0,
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
        self.epoch += 1;
        self.used = 0;
        self.resume = None;
    }

    /// Something else may have changed the program counter or the pipeline.
    #[inline(always)]
    pub(crate) fn leave(&mut self) {
        self.resume = None;
    }

    /// **Whether a block is worth running from this address, beside a recompiler:** if there is one, or the address was asked about before
    /// since IMEM last changed. The interpreter then only runs the few steps that compiled code left before a limit, and finding a block takes
    /// longer than running them once.
    #[inline]
    pub(crate) fn is_worth(&mut self, pc: u16, pipeline: &Pipeline) -> bool {
        let index = usize::from(pc >> 2) % COUNT;
        let header = &self.headers[index];
        if self.resumes(pc) || header.generation == self.generation && header.entry == *pipeline {
            return true;
        }
        core::mem::replace(&mut self.asked[index], self.generation) == self.generation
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
    pub(crate) fn run_block<const MODE: u8, B: Bus + ?Sized>(
        &mut self,
        at: u64,
        bus: &mut B,
    ) -> bool {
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
        let mut limit = at.saturating_add(1).min(self.dma.due);
        let mut n = start;
        loop {
            let Planned { first, second, flags, cycles, first_word, second_word } =
                self.blocks.steps[n];
            if MODE == QUIET
                && flags & CALL_STEP != 0
                && (self.stops_for(first, first_word, bus)
                    || flags & PAIRED != 0 && self.stops_for(second, second_word, bus))
            {
                // It stops before this step, as if the time were up just before it.
                if n > start {
                    self.pipeline = self.blocks.pipelines[n - 1];
                }
                self.blocks.resume = Some((self.scalar.pc, n, end));
                return true;
            }
            let now = self.clock;
            let mut target = self.execute_word(first, first_word, now, bus);
            if flags & PAIRED != 0 {
                // The first one is no branch, and this is no delay slot, so this only goes on to the second one.
                self.advance(None);
                target = self.execute_word(second, second_word, now, bus);
            }
            self.wait.unseen = self.wait.unseen.wrapping_add(u32::from(flags & UNSEEN_COUNT));
            // Only a delay slot after a branch that was taken changes the pipeline here, so it has to be there first.
            let delayed = self.scalar.delay;
            if delayed {
                self.pipeline = self.blocks.pipelines[n];
            }
            let cycles = u32::from(cycles) + self.advance(target);
            self.clock = now.saturating_add(u64::from(cycles));
            n += 1;
            // The pipeline is only seen where a loop that waits is checked, and after the block.
            if flags & BRANCH_STEP != 0 && self.scalar.delay && self.scalar.next_pc < self.scalar.pc
            {
                if !delayed {
                    self.pipeline = self.blocks.pipelines[n - 1];
                }
                self.arrive::<MODE, B>(limit, bus);
            }
            if flags & SEEN_STEP != 0 {
                if self.status.halted {
                    if !delayed {
                        self.pipeline = self.blocks.pipelines[n - 1];
                    }
                    return false;
                }
                limit = at.saturating_add(1).min(self.dma.due);
                // It stops right after a signal: as if the time were up.
                if MODE == SIGNAL && self.wait.signal.is_some() {
                    limit = 0;
                }
            }
            if self.clock >= limit || n == end {
                if !delayed {
                    self.pipeline = self.blocks.pipelines[n - 1];
                }
                if n < end {
                    self.blocks.resume = Some((self.scalar.pc, n, end));
                }
                return false;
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
            let seen = |instruction: &Instruction| matches!(instruction.op, Op::Break | Op::Mtc0);
            let call = |instruction: &Instruction| {
                seen(instruction) || instruction.op == Op::Mfc0 && instruction.word >> 11 & 8 != 0
            };
            self.blocks.steps[start + length] = Planned {
                first: first.op,
                second: second.op,
                flags: u8::from(first.has(UNSEEN))
                    + u8::from(paired && second.has(UNSEEN))
                    + if paired { PAIRED } else { 0 }
                    + if flags & BRANCH != 0 { BRANCH_STEP } else { 0 }
                    + if seen(&first) || paired && seen(&second) { SEEN_STEP } else { 0 }
                    + if call(&first) || paired && call(&second) { CALL_STEP } else { 0 },
                cycles: cycles as u8,
                first_word: first.word,
                second_word: second.word,
            };
            self.blocks.pipelines[start + length] = pipeline;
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
