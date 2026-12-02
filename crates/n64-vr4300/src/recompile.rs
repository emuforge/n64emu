//! **What a recompiler needs of the interpreter.** The recompiler is a crate of its own (`n64-vr4300-jit`, on `n64-jit`), so that this
//! crate stays free of `unsafe` code. All that it does is defined here, in safe code, so that the interpreter stays the reference:
//!
//! - [`Vr4300::run_with`] runs as [`Vr4300::run`] does, but asks [`Blocks::run_block`] first at each boundary between instructions.
//! - [`Vr4300::block_entry`] says whether compiled code may start, and where.
//! - [`Vr4300::block_step`] and [`Vr4300::block_branched_back`] are the parts of the interpreter's own step that a recompiler uses, so
//!   that what it does not compile is done by the same code as without it.
//! - [`layout`] has where the fields are that compiled code reads and writes itself, and [`Vr4300::caches`] where the caches' arrays are.
//!   Compiled code is a sequence of whole steps, so between two steps it leaves these fields as the interpreter would.
//! - [`Vr4300::set_line_owner`]: **compiled code is checked by the words that it was made from.** A recompiler that compared a line of the
//!   instruction cache with those words writes its own number for them to the line; a write that changes the line's tag or words, and loading a state, sets it to 0;
//!   a fill with the same words at the same address keeps it.
//!
//! **Compiled code only runs where nothing can stop it:** its fixed cycles end before [`Vr4300::limit`], which is when the interpreter
//! would next look at interrupts, the write buffer and the bus's stop.

use crate::cache::InstructionCache;
use crate::processor::{Fault, Stage, Vr4300};
use crate::space::{KSEG0, Mode, SEGMENT};
use crate::{Bus, cop0::status};

pub use crate::instruction::{Instruction, Needs, general, pair_floats};

/// Something that can run compiled code.
pub trait Blocks<B: Bus> {
    /// Runs compiled code at the current boundary between instructions, if it has some that may run there. Whether it did: if not, the
    /// interpreter runs one step. Compiled code that ran leaves the processor at a boundary, as whole steps would.
    fn run_block(&mut self, cpu: &mut Vr4300, bus: &mut B) -> bool;
}

/// Where compiled code can start.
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
    /// Until when nothing has to be looked at ([`Vr4300::limit`]).
    pub limit: u64,
}

/// The byte offsets of fields in [`Vr4300`], for compiled code that reads and writes them itself. All are `u64` but where it says otherwise.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct Layout {
    /// `[u64; 32]`.
    pub general: usize,
    pub hi: usize,
    pub lo: usize,
    pub now: usize,
    pub instructions: usize,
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
    /// `SEGMENT` while loads and stores in kseg0 may only look at the data cache, and 0 otherwise.
    pub direct: usize,
    /// The same for instruction fetches.
    pub fetch_direct: usize,
    /// [`Vr4300::limit`].
    pub limit: usize,
    /// `[u64; 512]`: [`Vr4300::line_owner`].
    pub code_owner: usize,
    /// [`Vr4300::take_exit_note`].
    pub exit_note: usize,
    /// `u32`: how many branches back the search for loops that wait leaves alone before it looks again. While it is not 0, a branch back
    /// that is taken only takes 1 from it, and adds 1 to `branches_back`.
    pub watch_skip: usize,
    /// See `watch_skip`.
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
        direct: offset_of!(Vr4300, scratch.direct),
        fetch_direct: offset_of!(Vr4300, scratch.fetch_direct),
        limit: offset_of!(Vr4300, scratch.limit),
        code_owner: offset_of!(Vr4300, scratch.code_owner),
        exit_note: offset_of!(Vr4300, scratch.exit_note),
        watch_skip: offset_of!(Vr4300, scratch.watch.skip),
        branches_back: offset_of!(Vr4300, scratch.watch.counts.branches_back),
    }
}

/// Where the caches' arrays are, for compiled code that reads and writes them itself: the start of each and its size in bytes, which is a
/// power of two. **Pointers only:** making them is safe, and what uses them has to keep to these sizes.
#[derive(Clone, Copy, Debug)]
pub struct Caches {
    /// The data cache's words, `[u32; 2048]`, with the first byte of a word in its highest bits.
    pub data_words: (*mut u8, usize),
    /// Its tags, `[u32; 512]`, with the physical address from bit 12 on, [`DATA_VALID`] and [`DATA_DIRTY`].
    pub data_tags: (*mut u8, usize),
    /// The instruction cache's words, `[u32; 4096]`, line by line.
    pub code_words: (*mut u8, usize),
    /// Its tags, `[u32; 512]`, with the physical address from bit 12 on and [`DATA_VALID`].
    pub code_tags: (*mut u8, usize),
}

/// **For a recompiler's counters:** the parts of the processor's limit ([`Vr4300::limit`]), to find what ended a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitParts {
    /// Where the processor has to stop for the bus, or for the end of its run.
    pub stop: u64,
    /// When the timer's interrupt comes (Count reaches Compare).
    pub timer: u64,
    /// When the oldest write that waits in the write buffer is due.
    pub writes: u64,
    /// When the bus was last used.
    pub used_at: u64,
}

/// **The caches' arrays, borrowed,** for a recompiler that gives them to compiled code as regions (`n64_jit::RawRegion::of_words`), which
/// keep to their sizes by themselves. The same arrays as [`Caches`].
#[derive(Debug)]
pub struct CacheArrays<'a> {
    /// The data cache's words, with the first byte of a word in its highest bits.
    pub data_words: &'a mut [u32; 2048],
    /// Its tags, with the physical address from bit 12 on, [`DATA_VALID`] and [`DATA_DIRTY`].
    pub data_tags: &'a mut [u32; 512],
    /// The instruction cache's words, line by line.
    pub code_words: &'a mut [u32; 4096],
    /// Its tags, with the physical address from bit 12 on and [`DATA_VALID`].
    pub code_tags: &'a mut [u32; 512],
}

/// The caches' tag bits: a valid line, and a data line that was written to.
pub const DATA_VALID: u32 = crate::cache::VALID;
/// See [`DATA_VALID`].
pub const DATA_DIRTY: u32 = crate::cache::DIRTY;
/// Where kseg0 starts.
pub const KSEG0_BASE: u64 = KSEG0;
/// How large kseg0 is.
pub const KSEG0_SIZE: u64 = SEGMENT;

impl Vr4300 {
    /// Runs as [`Vr4300::run`] does, and lets `blocks` run compiled code at each boundary where it has some.
    pub fn run_with<B: Bus, R: Blocks<B>>(&mut self, bus: &mut B, until: u64, blocks: &mut R) {
        self.scratch.limit = 0;
        while self.now < self.scratch.limit || self.attend(bus, until) {
            if !blocks.run_block(self, bus) {
                self.step(bus);
            }
        }
    }

    /// Where compiled code could start now. Only in Kernel mode with kseg0 cached and the shortcuts on, at the start of an instruction in
    /// kseg0 that is not in a delay slot, and with nothing that has to be looked at first.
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
            && !self.scratch.probing
            && self.now < self.scratch.limit;
        fine.then_some(Entry {
            pc: pipe.pc,
            physical: offset as u32,
            wide: self.scratch.space.wide,
            word: pipe.word,
            next_word: pipe.next_word,
            now: self.now,
            limit: self.scratch.limit,
        })
    }

    /// Whether the processor is at the start of an instruction, with nothing to do first (no access that waits, no fault of a fetch),
    /// and whether that instruction is in a delay slot.
    #[must_use]
    pub fn at_start(&self) -> Option<bool> {
        (self.pipe.stage == Stage::Start && self.pipe.fault == Fault::None)
            .then_some(self.pipe.delayed)
    }

    /// The current instruction's word, which was fetched already.
    #[must_use]
    pub const fn current_word(&self) -> u32 {
        self.pipe.word
    }

    /// **Where the console's run of the processor ends now:** its `until`, or the bus's stop if that is earlier ([`Vr4300::run`]). Before
    /// it, the processor's own limit ([`Vr4300::limit`]) is only where it looks at everything ([`Vr4300::block_attend`]) and goes on.
    #[must_use]
    pub fn run_end<B: Bus>(&self, bus: &B) -> u64 {
        self.stop(bus)
    }

    /// **What the interpreter does when the time has reached [`Vr4300::limit`]:** it makes the writes that are due, looks at the bus's stop,
    /// the interrupt pins, the timer and NMIs, and finds the next limit, as [`Vr4300::run`] does between instructions. Whether the next
    /// instruction can start: if not, the processor has reached the end of its run.
    pub fn block_attend<B: Bus>(&mut self, bus: &mut B, until: u64) -> bool {
        self.attend(bus, until)
    }

    /// The parts of the limit now, with the bus's stop.
    #[must_use]
    pub fn limit_parts<B: Bus>(&self, bus: &B) -> LimitParts {
        LimitParts {
            stop: self.stop(bus),
            timer: self.cop0.timer_at,
            writes: self.buffer.due(),
            used_at: self.scratch.used_at,
        }
    }

    /// **For a recompiler's counters:** why compiled code could not start now ([`Vr4300::block_entry`]): 0 if it could, 1 if the time is at
    /// the limit, 2 in a delay slot, 3 if an access or a fetch waits or a fetch faulted, 4 outside kseg0's cached code in Kernel mode.
    #[must_use]
    pub fn why_no_entry(&self) -> u8 {
        let pipe = &self.pipe;
        if self.now >= self.scratch.limit {
            1
        } else if pipe.delayed || pipe.next != pipe.pc.wrapping_add(4) {
            2
        } else if pipe.stage != Stage::Start || pipe.fault != Fault::None {
            3
        } else if self.block_entry().is_none() {
            4
        } else {
            0
        }
    }

    /// Until when nothing has to be looked at: interrupts, the timer, the write buffer and the bus's stop. It can be too early, and never too
    /// late. Compiled code runs only instructions that start before it.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.scratch.limit
    }

    /// Whether the instruction cache has the line of a physical address at this virtual address, and its 8 words if it has.
    #[must_use]
    pub fn cached_line(&self, address: u64, physical: u32) -> Option<&[u32; 8]> {
        let line = InstructionCache::line(address);
        self.code.has(line, physical).then(|| &self.code.words.as_chunks().0[line])
    }

    /// What a recompiler wrote to a line of the instruction cache after it compared its words ([`Vr4300::set_line_owner`]), or 0 if the
    /// line's tag or words changed since, or a state was loaded.
    #[must_use]
    pub const fn line_owner(&self, line: usize) -> u64 {
        self.scratch.code_owner[line & 511]
    }

    /// **A recompiler compared a line with the words of its code,** and found them the same: its code may use the line's words while the
    /// line has `owner`. Each recompiler has numbers of its own, and never 0.
    pub const fn set_line_owner(&mut self, line: usize, owner: u64) {
        self.scratch.code_owner[line & 511] = owner;
    }

    /// **For a recompiler's counters:** what its compiled code wrote before it left for the interpreter (0 if nothing), which is 0 again
    /// after this. It is no state, and changes nothing that the processor does.
    pub const fn take_exit_note(&mut self) -> u64 {
        std::mem::replace(&mut self.scratch.exit_note, 0)
    }

    /// The caches' arrays, borrowed.
    pub fn cache_arrays(&mut self) -> CacheArrays<'_> {
        CacheArrays {
            data_words: &mut self.data.words,
            data_tags: &mut self.data.tags,
            code_words: &mut self.code.words,
            code_tags: &mut self.code.tags,
        }
    }

    /// **For a recompiler's counters:** notes that a call from its compiled code ended `instructions` instructions in `steps` steps.
    pub const fn note_called(&mut self, instructions: u64, steps: u64) {
        self.scratch.called.0 += instructions;
        self.scratch.called.1 += steps;
    }

    /// What [`Vr4300::note_called`] noted since the last time, which is 0 again after this.
    pub fn take_called(&mut self) -> (u64, u64) {
        std::mem::take(&mut self.scratch.called)
    }

    /// Where the caches' arrays are.
    pub fn caches(&mut self) -> Caches {
        let bytes = |words: &mut [u32]| (words.as_mut_ptr().cast::<u8>(), 4 * words.len());
        Caches {
            data_words: bytes(&mut self.data.words),
            data_tags: bytes(&mut self.data.tags),
            code_words: bytes(&mut self.code.words),
            code_tags: bytes(&mut self.code.tags),
        }
    }

    /// One whole step of the interpreter, for an instruction that is not compiled.
    pub fn block_step<B: Bus>(&mut self, bus: &mut B) {
        self.step(bus);
    }

    /// After a compiled branch or jump back that was taken, whose delay slot is now the current instruction: looks for a loop that waits, as
    /// the interpreter's step does. That can pass whole rounds of the loop, which adds to the time and the count of instructions.
    pub fn block_branched_back(&mut self) {
        self.branched_back();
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
