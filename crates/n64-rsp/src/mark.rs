//! A cheap way back: [`Rsp::mark`] remembers the state, and [`Rsp::rewind`] makes it the same again. Our own, for a console that
//! lets the RSP run ahead of the processor and takes it back when the processor does something that it would have seen.
//!
//! **What it rests on:** between the mark and the rewind, the console lets the RSP make no call of the [`Bus`](crate::Bus) and makes
//! no access of its own ([`Rsp::run_to_call`] runs it that way). So IMEM, and all that is found ahead from it, stays the same, and DMEM
//! only changes by the program's own stores. The small fields are copied at the mark. DMEM is kept in lines of 64 bytes: before
//! the first store to a line after the mark, that line is copied, so a rewind only copies back what was stored to. An access, a row
//! of a DMA, a reset and a loaded state forget the mark, so a rewind after them gives `false` and changes nothing.

use crate::Rsp;
use crate::dma::Dma;
use crate::pipeline::Pipeline;
use crate::registers::Status;
use crate::rsp::Scalar;
use crate::vector::Vector;

/// What was remembered. None of it is in a state.
#[derive(Clone)]
pub(crate) struct Mark {
    /// Whether there is a mark.
    pub(crate) set: bool,
    /// The lines of DMEM that were copied since the mark, one bit for each. All of them while there is no mark, so that a store
    /// costs no more than a test of a bit then.
    pub(crate) copied: u64,
    clock: u64,
    status: Status,
    dma: Dma,
    pipeline: Pipeline,
    scalar: Scalar,
    vector: Vector,
    /// DMEM's lines as they were at the mark, where `copied` says so.
    dmem: Box<[u8; 4096]>,
    /// What was counted at the mark.
    accesses: crate::count::Accesses,
}

impl Default for Mark {
    fn default() -> Self {
        Self {
            set: false,
            copied: u64::MAX,
            clock: 0,
            status: Status::default(),
            dma: Dma::default(),
            pipeline: Pipeline::default(),
            scalar: Scalar::default(),
            vector: Vector::default(),
            dmem: Box::new([0; 4096]),
            accesses: crate::count::Accesses::default(),
        }
    }
}

/// It says nothing about the state.
impl PartialEq for Mark {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Mark {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Mark")
    }
}

impl Mark {
    /// Forgets the mark.
    #[inline(always)]
    pub(crate) fn forget(&mut self) {
        self.set = false;
        self.copied = u64::MAX;
    }
}

impl Rsp {
    /// **Remembers the state now,** for [`Rsp::rewind`]. A new mark takes the place of the old one. It copies the registers and starts
    /// to keep the lines of DMEM that are stored to.
    pub fn mark(&mut self) {
        let mark = &mut self.mark;
        mark.set = true;
        mark.copied = 0;
        mark.clock = self.clock;
        mark.status = self.status;
        mark.dma.clone_from(&self.dma);
        mark.pipeline = self.pipeline;
        mark.scalar.clone_from(&self.scalar);
        mark.vector.clone_from(&self.vector);
        mark.accesses = self.accesses;
    }

    /// **Makes the state the same as at the last mark,** as after [`Rsp::run_to`] up to the mark's time, and keeps the mark. It is only
    /// right if the RSP made no call of the [`Bus`](crate::Bus) since the mark but those that the console let through
    /// ([`Bus::may_call_ahead`](crate::Bus::may_call_ahead): reads of the RDP's registers and [`Bus::dpc_steady_until`](crate::Bus::dpc_steady_until),
    /// which change nothing of the RSP that this does not take back), and nobody else accessed it. `false` if there was no mark,
    /// or it was forgotten: by an access, a row of a DMA, a reset or a loaded state. Then nothing changes.
    pub fn rewind(&mut self) -> bool {
        let mark = &mut self.mark;
        if !mark.set {
            return false;
        }
        self.clock = mark.clock;
        self.status = mark.status;
        self.dma.clone_from(&mark.dma);
        self.pipeline = mark.pipeline;
        self.scalar.clone_from(&mark.scalar);
        self.vector.clone_from(&mark.vector);
        self.accesses = mark.accesses;
        let mut copied = core::mem::take(&mut mark.copied);
        while copied != 0 {
            let line = copied.trailing_zeros() as usize * 64;
            self.dmem[line..line + 64].copy_from_slice(&mark.dmem[line..line + 64]);
            copied &= copied - 1;
        }
        // What was known of loops that wait, and where a block was left, is from a later time.
        // What was known of loops that wait, also the console's answers about the RDP's registers, which may be about later times.
        self.wait.forget_dpc();
        self.blocks.leave();
        true
    }

    /// A store of the program to DMEM at this address follows. All stores write within the 40 bytes from the address's multiple of 16 on
    /// ([`crate::transfer`]: SRV from that multiple, the others from the address's multiple of 8, 16 bytes at most), so the lines of
    /// those are copied first, if they were not since the mark. As 40 bytes are less than a line, they are two lines at most.
    #[inline(always)]
    pub(crate) fn will_store(&mut self, address: u32) {
        let start = (address & 0xff0) as usize;
        let lines = 1u64 << (start >> 6) | 1u64 << (((start + 39) & 0xfff) >> 6);
        if self.mark.copied & lines != lines {
            self.copy_lines(lines);
        }
    }

    /// Copies these lines of DMEM for the mark, where it was not done yet.
    #[cold]
    #[inline(never)]
    fn copy_lines(&mut self, lines: u64) {
        let mut new = lines & !self.mark.copied;
        self.mark.copied |= new;
        while new != 0 {
            let line = new.trailing_zeros() as usize * 64;
            self.mark.dmem[line..line + 64].copy_from_slice(&self.dmem[line..line + 64]);
            new &= new - 1;
        }
    }
}
