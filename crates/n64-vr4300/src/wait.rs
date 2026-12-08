//! **Loops that wait are passed.** Games wait a lot: for an interrupt, in an idle loop, or for a value in memory that only an
//! interrupt's handler changes. Such a loop does the same thing again and again until something from outside comes, so its time can be
//! added at once.
//!
//! **What makes a loop a wait.** At a branch back, the processor is compared with what it was at the same branch the last time around:
//! the registers, CP0, CP1, the pipeline, the write buffer and the TLB. And nothing may have happened in between that this does not show
//! ([`Scratch::effects`](crate::processor::Scratch)): no use of the bus (no access around the caches, no miss, no write that left the
//! buffer), no CACHE, no TLB instruction, no exception or ERET, and no read of Count or Random, which change with time. A store to the
//! cache is in the pipeline (`after_store`, which has the number of the instruction), and MTC0 is in CP0's writes that wait, so both make
//! the processor another one.
//!
//! **The processor between two runs** can also change what a loop sees: the interrupt pins, the timer's interrupt and what MTC0 wrote.
//! So these count as effects too, when they change something. Then a round that follows one that was found to be a wait, from the same
//! place and without any effect, is one too, and is not compared again.
//!
//! **Then the next time around is the same,** as nothing that it uses can change: the caches only change by the processor itself, the
//! interrupt pins only in a call to the bus or between runs, and the timer's interrupt and all writes that wait are before the limit
//! of the run. So the time and the number of instructions of the whole rounds that end before that limit are added. Count and Random are
//! made from these, so they are as after each step. The last round is always run as usual, and so is all that comes after it.
//!
//! A loop that turns out to be no wait is looked at less often, from 4 up to 256 branches back, as comparing costs time.

use crate::buffer::Buffer;
use crate::cop0::Cop0;
use crate::cop1::Cop1;
use crate::processor::{Fault, Pipe, Registers, Vr4300};
use crate::tlb::Tlb;

/// How many instructions a round may have at most. Longer ones are no wait that this looks for.
const LONGEST: u64 = 512;
/// How many branches back are left alone after a loop that is no wait, at first and at most.
const FIRST_SKIP: u32 = 4;
const LONGEST_SKIP: u32 = 256;

/// All that a round could depend on, but for the caches, which only a use of the bus, CACHE or a mutating store changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rest {
    cop0: Cop0,
    cop1: Cop1,
    pipe: Pipe,
    buffer: Buffer,
    tlb: Tlb,
    is_stopped: bool,
    has_nmi: bool,
    /// When the round stored to the data cache (`after_store > start_instructions`), how far `after_store` was from `instructions`
    /// (`Some(instructions + 1 - after_store)`). `None` when the round did not store.
    store_offset: Option<u64>,
}

/// Pipe with `after_store` zeroed when the round itself stored, so its exact relative offset is compared via `store_offset`.
fn pipe_for_rest(pipe: &Pipe, store_offset: Option<u64>) -> Pipe {
    if store_offset.is_some() { Pipe { after_store: 0, ..pipe.clone() } } else { pipe.clone() }
}

impl Rest {
    fn of(processor: &Vr4300, store_offset: Option<u64>) -> Self {
        Self {
            cop0: processor.cop0.clone(),
            cop1: processor.cop1.clone(),
            pipe: pipe_for_rest(&processor.pipe, store_offset),
            buffer: processor.buffer.clone(),
            tlb: processor.tlb.clone(),
            is_stopped: processor.is_stopped,
            has_nmi: processor.has_nmi,
            store_offset,
        }
    }

    fn is(&self, processor: &Vr4300, store_offset: Option<u64>) -> bool {
        self.store_offset == store_offset
            && self.cop0 == processor.cop0
            && self.pipe == pipe_for_rest(&processor.pipe, store_offset)
            && self.cop1 == processor.cop1
            && self.buffer == processor.buffer
            && self.tlb == processor.tlb
            && self.is_stopped == processor.is_stopped
            && self.has_nmi == processor.has_nmi
    }
}

/// **For developers:** how much the processor waited, and how much of that was passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitCounts {
    /// Branches back.
    pub branches_back: u64,
    /// How many of them were compared with the round before.
    pub compared: u64,
    /// Rounds that were found to be waits, and were run as usual.
    pub rounds_run: u64,
    /// Their cycles.
    pub cycles_run: u64,
    /// Rounds that were passed.
    pub rounds_passed: u64,
    /// Their cycles.
    pub cycles_passed: u64,
}

/// How many distinct data-cache lines a wait loop may write to in one round while checking for zero net change.
const LOGGED_LINES: usize = 8;

/// Pre-round contents of one data-cache line written during a candidate wait round.
#[derive(Clone, Copy, Debug, Default)]
struct SavedLine {
    line: u16,
    tag: u32,
    words: [u32; 4],
}

/// What is kept of the last branch back. **It is no state:** not saved, and equal to any other.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    /// Whether waits are passed, and not only counted.
    pub passes: bool,
    /// The address of the delay slot after the branch, or 0.
    pc: u64,
    effects: u64,
    now: u64,
    instructions: u64,
    registers: Registers,
    /// The rest, once the registers were the same.
    rest: Option<Box<Rest>>,
    /// Data-cache lines touched since the anchor was last reached, with their tags and words before the first write.
    touched: [SavedLine; LOGGED_LINES],
    touched_len: u8,
    /// The last round was found to be a wait.
    proven: bool,
    pub(crate) skip: u32,
    next_skip: u32,
    /// What was counted.
    pub counts: WaitCounts,
}

impl Watch {
    /// A watch that passes waits, or only counts them.
    pub(crate) fn new(passes: bool) -> Self {
        Self { passes, next_skip: FIRST_SKIP, ..Self::default() }
    }

    /// Whether a candidate wait round is currently being checked and needs data-cache writes logged.
    #[inline(always)]
    pub(crate) const fn is_watching(&self) -> bool {
        self.pc != 0 && !self.proven
    }
}

impl PartialEq for Watch {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Watch {}

impl Vr4300 {
    /// Records the pre-round state of a data-cache line before a store modifies it while checking a candidate wait round.
    #[inline(never)]
    pub(crate) fn note_dcache_write(&mut self, line: usize) {
        let watch = &mut self.scratch.watch;
        if watch.effects != self.scratch.effects || self.instructions - watch.instructions > LONGEST
        {
            watch.pc = 0;
            return;
        }
        let line_u16 = line as u16;
        let len = usize::from(watch.touched_len);
        if watch.touched[..len].iter().any(|saved| saved.line == line_u16) {
            return;
        }
        if len < LOGGED_LINES {
            watch.touched[len] = SavedLine {
                line: line_u16,
                tag: self.data.tags[line],
                words: self.data.line_words(line),
            };
            watch.touched_len += 1;
        } else {
            self.scratch.effects += 1;
        }
    }

    /// Whether every data-cache line written during the round ended with the exact tag and words it started with.
    fn dcache_unchanged(&self) -> bool {
        let watch = &self.scratch.watch;
        watch.touched[..usize::from(watch.touched_len)].iter().all(|saved| {
            let line = usize::from(saved.line);
            self.data.tags[line] == saved.tag && self.data.line_words(line) == saved.words
        })
    }

    /// A branch back was taken, and its delay slot is the current instruction.
    #[inline(never)]
    pub(crate) fn branched_back(&mut self) {
        let watch = &mut self.scratch.watch;
        watch.counts.branches_back += 1;
        if watch.skip != 0 {
            watch.skip -= 1;
            return;
        }
        let still_within = watch.pc != 0
            && watch.effects == self.scratch.effects
            && self.instructions - watch.instructions <= LONGEST;
        // An inner branch back (such as a helper call's return) leaves the outer anchor in place so multi-branch loops are caught.
        if still_within && watch.pc != self.pipe.pc {
            return;
        }
        let clean = !self.cop0.is_waiting()
            && self.pipe.fault == Fault::None
            && !self.pipe.is_waiting
            && self.buffer.count == 0;
        let same_place = still_within && watch.pc == self.pipe.pc && clean;
        if same_place && watch.proven {
            // The round before was a wait, and nothing has happened since that it does not show. So it was the same again.
            self.waits();
            return;
        }
        if same_place {
            watch.counts.compared += 1;
            if watch.registers == self.registers {
                let dcache_ok = self.dcache_unchanged();
                let store_offset = (self.pipe.after_store > self.scratch.watch.instructions)
                    .then(|| self.instructions + 1 - self.pipe.after_store);
                if dcache_ok
                    && self
                        .scratch
                        .watch
                        .rest
                        .as_ref()
                        .is_some_and(|rest| rest.is(self, store_offset))
                {
                    self.scratch.watch.proven = true;
                    self.scratch.watch.touched_len = 0;
                    self.waits();
                    return;
                }
                let rest = Rest::of(self, store_offset);
                match &mut self.scratch.watch.rest {
                    Some(kept) => **kept = rest,
                    kept @ None => *kept = Some(Box::new(rest)),
                }
            } else {
                // A loop that changes its registers. It is looked at again later.
                let watch = &mut self.scratch.watch;
                watch.skip = watch.next_skip;
                watch.next_skip = (watch.next_skip * 2).min(LONGEST_SKIP);
                watch.pc = 0;
                watch.touched_len = 0;
                return;
            }
        } else {
            if !clean {
                return;
            }
            let watch = &mut self.scratch.watch;
            watch.registers.clone_from(&self.registers);
            watch.rest = None;
        }
        let watch = &mut self.scratch.watch;
        watch.proven = false;
        watch.touched_len = 0;
        (watch.pc, watch.effects) = (self.pipe.pc, self.scratch.effects);
        (watch.now, watch.instructions) = (self.now, self.instructions);
    }

    /// The round since the last branch back was a wait. Whole rounds that end before the limit are passed.
    fn waits(&mut self) {
        let watch = &mut self.scratch.watch;
        let (cycles, instructions) = (self.now - watch.now, self.instructions - watch.instructions);
        watch.counts.rounds_run += 1;
        watch.counts.cycles_run += cycles;
        watch.next_skip = FIRST_SKIP;
        let limit = self.scratch.limit;
        if watch.passes && !self.scratch.careful && cycles != 0 && limit > self.now + cycles {
            // The last round ends before the limit, so that nothing in it could have stopped.
            let rounds = (limit - self.now - 1) / cycles;
            let added_cycles = rounds * cycles;
            let added_instructions = rounds * instructions;
            if self.pipe.after_store > watch.instructions {
                self.pipe.after_store += added_instructions;
            }
            self.now += added_cycles;
            self.instructions += added_instructions;
            watch.counts.rounds_passed += rounds;
            watch.counts.cycles_passed += added_cycles;
        }
        (watch.now, watch.instructions) = (self.now, self.instructions);
    }

    /// **While the processor is in a loop that waits,** the time before which it does nothing but go around it, as long as the interrupt
    /// pins stay as they are and the bus's stop is later: the timer's interrupt, or a write that waits. Then a console need not run it for
    /// stops that change nothing that it sees: a later run with the same pins does what all of the runs in between would have done (how a
    /// run is cut makes no difference). `None` when it is not in a wait that was found, or waits are not passed.
    #[must_use]
    pub fn waits_until(&self) -> Option<u64> {
        let watch = &self.scratch.watch;
        let waits = watch.passes
            && watch.proven
            && watch.effects == self.scratch.effects
            && !self.scratch.careful
            && !self.has_nmi
            && !self.is_stopped
            && !self.cop0.is_waiting()
            && self.pipe.fault == Fault::None
            && !self.pipe.is_waiting;
        waits.then(|| self.cop0.timer_at.min(self.buffer.due()))
    }

    /// **The interrupt pins as it last saw them,** as [`crate::Bus::interrupts`] gives them. [`Vr4300::waits_until`] holds only while the
    /// bus's pins are these: when they changed while it was not running, it has not seen it yet, and has to be run.
    #[must_use]
    pub const fn pins(&self) -> u8 {
        (self.cop0.pins >> 10) as u8
    }

    /// **For developers:** whether waits are passed. Without, they are only counted. Nothing but the speed may differ.
    pub fn pass_waits(&mut self, passes: bool) {
        self.scratch.watch.passes = passes;
    }

    /// **For developers:** what was counted of waits since the processor was made.
    #[must_use]
    pub fn wait_counts(&self) -> WaitCounts {
        self.scratch.watch.counts
    }
}
