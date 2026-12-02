//! **What a recompiler of the RSP gets** (experimental): runs of steps without a branch, BREAK, COP0's registers or a delay slot, with
//! their pairs and cycles found ahead by [`crate::block`], to run in compiled code. Such steps call no [`Bus`](crate::Bus) and cannot
//! halt, so the blocks' own loop does all that is around them: the time, the program counter, loops that wait, and where a block is
//! left. Our own. The recompiler itself, with all of its `unsafe`, is a crate of its own.

use crate::decode::decode;
use crate::{Bus, Rsp};

/// A step for a recompiler: one instruction, or two that run beside each other, and the cycles that the step takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Planned {
    /// The first instruction's word.
    pub first: u32,
    /// The second one's, if there are two.
    pub second: Option<u32>,
    /// The cycles of the step.
    pub cycles: u8,
}

/// A recompiler.
pub trait Recompiler {
    /// Code for these steps, or `None`. The same steps can be asked for again, after IMEM changed and came back.
    fn compile(&mut self, steps: &[Planned]) -> Option<u32>;

    /// Runs code: its first step, and each further one while the cycles of the steps before it are less than `budget`. Gives how many
    /// steps ran. All that they do is to the RSP's registers, the vector unit and DMEM, and the time and the program counter are the
    /// caller's.
    fn run(&mut self, code: u32, rsp: &mut Rsp, budget: u64) -> usize;
}

/// Where the recompiler is kept. A copy of the RSP has none, and it is not in a state.
#[derive(Default)]
pub(crate) struct Slot(Option<Box<dyn Recompiler>>);

impl Slot {
    /// Whether there is one.
    #[inline(always)]
    pub(crate) fn is_some(&self) -> bool {
        self.0.is_some()
    }

    /// Takes it out, for a call.
    #[inline(always)]
    pub(crate) fn take(&mut self) -> Option<Box<dyn Recompiler>> {
        self.0.take()
    }

    /// Puts it back.
    #[inline(always)]
    pub(crate) fn set(&mut self, recompiler: Box<dyn Recompiler>) {
        self.0 = Some(recompiler);
    }
}

impl Clone for Slot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

/// It says nothing about the state.
impl PartialEq for Slot {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Slot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() { "Recompiler" } else { "None" })
    }
}

/// A console for instructions that call none of it.
struct Nothing;

impl Bus for Nothing {
    fn dma_time(&mut self, _: u64, _: u32, _: usize, _: bool) -> u32 {
        1
    }
    fn dma_read(&mut self, _: u64, _: u32, _: &mut [u8]) {}
    fn dma_write(&mut self, _: u64, _: u32, _: &[u8]) {}
    fn read_dpc(&mut self, _: u64, _: u8) -> u32 {
        0
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {}
    fn set_interrupt(&mut self, _: u64, _: bool) {}
}

impl Rsp {
    /// Uses this recompiler for the runs of steps that it can do, or none. Experimental.
    pub fn set_recompiler(&mut self, recompiler: Option<Box<dyn Recompiler>>) {
        self.recompiler = Slot(recompiler);
    }

    /// For a recompiler: does what one instruction does that calls no [`Bus`](crate::Bus) and is no branch, as the interpreter does.
    pub fn execute_alone(&mut self, word: u32) {
        let op = decode(word).op;
        let at = self.clock;
        self.execute_word(op, word, at, &mut Nothing);
    }

    /// For a recompiler: a store to DMEM at this address follows, which [`Rsp::mark`] has to know of.
    pub fn store_follows(&mut self, address: u32) {
        self.will_store(address);
    }

    /// For a recompiler: the lines of DMEM that [`Rsp::mark`] has copied, one bit for each 64 bytes. While this has all bits of a store's
    /// lines, [`Rsp::store_follows`] does not have to be called.
    #[must_use]
    pub fn copied_lines(&mut self) -> &mut u64 {
        &mut self.mark.copied
    }
}
