// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/rsp.cpp and rsp.hpp (how steps are run, and branches).
//
// Copyright (c) 2004-2025 ares team, Near et al
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust. A caller gives a time to run up
// to, and the result is the same in any pieces. A DMA's rows end at their own times. Nothing waits
// for anything else of the console. Blocks, loops that wait, the runs that stop at a signal or
// before a call, and the hook for a recompiler are our own.

//! How the RSP runs: what comes next, which instructions run beside each other, and when.

use crate::decode::{BRANCH, Instruction, Op, UNSEEN};
use crate::pipeline::Step;
use crate::{Bus, Rsp};

/// How [`Rsp::run`] runs: as [`Rsp::run_to`] does.
pub(crate) const PLAIN: u8 = 0;
/// As [`Rsp::run_to_signal`] does.
pub(crate) const SIGNAL: u8 = 1;
/// As [`Rsp::run_to_call`] does.
pub(crate) const QUIET: u8 = 2;

impl Rsp {
    /// The longest that a step can take, in cycles: the step itself, three cycles of waiting for
    /// a register, and one after a delay slot. Waiting for a load before a store is never longer.
    pub const LONGEST_STEP: u64 = 5;

    /// Does everything that happens up to this time, and at it. Nothing that happens later is done,
    /// so the last step can take until up to [`Rsp::LONGEST_STEP`] - 1 cycles after `at`, but all
    /// that it does is at its start. In any pieces, the result is the same. A second call with the same
    /// time, or an earlier one, does nothing.
    ///
    /// At the same time, a DMA's row ends before a step starts.
    pub fn run_to<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        self.run::<PLAIN, B>(at, bus);
    }

    /// **The same as [`Rsp::run_to`], but it stops right after the step in which it called [`Bus::set_interrupt`] or
    /// [`Bus::write_dpc`],** and gives that step's time: the state is then the same as after `run_to` with that time. Without such a
    /// call, it gives `at`. So the console can run the RSP far ahead of what [`Rsp::next_signal`] says, as long as nothing else could
    /// see or change what the RSP does in between, and stop only where it really signals. Our own.
    pub fn run_to_signal<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) -> u64 {
        self.wait.signal = None;
        self.run::<SIGNAL, B>(at, bus);
        self.wait.signal.take().unwrap_or(at)
    }

    /// **The same as [`Rsp::run_to`], but it makes no call of the [`Bus`]** (but for its two slacks, and those that the console lets
    /// through: [`Bus::may_call_ahead`]). It stops at the end of the last cycle before the first one in which it would make another, and
    /// gives that cycle: the state is then the same as after `run_to` with it, and [`Rsp::next_event`] is the cycle after it. That can be
    /// the time that it was run up to before, when the next cycle has a call. Without a call up to `at`, it gives `at`. A loop that waits for
    /// the RDP is passed here only if the console lets [`Bus::dpc_steady_until`] through. Our own, for a console that lets the RSP run ahead
    /// of the processor ([`Rsp::mark`]).
    pub fn run_to_call<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) -> u64 {
        self.run::<QUIET, B>(at, bus).unwrap_or(at)
    }

    /// All three of them: [`PLAIN`], [`SIGNAL`] stops after a step with a signal, and [`QUIET`] before a cycle with a call, whose time
    /// less one it gives.
    #[inline(always)]
    fn run<const MODE: u8, B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) -> Option<u64> {
        let mut stop = None;
        let (start, running) = (self.clock, !self.status.halted);
        'run: loop {
            while !self.status.halted && self.clock <= at && self.clock < self.dma.due {
                let pc = self.scalar.pc;
                // Compiled code never runs a step that calls the console, so it is not asked then.
                if !self.scalar.delay
                    && pc & 3 == 0
                    && self.recompiler.is_some()
                    && !self.jit_must_skip()
                {
                    let ran = self.run_compiled(at);
                    // The check for loops that wait after a branch that compiled code took, with the console.
                    if core::mem::take(&mut self.wait.deferred) {
                        self.arrive::<MODE, B>(at.saturating_add(1).min(self.dma.due), bus);
                    }
                    if ran {
                        continue;
                    }
                }
                if !(self.blocks.plain
                    || self.recompiler.is_some()
                    || pc & 3 != 0
                    || self.recompiler.runs() && !self.blocks.is_worth(pc, &self.pipeline)
                    || self.scalar.delay && !self.blocks.resumes(pc))
                {
                    if self.run_block::<MODE, B>(at, bus) {
                        stop = Some(self.clock.saturating_sub(1));
                        break 'run;
                    }
                } else {
                    self.blocks.leave();
                    if MODE == QUIET && self.step_calls(bus) {
                        stop = Some(self.clock.saturating_sub(1));
                        break 'run;
                    }
                    self.step(bus);
                    // A jump or branch back was taken.
                    if self.scalar.delay && self.scalar.next_pc < self.scalar.pc {
                        self.arrive::<MODE, B>(at.saturating_add(1).min(self.dma.due), bus);
                    }
                }
                if MODE == SIGNAL && self.wait.signal.is_some() {
                    break 'run;
                }
            }
            if self.dma.due > at || !self.dma.is_busy() {
                break;
            }
            if MODE == QUIET {
                stop = Some(self.dma.due - 1);
                break;
            }
            self.finish_row(bus);
        }
        self.cache.set_slack(bus.dpc_write_slack(), bus.dma_start_slack());
        self.look_ahead();
        if running && self.recompiler.is_some() {
            self.calls.add(self.clock.saturating_sub(start));
        }
        stop
    }

    /// Runs compiled code from here, if the recompiler has some, up to `at` and not at or after the DMA row's end. Whether it ran any.
    #[inline(never)]
    fn run_compiled(&mut self, at: u64) -> bool {
        let Some(mut recompiler) = self.recompiler.take() else { return false };
        self.wait.deferred = false;
        self.blocks.leave();
        let limit = at.saturating_add(1).min(self.dma.due);
        let ran = recompiler.run(self, limit);
        // The interpreter's steps in the run could have left a block, and compiled code went on after them.
        self.blocks.leave();
        self.recompiler.set(recompiler);
        ran
    }

    /// Whether the next step must be run by the interpreter rather than the recompiler: it calls
    /// the [`Bus`] itself, or it is a branch with a pending RDP read whose delay slot calls the bus.
    #[inline(always)]
    fn jit_must_skip(&mut self) -> bool {
        self.cache.may_call(self.scalar.pc) && self.step_is_the_interpreters()
    }

    /// [`Rsp::jit_must_skip`], looking at the instructions.
    #[inline(never)]
    fn step_is_the_interpreters(&mut self) -> bool {
        let first = self.fetch(self.scalar.pc);
        if self.calls(first.op, first.word) {
            return true;
        }
        let (has_branch, slot_pc) = if first.has(BRANCH) {
            (true, self.scalar.pc.wrapping_add(4))
        } else if !self.pipeline.single {
            let second = self.fetch(self.scalar.pc.wrapping_add(4));
            if first.pairs_with(&second) {
                if self.calls(second.op, second.word) {
                    return true;
                }
                (second.has(BRANCH), self.scalar.pc.wrapping_add(8))
            } else {
                (false, 0)
            }
        } else {
            (false, 0)
        };
        if has_branch && self.wait.dpc_read_pending() {
            let slot = self.fetch(slot_pc);
            if self.calls(slot.op, slot.word) {
                return true;
            }
        }
        false
    }

    /// Whether the step that comes next would call the [`Bus`]: it is decided at its start, as all that it does is.
    fn step_calls<B: Bus + ?Sized>(&mut self, bus: &mut B) -> bool {
        let first = self.fetch(self.scalar.pc);
        if self.stops_for(first.op, first.word, bus) {
            return true;
        }
        if self.pipeline.single || first.has(BRANCH) {
            return false;
        }
        let second = self.fetch(self.scalar.pc.wrapping_add(4));
        first.pairs_with(&second) && self.stops_for(second.op, second.word, bus)
    }

    /// Whether [`Rsp::run_to_call`] stops before this instruction: it would call the [`Bus`], and it is no read of the RDP's registers
    /// that the console lets through ([`Bus::may_call_ahead`]). Asked at the step's time.
    #[inline]
    pub(crate) fn stops_for<B: Bus + ?Sized>(&self, op: Op, word: u32, bus: &mut B) -> bool {
        self.calls(op, word)
            && !(op == Op::Mfc0
                && bus.may_call_ahead(crate::CallKind::ReadDpc((word >> 11 & 7) as u8), self.clock))
    }

    /// Whether this instruction would call the [`Bus`] if it ran now: MFC0 from the RDP, MTC0 to the RDP, to a DMA's length while
    /// none runs, or to SP_STATUS with the bits that set or clear the interrupt, and BREAK if it sets the interrupt.
    #[inline]
    pub(crate) fn calls(&self, op: Op, word: u32) -> bool {
        let register = word >> 11 & 15;
        match op {
            Op::Mfc0 => register & 8 != 0,
            Op::Mtc0 => match register {
                8.. => true,
                2 | 3 => !self.dma.is_busy(),
                4 => matches!(self.scalar.r[(word >> 16 & 31) as usize] >> 3 & 3, 1 | 2),
                _ => false,
            },
            Op::Break => self.status.interrupt_on_break,
            _ => false,
        }
    }

    /// One step: an instruction, or two that run beside each other. Blocks run most steps, so this one is not inlined.
    #[inline(never)]
    fn step<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        let at = self.clock;
        let mut step = Step::default();
        let first = self.fetch(self.scalar.pc);
        // Where a second one would be.
        let after = self.scalar.pc.wrapping_add(4);
        step.issue(&first);
        let mut waited = 0;
        let mut flags = first.flags;
        let mut target = self.execute(&first, at, bus);
        if !self.pipeline.single && !first.has(BRANCH) {
            let second = self.fetch(after);
            if first.pairs_with(&second) {
                waited += self.advance(target);
                step.issue(&second);
                flags |= second.flags;
                target = self.execute(&second, at, bus);
            }
        }
        self.wait.unseen = self.wait.unseen.wrapping_add(u32::from(flags & UNSEEN != 0));
        let mut cycles = waited + self.pipeline.finish(&step);
        cycles += self.advance(target);
        self.clock = at.saturating_add(u64::from(cycles));
    }

    /// Goes on to the next instruction, and gives the cycles that this takes: one after a
    /// delay slot. After that, an instruction at an odd word is alone in its step.
    #[inline(always)]
    pub(crate) fn advance(&mut self, target: Option<u16>) -> u32 {
        let scalar = &mut self.scalar;
        let delayed = scalar.delay;
        scalar.delay = target.is_some();
        scalar.pc = scalar.next_pc;
        scalar.next_pc = target.unwrap_or((scalar.pc + 4) & 0xfff);
        if delayed {
            self.pipeline.stall();
            self.pipeline.single |= self.scalar.pc & 4 != 0;
        }
        u32::from(delayed)
    }

    /// The instruction at an address. It is decoded once, until IMEM changes there.
    #[inline(always)]
    pub(crate) fn fetch(&mut self, pc: u16) -> Instruction {
        self.cache.fetch(&self.imem, pc)
    }
}
