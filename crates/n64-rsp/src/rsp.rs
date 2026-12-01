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
        self.earlier((!self.status.halted).then_some(self.clock))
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
