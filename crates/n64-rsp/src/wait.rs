//! Loops that wait are passed. Our own, as the processor's waits in n64emu are (`docs/architecture.md`, Speed).
//!
//! **The rule:** after each step with a jump or branch back that is taken, the RSP is compared with what it was the last time
//! that it was at the same place. If its scalar registers, the program counter, the pipeline and SP_STATUS with the semaphore are the
//! same, and no instruction in between could change anything else or use the [`Bus`](crate::Bus) (a count of instructions with
//! [`UNSEEN`](crate::decode::UNSEEN) says so), the next time around does exactly the same again, in the same number of cycles.
//! What each instruction does only depends on these, on DMEM, IMEM, the vector unit and the DMA's registers, and the last four do
//! not change without an instruction with `UNSEEN`, the end of a DMA's row or an access by the processor. The last two end
//! what is known here. Time itself is only seen through the `Bus`, so the rounds can be added at once, as many as end before the
//! next step that may not run (the caller's time, or the end of the DMA's row).
//!
//! **While it is known that the RSP goes around such a loop, nothing that others see changes until the DMA's row ends,** so
//! [`Rsp::next_signal`] and [`Rsp::next_event`] can be that time, or never without a DMA.
//!
//! None of this is in a state, and nothing that the RSP does depends on it. [`Rsp::set_exact_waits`] runs each round, for comparing.

use crate::decode::{Instruction, Op, VECTOR};
use crate::pipeline::Pipeline;
use crate::registers::Status;
use crate::{Rsp, Scalar};

/// Whether an instruction changes something that [`Rsp::arrive`] does not compare, or uses the [`Bus`](crate::Bus): stores, all that
/// writes the vector unit's state, MTC0, MFC0 from the RDP's registers, and BREAK. MFC0 from the RSP's own registers
/// only reads the DMA's registers and SP_STATUS, and sets the semaphore, which is compared.
pub(crate) fn is_unseen(instruction: &Instruction) -> bool {
    let op = instruction.op as u8;
    match instruction.op {
        Op::Mfc0 => instruction.word >> 11 & 8 != 0,
        Op::Mfc2 | Op::Cfc2 | Op::Vnop => false,
        Op::Mtc0 | Op::Break | Op::Mtc2 | Op::Ctc2 | Op::Sb | Op::Sh | Op::Sw => true,
        _ if (Op::Lbv as u8..=Op::Stv as u8).contains(&op) => true,
        _ => instruction.has(VECTOR),
    }
}

/// What is known of the last branch back. It can be forgotten at any time.
#[derive(Clone, Default)]
pub(crate) struct Wait {
    /// How many instructions with [`UNSEEN`](crate::decode::UNSEEN) have run. It wraps.
    pub(crate) unseen: u32,
    /// Whether the fields below are about the last branch back, and nothing else has changed since.
    known: bool,
    /// Where the program was after that branch, and where it went.
    pc: u16,
    next_pc: u16,
    /// `unseen` then.
    count: u32,
    /// When it was there.
    clock: u64,
    /// Whether the state below was copied there.
    copied: bool,
    scalar: Scalar,
    pipeline: Pipeline,
    status: Status,
    /// Whether the last time there was the same as the time before, and nothing changed since. Then the RSP goes around the
    /// same loop until the DMA's row ends or the processor does something.
    pub(crate) proven: bool,
    /// Each round runs, for comparing.
    pub(crate) exact: bool,
    /// Rounds that were passed, and their cycles, for developers.
    pub(crate) rounds: u64,
    pub(crate) cycles: u64,
}

/// It says nothing about the state.
impl PartialEq for Wait {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Wait {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Wait")
    }
}

impl Wait {
    /// Something else may have changed what the RSP sees: an access, the end of a DMA's row, a loaded state or IMEM.
    #[inline(always)]
    pub(crate) fn forget(&mut self) {
        self.known = false;
        self.proven = false;
    }
}

impl Rsp {
    /// After a step with a jump or branch back that was taken. Passes the whole rounds that end at `limit` or before, when the
    /// last one was the same as the one before. No step may start at `limit`.
    #[inline(never)]
    pub(crate) fn arrive(&mut self, limit: u64) {
        let wait = &mut self.wait;
        let scalar = &self.scalar;
        if !(wait.known
            && wait.pc == scalar.pc
            && wait.next_pc == scalar.next_pc
            && wait.count == wait.unseen)
        {
            wait.known = true;
            wait.pc = scalar.pc;
            wait.next_pc = scalar.next_pc;
            wait.count = wait.unseen;
            wait.copied = false;
            wait.proven = false;
            return;
        }
        // Copied only when nothing was changed in the round before, which is rare in loops that do something.
        if !(wait.copied
            && wait.scalar == *scalar
            && wait.pipeline == self.pipeline
            && wait.status == self.status)
        {
            wait.copied = true;
            wait.scalar.clone_from(scalar);
            wait.pipeline = self.pipeline;
            wait.status = self.status;
            wait.clock = self.clock;
            wait.proven = false;
            return;
        }
        wait.proven = true;
        let round = self.clock - wait.clock;
        if !wait.exact {
            let rounds = limit.saturating_sub(self.clock) / round;
            self.clock += rounds * round;
            wait.rounds += rounds;
            wait.cycles += rounds * round;
        }
        wait.clock = self.clock;
    }

    /// Runs each round of a loop that waits, if `true`, so that the result can be compared. It is not in a state.
    pub fn set_exact_waits(&mut self, exact: bool) {
        self.wait.exact = exact;
    }

    /// How many rounds of loops that wait were passed, and their cycles, since the RSP was made. For developers.
    #[must_use]
    pub fn passed_waits(&self) -> (u64, u64) {
        (self.wait.rounds, self.wait.cycles)
    }

    /// The time from which a program could next do something that others see, if it goes around a loop that waits:
    /// the end of the DMA's row, or never. `None` if it is not known to wait.
    #[inline]
    pub(crate) fn waits_until(&self) -> Option<Option<u64>> {
        self.wait.proven.then(|| self.dma.is_busy().then_some(self.dma.due))
    }
}
