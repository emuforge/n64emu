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

use crate::cache::Cache;
use crate::dma::Dma;
use crate::pipeline::Pipeline;
use crate::registers::Status;
use crate::transfer::Memory;
use crate::vector::Vector;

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
        *self = Self { clock: at, ..Self::default() };
    }

    /// Forgets what it knows of IMEM, which was changed by something else.
    pub fn forget_code(&mut self) {
        self.cache.forget();
        self.look_ahead();
    }

    /// Finds out what [`Rsp::next_event`] needs to know of the program.
    pub(crate) fn look_ahead(&mut self) {
        if !self.status.halted {
            self.cache.look_ahead(&self.imem);
        }
    }

    /// The first time at which it could do something by itself that can be seen from outside, or that depends on
    /// something outside. **Too early is fine, and too late never.** Before it, [`Rsp::run_to`] makes no call of
    /// the [`Bus`](crate::Bus), and changes nothing of SP_STATUS or the DMA's registers. `None` is never, until something else is written.
    /// It is always after the time that it was last run up to, so running up to it goes on.
    ///
    /// - **A DMA's row ends.** Then the next one can start, and IMEM can change.
    /// - **An instruction can do it:** BREAK, MTC0 to SP_STATUS or a length register, and any use of the RDP's
    ///   registers. The shortest way to one of them counts, over all ways that the program in IMEM could take, with two
    ///   instructions in each cycle. A jump to an address in a register can lead to any of them.
    ///
    /// **Not among them:** the semaphore, DMEM, and the program counter. They can be seen only with
    /// [`Rsp::read`], which runs up to its time first. The RSP sees what others write there in the same way.
    #[must_use]
    pub fn next_event(&self) -> Option<u64> {
        let dma = self.dma.is_busy().then_some(self.dma.due);
        let quiet = self.cache.quiet(self.scalar.pc, self.scalar.next_pc);
        let program = (!self.status.halted && quiet != u16::MAX)
            .then(|| self.clock.saturating_add(u64::from(quiet / 2)));
        match (dma, program) {
            (Some(dma), Some(program)) => Some(dma.min(program)),
            (dma, program) => dma.or(program),
        }
    }
}
