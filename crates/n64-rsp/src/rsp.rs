// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/rsp.hpp, rsp.cpp and serialization.cpp (what the RSP has, and its values at power-
// on).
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
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, without what is only for ares's
// scheduler, debugger and recompiler. `next_event` is our own.

//! All that the RSP has.

use crate::block::Blocks;
use crate::cache::{Cache, Kind};
use crate::dma::Direction;
use crate::dma::Dma;
use crate::mark::Mark;
use crate::pipeline::Pipeline;
use crate::registers::Status;
use crate::transfer::Memory;
use crate::vector::Vector;
use crate::wait::Wait;

/// The scalar unit's registers, and where the program is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scalar {
    /// The registers. The first one is always 0.
    pub r: [u32; 32],
    /// The address of the next instruction, below 4096. A jump to an address that is no multiple
    /// of 4 keeps its lowest bits, as in the base, but the instruction is the one of that word.
    pub pc: u16,
    /// The address of the one after that, which is elsewhere in a delay slot.
    pub next_pc: u16,
    /// Whether the next instruction is in the delay slot of a jump or of a branch that is taken.
    pub delay: bool,
}

impl Default for Scalar {
    fn default() -> Self {
        Self { r: [0; 32], pc: 0, next_pc: 4, delay: false }
    }
}

/// The RSP. At power-on it is halted, and everything else is 0, as in the base. What the console's memories
/// have then is not known.
#[derive(Clone, Debug, PartialEq)]
pub struct Rsp {
    /// When the next step starts, in RCP cycles since power-on. While it is halted, it stays as it was.
    pub clock: u64,
    /// SP_STATUS and the semaphore.
    pub status: Status,
    /// The DMA.
    pub dma: Dma,
    /// What the next steps have to wait for.
    pub pipeline: Pipeline,
    /// The scalar unit.
    pub scalar: Scalar,
    /// The vector unit.
    pub vector: Vector,
    /// The memory for data.
    pub dmem: Box<Memory>,
    /// The memory for programs. After it was changed here, [`Rsp::forget_code`] has to be called.
    pub imem: Box<Memory>,
    pub(crate) cache: Cache,
    pub(crate) wait: Wait,
    pub(crate) blocks: Blocks,
    pub(crate) mark: Mark,
    pub(crate) recompiler: crate::recompile::Slot,
    pub(crate) accesses: crate::count::Accesses,
}

impl Default for Rsp {
    fn default() -> Self {
        Self {
            clock: 0,
            status: Status::default(),
            dma: Dma::default(),
            pipeline: Pipeline::default(),
            scalar: Scalar::default(),
            vector: Vector::default(),
            dmem: Box::new([0; 4096]),
            imem: Box::new([0; 4096]),
            cache: Cache::default(),
            wait: Wait::default(),
            blocks: Blocks::default(),
            mark: Mark::default(),
            recompiler: crate::recompile::Slot::default(),
            accesses: crate::count::Accesses::default(),
        }
    }
}

impl Rsp {
    /// An RSP at power-on, at time 0.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes it as it is at power-on, but at this time. As in the base, a DMA is gone, also in the middle of a row, and nothing
    /// of that row is copied. It makes no call of the [`Bus`](crate::Bus), so the console has to clear the interrupt and what it knows of
    /// that row itself. What a reset in the middle of a row does on the console is not known.
    ///
    /// **Halting does not stop a DMA,** as in the base.
    pub fn reset(&mut self, at: u64) {
        let (exact, plain, epoch) = (self.wait.exact, self.blocks.plain, self.blocks.epoch);
        let recompiler = core::mem::take(&mut self.recompiler);
        let accesses = self.accesses;
        *self = Self { clock: at, recompiler, accesses, ..Self::default() };
        self.wait.exact = exact;
        self.blocks.plain = plain;
        // IMEM changed, for a recompiler that stays.
        self.blocks.epoch = epoch + 1;
    }

    /// Forgets what it knows of IMEM, which was changed by something else. **Call it too after any field was changed
    /// directly,** as it also forgets that a loop waits.
    pub fn forget_code(&mut self) {
        self.cache.forget();
        self.blocks.forget();
        self.mark.forget();
        self.wait.forget();
        self.wait.forget_dpc();
        self.look_ahead();
    }

    /// Finds what [`Rsp::next_signal`] needs to know of IMEM, after it changed, if a program runs.
    pub(crate) fn look_ahead(&mut self) {
        if !self.status.halted {
            self.cache.look_ahead(&self.imem);
        }
    }

    /// **The first time at which [`Rsp::run_to`] could call [`Bus::set_interrupt`](crate::Bus::set_interrupt), or call
    /// [`Bus::write_dpc`](crate::Bus::write_dpc) plus [`Bus::dpc_write_slack`](crate::Bus::dpc_write_slack).** It can be too early,
    /// and never too late. `None` is never, until the processor writes something. It is always later than the last call, and each call
    /// can change it.
    ///
    /// It is the step of the first instruction that could do so, by the shortest way through the program in IMEM, with
    /// two instructions in each cycle. Those instructions are BREAK, MTC0 to SP_STATUS, and MTC0 to the RDP's registers, which
    /// counts [`Bus::dpc_write_slack`](crate::Bus::dpc_write_slack) later. **MTC0 to SP_DMA_RD_LEN counts as well,**
    /// [`Bus::dma_start_slack`](crate::Bus::dma_start_slack) later, since a DMA into IMEM changes the program, and a jump to an address
    /// in a register can go to any of them. A DMA that runs into IMEM, or one that waits to, ends it at the end of its row. Other
    /// DMAs and other instructions do not. The slack is what the console said in the last call of [`Rsp::run_to`], and 0 before.
    ///
    /// What is found ahead is not in the state. It depends only on IMEM, and is found again after IMEM changed: by the processor, by
    /// DMA, after a reset and after a state was loaded. It takes a few microseconds.
    #[must_use]
    pub fn next_signal(&self) -> Option<u64> {
        self.signal_bound::<false>().0
    }

    /// [`Rsp::next_signal`], and which kind of bound it is: 0 for BREAK or SP_STATUS, 1 for the RDP's registers, 2 for the start of a DMA,
    /// 3 for the end of a DMA's row or a loop that waits, 4 where two of the first three are the same (mostly after a jump to an address in a
    /// register, which could go anywhere), and 5 before IMEM was looked at.
    pub(crate) fn signal_bound<const COUNTED: bool>(&self) -> (Option<u64>, usize) {
        if self.status.halted {
            return (None, 3);
        }
        let into_imem =
            |direction, transfer: &crate::Transfer| direction == Direction::Read && transfer.imem;
        let dma = (into_imem(self.dma.busy, &self.dma.current)
            || into_imem(self.dma.full, &self.dma.pending))
        .then_some(self.dma.due);
        let straight = usize::from(self.scalar.next_pc >> 2) % 1024
            == (usize::from(self.scalar.pc >> 2) + 1) % 1024;
        let (program, kind) = if let Some(until) = self.waits_until() {
            (until, 3)
        } else if !self.cache.is_ready() {
            // While nothing is known, it is the next step.
            (Some(self.clock), 5)
        } else if !COUNTED && straight {
            let cycles = self.cache.signal_cycles(self.scalar.pc, &self.scalar.r);
            ((cycles != u32::MAX).then(|| self.clock.saturating_add(u64::from(cycles))), 0)
        } else {
            let times = self.signal_times();
            let time = times[0].min(times[1]).min(times[2]);
            let mut kind = if time == times[0] {
                0
            } else if time == times[1] {
                1
            } else {
                2
            };
            if COUNTED && times.iter().filter(|&&other| other == time).count() > 1 {
                kind = 4;
            }
            ((time != u64::MAX).then_some(time), kind)
        };
        match (dma, program) {
            (Some(dma), Some(program)) if dma < program => (Some(dma), 3),
            (Some(dma), None) => (Some(dma), 3),
            (_, program) => (program, kind),
        }
    }

    /// When the program could at the earliest set the interrupt, write to the RDP plus its slack, and start a DMA plus its slack.
    #[inline]
    fn signal_times(&self) -> [u64; 3] {
        let (pc, next) = (self.scalar.pc, self.scalar.next_pc);
        let cache = &self.cache;
        let quiet = if usize::from(next >> 2) % 1024 == (usize::from(pc >> 2) + 1) % 1024 {
            cache.quiet_signals(pc, &self.scalar.r)
        } else {
            [Kind::Halt, Kind::Dpc, Kind::Dma].map(|kind| cache.quiet(kind, pc, next))
        };
        let after = |quiet: u16, slack: u64| {
            if quiet == u16::MAX {
                u64::MAX
            } else {
                self.clock.saturating_add(u64::from(quiet / 2)).saturating_add(slack)
            }
        };
        [after(quiet[0], 0), after(quiet[1], cache.dpc_slack), after(quiet[2], cache.dma_slack)]
    }

    /// For developers: how often each kind of instruction was the bound of [`Rsp::next_signal`] at the stops that
    /// [`Rsp::run_to_counted`] counted, as `signal_bound` numbers them: BREAK or MTC0 to SP_STATUS, MTC0 to the RDP's registers, MTC0 to
    /// SP_DMA_RD_LEN, the end of a DMA's row or a loop that waits, a tie of the first three, and IMEM not looked at yet. It is no part of the state.
    #[must_use]
    pub fn signal_bounds(&self) -> [u64; 6] {
        self.cache.bounds
    }

    /// **`next_event` is never later than the first call to any function of [`Bus`](crate::Bus).** This is so as long as only
    /// [`Rsp::run_to`] is called. Before it, nothing of SP_STATUS or of what the DMA's registers read as changes either. `None` is
    /// never, until something is written. It can be too early, and is always later than the last call.
    ///
    /// It is the end of the DMA's row or the next step, whichever is first. While a program runs, that is mostly one cycle ahead.
    ///
    /// **Not among what it finds:** the semaphore, DMEM, and the program counter. They can be seen only with
    /// [`Rsp::read`], which runs up to its time first. The RSP sees what others write there in the same way.
    #[must_use]
    pub fn next_event(&self) -> Option<u64> {
        let program = self.waits_quietly_until().unwrap_or(Some(self.clock));
        self.earlier(program.filter(|_| !self.status.halted))
    }

    /// The end of the DMA's row, or the time that a program could do something, whichever is first.
    pub(crate) fn earlier(&self, program: Option<u64>) -> Option<u64> {
        let dma = self.dma.is_busy().then_some(self.dma.due);
        match (dma, program) {
            (Some(dma), Some(program)) => Some(dma.min(program)),
            (dma, program) => dma.or(program),
        }
    }
}
