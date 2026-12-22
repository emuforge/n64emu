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
//! **A loop that reads the RDP's registers** (MFC0 from COP0's 8 to 15, and no other instruction with `UNSEEN`) is passed in the same way,
//! as long as those registers read the same. After each such round, [`Bus::dpc_steady_until`](crate::Bus::dpc_steady_until) is asked
//! from the round's last read on, for the registers that it read. The answer is used one round later, when it also covered all reads of
//! that round: then they all read what they read at the time that it was asked for, and so does each later round until the answer. Only the
//! rounds whose reads all come before it are passed, and [`Rsp::next_signal`] is that time at the earliest, as a round after it can read
//! something else and leave the loop. [`Rsp::next_event`] stays the next step, as each round that runs reads. If the registers change
//! otherwise, [`Rsp::dpc_changed`] forgets it.
//!
//! None of this is in a state, and nothing that the RSP does depends on it. [`Rsp::set_exact_waits`] runs each round, for comparing.

use crate::decode::{Instruction, Op, VECTOR};
use crate::pipeline::Pipeline;
use crate::registers::Status;
use crate::{Bus, Rsp, Scalar};

/// Whether an instruction changes something that [`Rsp::arrive`] does not compare, or uses the [`Bus`](crate::Bus): stores, all that
/// writes the vector unit's state, MTC0, and BREAK. MFC0 from the RSP's own registers only reads the DMA's registers and
/// SP_STATUS, and sets the semaphore, which is compared. MFC0 from the RDP's registers is noted apart ([`Wait::read_dpc`]).
pub(crate) fn is_unseen(instruction: &Instruction) -> bool {
    let op = instruction.op as u8;
    match instruction.op {
        Op::Mfc0 => false,
        Op::Mfc2 | Op::Cfc2 | Op::Vnop => false,
        Op::Mtc0 | Op::Break | Op::Mtc2 | Op::Ctc2 | Op::Sb | Op::Sh | Op::Sw => true,
        _ if (Op::Lbv as u8..=Op::Stv as u8).contains(&op) => true,
        _ => instruction.has(VECTOR),
    }
}

/// What is known of the last branch back. It can be forgotten at any time.
///
/// Its first fields are in this order for compiled code, which reads and writes them together ([`Offsets`](crate::recompile::Offsets)).
#[derive(Clone, Default)]
#[repr(C)]
pub(crate) struct Wait {
    /// Where the program was after that branch, and where it went.
    pub(crate) pc: u16,
    pub(crate) next_pc: u16,
    /// `unseen` then.
    pub(crate) count: u32,
    /// Whether the fields above are about the last branch back, and nothing else has changed since.
    pub(crate) known: bool,
    /// Whether the state below was copied there.
    pub(crate) copied: bool,
    /// Whether the last time there was the same as the time before, and nothing changed since. Then the RSP goes around the
    /// same loop until the DMA's row ends or the processor does something.
    pub(crate) proven: bool,
    /// The RDP's registers that were read since the last branch back.
    pub(crate) dpc_read: u8,
    /// How many instructions with [`UNSEEN`](crate::decode::UNSEEN) have run. It wraps.
    pub(crate) unseen: u32,
    /// When it was there.
    clock: u64,
    scalar: Scalar,
    pipeline: Pipeline,
    status: Status,
    /// Each round runs, for comparing.
    pub(crate) exact: bool,
    /// A recompiler left the check after a branch back to the interpreter ([`Rsp::defer_arrive`](crate::Rsp::defer_arrive)).
    pub(crate) deferred: bool,
    /// Rounds that were passed, and their cycles, for developers.
    pub(crate) rounds: u64,
    pub(crate) cycles: u64,
    /// The time of the last read of the RDP's registers.
    dpc_last: u64,
    /// The last answer of [`Bus::dpc_steady_until`](crate::Bus::dpc_steady_until): from the time that it was asked for, the registers in
    /// `dpc_mask` read the same until `dpc_until`. It stays true until [`Wait::forget_dpc`].
    dpc_mask: u8,
    dpc_until: u64,
    /// While `proven`: the time until which the rounds read the same from the RDP. `u64::MAX` is never, or that they do not read it.
    pub(crate) steady: u64,
    /// While `proven`: whether the rounds read the RDP's registers.
    pub(crate) reads_dpc: bool,
    /// The time of the last call of [`Bus::set_interrupt`](crate::Bus::set_interrupt) or [`Bus::write_dpc`](crate::Bus::write_dpc),
    /// for [`Rsp::run_to_signal`](crate::Rsp::run_to_signal), which clears it.
    pub(crate) signal: Option<u64>,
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

    /// The RDP's registers may have changed otherwise than the last answer said.
    pub(crate) fn forget_dpc(&mut self) {
        self.forget();
        self.dpc_mask = 0;
        self.dpc_until = 0;
    }

    /// Whether the RDP's registers were read since the last branch back.
    pub(crate) fn dpc_read_pending(&self) -> bool {
        self.dpc_read != 0
    }

    /// MFC0 from a register of the RDP, at this time.
    #[inline(always)]
    pub(crate) fn read_dpc(&mut self, at: u64, register: u8) {
        self.dpc_read |= 1 << (register & 7);
        self.dpc_last = at;
    }
}

impl Rsp {
    /// After a step with a jump or branch back that was taken: passes the whole rounds that end at `limit` or before, when the last one
    /// was the same as the one before. No step may start at `limit`. As [`Rsp::run_to_call`] runs (`QUIET`), it asks the console about
    /// the RDP's registers only if the console lets that through ([`Bus::may_call_ahead`](crate::Bus::may_call_ahead)).
    #[inline(never)]
    pub(crate) fn arrive<const MODE: u8, B: Bus + ?Sized>(&mut self, limit: u64, bus: &mut B) {
        let wait = &mut self.wait;
        let scalar = &self.scalar;
        let same = wait.known
            && wait.pc == scalar.pc
            && wait.next_pc == scalar.next_pc
            && wait.count == wait.unseen;
        // Until when the reads of the RDP's registers in this round are the same in each round after it.
        let read = core::mem::take(&mut wait.dpc_read);
        let mut steady = u64::MAX;
        if read != 0 {
            // The last answer covers all of this round's reads, which all came after the time that it was asked for.
            let covered = wait.dpc_mask & read == read && wait.dpc_last < wait.dpc_until;
            steady = 0;
            // Without asking, nothing is promised.
            if same
                && (MODE != crate::run::QUIET
                    || bus.may_call_ahead(crate::CallKind::DpcSteady, wait.dpc_last))
            {
                let until = bus.dpc_steady_until(wait.dpc_last, read);
                self.accesses.dpc_asks += 1;
                (wait.dpc_mask, wait.dpc_until) = (read, until);
                if covered {
                    steady = until;
                }
            }
        }
        // Nothing is promised, so the state is not compared either. A console that does not answer costs as before.
        if !same || steady <= wait.dpc_last {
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
        // The rounds after this one only do the same while they read the same.
        if steady <= self.clock {
            wait.proven = false;
            wait.clock = self.clock;
            return;
        }
        wait.proven = true;
        wait.steady = steady;
        wait.reads_dpc = read != 0;
        let round = self.clock - wait.clock;
        if !wait.exact {
            let rounds = limit.min(steady).saturating_sub(self.clock) / round;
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
        self.wait.proven.then(|| {
            let steady = (self.wait.steady != u64::MAX).then(|| self.wait.steady.max(self.clock));
            self.earlier(steady)
        })
    }

    /// The same for [`Rsp::next_event`]: a loop that reads the RDP's registers uses the [`Bus`] in each round that runs.
    #[inline]
    pub(crate) fn waits_quietly_until(&self) -> Option<Option<u64>> {
        (self.wait.proven && !self.wait.reads_dpc).then(|| self.earlier(None))
    }

    /// **The RDP's registers changed otherwise than [`Bus::dpc_steady_until`] said:** the processor wrote one, the RDP was reset,
    /// or a state was loaded. Call it after the change, and ask for [`Rsp::next_signal`] again. Without it, the RSP could pass rounds of a
    /// loop that waits for the RDP, and `next_signal` could be too late. It only forgets what was found of such loops.
    pub fn dpc_changed(&mut self) {
        self.wait.forget_dpc();
    }
}
