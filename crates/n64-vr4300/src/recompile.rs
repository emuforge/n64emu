//! **What a recompiler needs of the interpreter.** The recompiler is a crate of its own (`n64-vr4300-jit`), as it needs `unsafe`
//! code. All that it does is defined here, in safe code, so that the interpreter stays the reference:
//!
//! - [`Vr4300::run_with`] runs as [`Vr4300::run`] does, but asks [`Blocks::run_block`] first at each boundary between instructions.
//! - [`Vr4300::block_entry`] says whether a block may start, and where it is.
//! - [`Vr4300::block_begin`], [`Vr4300::block_step`] and [`Vr4300::block_advance`] are the parts of the interpreter's own step that compiled code
//!   calls, so that what it does not compile is done by the same code as without it.
//! - [`layout`] has where the fields are that compiled code reads and writes itself. A block is a sequence of whole steps, so between
//!   two steps it leaves these fields as the interpreter would.
//!
//! **A block is only run where nothing can stop it:** its fixed cycles end before `limit`, which is when the interpreter would next look at
//! interrupts, the write buffer and the bus's stop. After each call that may have changed these, it looks at the limit again.

use crate::cache::{DataCache, InstructionCache};
use crate::processor::{Fault, Flow, Stage, Vr4300};
use crate::space::{KSEG0, Mode, SEGMENT};
use crate::{Bus, cop0::status};

pub use crate::instruction::{Instruction, Needs, general, pair_floats};

/// Something that can run compiled blocks.
pub trait Blocks<B: Bus> {
    /// Runs a block at the current boundary between instructions, if there is one that may run. Whether it did: if not, the
    /// interpreter runs one step. A block that did leaves the processor at a boundary, as whole steps would.
    fn run_block(&mut self, cpu: &mut Vr4300, bus: &mut B) -> bool;
}

/// Where a block can start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The current instruction's address.
    pub pc: u64,
    /// Its physical address.
    pub physical: u32,
    /// Whether addresses have 64 bits (KX), which changes how loads and stores add their offsets.
    pub wide: bool,
    /// The current instruction's word, which was fetched already.
    pub word: u32,
    /// The next one's.
    pub next_word: u32,
    /// The time.
    pub now: u64,
    /// Until when nothing has to be looked at ([`crate::processor::Scratch::limit`]).
    pub limit: u64,
}

/// The byte offsets of fields in [`Vr4300`], for compiled code that reads and writes them itself.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct Layout {
    /// `[u64; 32]`.
    pub general: usize,
    pub hi: usize,
    pub lo: usize,
    pub now: usize,
    pub instructions: usize,
    pub limit: usize,
    /// `u64`: `SEGMENT` while loads and stores in kseg0 may only look at the data cache, and 0 otherwise.
    pub direct: usize,
    pub ahead: usize,
    pub pc: usize,
    pub next: usize,
    /// `u32`.
    pub word: usize,
    /// `u32`.
    pub next_word: usize,
    /// `bool`, one byte that is 0 or 1.
    pub delayed: usize,
    pub needed: usize,
    pub waited: usize,
    pub waited_fetch: usize,
    pub after_store: usize,
    pub filled_at: usize,
    /// `[u32; 2048]`, with the first byte of a word in its highest bits.
    pub data_words: usize,
    /// `[u32; 512]`.
    pub data_tags: usize,
    /// `[u32; 4096]`: the instruction cache's words, line by line.
    pub code_words: usize,
    /// `[u32; 512]`: its tags, with the physical address from bit 12 on and [`DATA_VALID`].
    pub code_tags: usize,
    /// `[u32; 512]`: how often each line of the instruction cache was written ([`Vr4300::code_writes`]).
    pub code_writes: usize,
    /// `u32`: how many branches back the search for loops that wait leaves alone before it looks again. While it is not 0, a branch back
    /// that is taken only takes 1 from it, and adds 1 to `branches_back`.
    pub watch_skip: usize,
    /// `u64`: see `watch_skip`.
    pub branches_back: usize,
}

/// Where the fields are.
#[must_use]
pub const fn layout() -> Layout {
    use std::mem::offset_of;
    Layout {
        general: offset_of!(Vr4300, registers.general),
        hi: offset_of!(Vr4300, registers.hi),
        lo: offset_of!(Vr4300, registers.lo),
        now: offset_of!(Vr4300, now),
        instructions: offset_of!(Vr4300, instructions),
        limit: offset_of!(Vr4300, scratch.limit),
        direct: offset_of!(Vr4300, scratch.direct),
        ahead: offset_of!(Vr4300, scratch.ahead),
        pc: offset_of!(Vr4300, pipe.pc),
        next: offset_of!(Vr4300, pipe.next),
        word: offset_of!(Vr4300, pipe.word),
        next_word: offset_of!(Vr4300, pipe.next_word),
        delayed: offset_of!(Vr4300, pipe.delayed),
        needed: offset_of!(Vr4300, pipe.needed),
        waited: offset_of!(Vr4300, pipe.waited),
        waited_fetch: offset_of!(Vr4300, pipe.waited_fetch),
        after_store: offset_of!(Vr4300, pipe.after_store),
        filled_at: offset_of!(Vr4300, pipe.filled_at),
        data_words: offset_of!(Vr4300, data.words),
        data_tags: offset_of!(Vr4300, data.tags),
        code_words: offset_of!(Vr4300, code.words),
        code_tags: offset_of!(Vr4300, code.tags),
        code_writes: offset_of!(Vr4300, scratch.code_writes),
        watch_skip: offset_of!(Vr4300, scratch.watch.skip),
        branches_back: offset_of!(Vr4300, scratch.watch.counts.branches_back),
    }
}

/// The data cache's tag bits: a valid line, and one that was written to.
pub const DATA_VALID: u32 = crate::cache::VALID;
/// See [`DATA_VALID`].
pub const DATA_DIRTY: u32 = crate::cache::DIRTY;
/// Where kseg0 starts.
pub const KSEG0_BASE: u64 = KSEG0;
/// How large kseg0 is.
pub const KSEG0_SIZE: u64 = SEGMENT;

impl Vr4300 {
    /// Runs as [`Vr4300::run`] does, and lets `blocks` run a block at each boundary where it has one.
    pub fn run_with<B: Bus, R: Blocks<B>>(&mut self, bus: &mut B, until: u64, blocks: &mut R) {
        self.scratch.limit = 0;
        while self.now < self.scratch.limit || self.attend(bus, until) {
            if !blocks.run_block(self, bus) {
                self.step(bus);
            }
        }
    }

    /// Where a block could start now. Only in Kernel mode with kseg0 cached and the shortcuts on, at the start of an instruction in kseg0
    /// that is not in a delay slot, and with nothing that has to be looked at first.
    #[must_use]
    pub fn block_entry(&self) -> Option<Entry> {
        let pipe = &self.pipe;
        let offset = pipe.pc.wrapping_sub(KSEG0);
        let fine = pipe.stage == Stage::Start
            && pipe.fault == Fault::None
            && !pipe.delayed
            && pipe.next == pipe.pc.wrapping_add(4)
            && offset < self.scratch.fetch_direct
            && self.scratch.direct != 0
            && self.scratch.space.mode == Mode::Kernel
            && self.cop0.status & status::ITS == 0
            && !self.scratch.careful
            && !self.scratch.probing;
        fine.then(|| Entry {
            pc: pipe.pc,
            physical: offset as u32,
            wide: self.scratch.space.wide,
            word: pipe.word,
            next_word: pipe.next_word,
            now: self.now,
            limit: self.scratch.limit,
        })
    }

    /// Whether the instruction cache has the line of a physical address at this virtual address, and its 8 words if it has.
    #[must_use]
    pub fn cached_line(&self, address: u64, physical: u32) -> Option<&[u32; 8]> {
        let line = InstructionCache::line(address);
        self.code.has(line, physical).then(|| &self.code.words.as_chunks().0[line])
    }

    /// The start of the current instruction's EX, as the interpreter's step begins: the interlock with the instruction before. Whether it can go
    /// on: if not, time has passed, and the step has ended. **For an instruction that does not use the cycles that it has already had in EX**
    /// (all but multiplications, divisions and floating point arithmetic): these are forgotten here, as the step would after it.
    pub fn block_begin(&mut self) -> bool {
        let goes_on = self.begin();
        if goes_on {
            self.scratch.ahead = 0;
        }
        goes_on
    }

    /// One whole step of the interpreter, for an instruction that is not compiled.
    pub fn block_step<B: Bus>(&mut self, bus: &mut B) {
        self.step(bus);
    }

    /// The end of a step that ended as usual: the next instruction becomes the current one, and the one after it is fetched. `after` is where
    /// the program goes on after the next one, and `branches` says whether the current one was a branch or a jump. A branch back that is
    /// taken is looked at for a loop that waits.
    pub fn block_advance<B: Bus>(&mut self, bus: &mut B, after: u64, branches: bool) {
        self.scratch.ahead = 0;
        self.advance(bus, Flow { after, branches });
    }

    /// Whether the processor is at the start of an instruction at `pc`, with nothing that has to be looked at before `cycles` more have
    /// passed: whether a block can go on there.
    #[must_use]
    pub fn can_go_on(&self, pc: u64, cycles: u64) -> bool {
        self.pipe.pc == pc
            && self.pipe.stage == Stage::Start
            && self.pipe.fault == Fault::None
            && self.now + cycles <= self.scratch.limit
    }

    /// How often a line of the instruction cache was written, as far as a recompiler needs to know: it changes with each write of its tag
    /// or words, and when a state is loaded.
    #[must_use]
    pub const fn code_writes(&self, line: usize) -> u32 {
        self.scratch.code_writes[line & 511]
    }

    /// After a compiled branch or jump back that was taken, whose delay slot is now the current instruction: looks for a loop that waits, as
    /// the interpreter's step does. Whether the block can go on at `expected`.
    pub fn block_branched_back(&mut self, expected: u64) -> bool {
        self.branched_back();
        self.can_go_on(expected, 1)
    }

    /// The data cache's line for a virtual address, for tests of compiled code.
    #[must_use]
    pub const fn data_line(address: u64) -> usize {
        DataCache::line(address)
    }
}

impl Vr4300 {
    /// **For developers:** what differs between two processors, part by part, with the small parts written out. Empty if they are the same.
    #[must_use]
    pub fn differences(&self, other: &Self) -> String {
        let mut out = String::new();
        let mut part = |name: &str, differs: bool, show: &dyn Fn() -> String| {
            if differs {
                out.push_str(&format!("{name}: {}\n", show()));
            }
        };
        part("now", self.now != other.now, &|| format!("{} and {}", self.now, other.now));
        part("instructions", self.instructions != other.instructions, &|| {
            format!("{} and {}", self.instructions, other.instructions)
        });
        part("pipe", self.pipe != other.pipe, &|| format!("{:?}\nand {:?}", self.pipe, other.pipe));
        part("registers", self.registers != other.registers, &|| {
            let mut text = String::new();
            for number in 0..32 {
                let (a, b) = (self.registers.general[number], other.registers.general[number]);
                if a != b {
                    text.push_str(&format!("r{number} {a:X} and {b:X}; "));
                }
            }
            format!("{text} hi/lo {:X?} and {:X?}", self.hi_lo(), other.hi_lo())
        });
        part("cop0", self.cop0 != other.cop0, &|| format!("{:?}\nand {:?}", self.cop0, other.cop0));
        part("cop1", self.cop1 != other.cop1, &|| format!("{:?}\nand {:?}", self.cop1, other.cop1));
        part("buffer", self.buffer != other.buffer, &|| {
            format!("{:?}\nand {:?}", self.buffer, other.buffer)
        });
        part(
            "flags",
            (self.is_stopped, self.has_nmi) != (other.is_stopped, other.has_nmi),
            &|| "is_stopped or has_nmi".into(),
        );
        part("tlb", self.tlb != other.tlb, &|| "the TLB".into());
        part("data", self.data != other.data, &|| "the data cache".into());
        part("code", self.code != other.code, &|| "the instruction cache".into());
        out
    }
}
