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
// for anything else of the console.

//! How the RSP runs: what comes next, which instructions run beside each other, and when.

use crate::decode::{BRANCH, Instruction, UNSEEN};
use crate::pipeline::Step;
use crate::{Bus, Rsp};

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
        self.run::<false, B>(at, bus);
    }

    /// **The same as [`Rsp::run_to`], but it stops right after the step in which it called [`Bus::set_interrupt`] or
    /// [`Bus::write_dpc`],** and gives that step's time: the state is then the same as after `run_to` with that time. Without such a
    /// call, it gives `at`. So the console can run the RSP far ahead of what [`Rsp::next_signal`] says, as long as nothing else could
    /// see or change what the RSP does in between, and stop only where it really signals. Our own.
    pub fn run_to_signal<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) -> u64 {
        self.wait.signal = None;
        self.run::<true, B>(at, bus);
        self.wait.signal.take().unwrap_or(at)
    }

    /// Both of them. With `SIGNAL`, it stops after a step with a signal.
    #[inline(always)]
    fn run<const SIGNAL: bool, B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        'run: loop {
            while !self.status.halted && self.clock <= at && self.clock < self.dma.due {
                let pc = self.scalar.pc;
                if !(self.blocks.plain
                    || pc & 3 != 0
                    || self.scalar.delay && !self.blocks.resumes(pc))
                {
                    self.run_block::<SIGNAL, B>(at, bus);
                } else {
                    self.blocks.leave();
                    self.step(bus);
                    // A jump or branch back was taken.
                    if self.scalar.delay && self.scalar.next_pc < self.scalar.pc {
                        self.arrive(at.saturating_add(1).min(self.dma.due), bus);
                    }
                }
                if SIGNAL && self.wait.signal.is_some() {
                    break 'run;
                }
            }
            if self.dma.due > at || !self.dma.is_busy() {
                break;
            }
            self.finish_row(bus);
        }
        self.cache.dpc_slack = bus.dpc_write_slack();
        self.cache.dma_slack = bus.dma_start_slack();
        self.look_ahead();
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
