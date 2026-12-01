//! The RSP: its scalar and vector units, its two memories of 4 KB, its DMA and its registers (SP_*).
//!
//! **The interface is emuforge's, and what is behind it is a port of the RSP of ares** (ISC; `ATTRIBUTION.md`).
//! It knows the console only as a [`Bus`]. Time is in the RCP's cycles since power-on (62.5 MHz).
//!
//! **What its type `Rsp` has:**
//! - `new()`, `reset(at)`, and all state as plain data that is `Clone + Debug + PartialEq` and saved with `forge-state`.
//! - `run_to(&mut self, at, bus)` runs up to that time **and at it**, and does nothing while it is halted but for its DMA.
//!   What starts at `at` or before can last longer ([`Rsp::LONGEST_STEP`]), but does nothing after `at`. In any pieces, the result is the same.
//! - `read(&mut self, at, address, bus) -> u32` and `write(&mut self, at, address, value, bus)` for what the processor
//!   sees at 04000000 to 040BFFFF. **At the same time, the RSP goes first,** and then the access. What a write starts comes later than `at`.
//! - `next_event(&self) -> Option<u64>`: the first time at which something outside could see it do something by
//!   itself (an interrupt, a DMA that ends, a change to its status), or it could use something outside. **Too early is fine, and too late never.**
//!   It is always later than the last `run_to`, also after `read`, `write`, `reset` and a loaded state. **Each of these can
//!   change it,** so ask again after each.
//! - Room for a second way to run it that gives the same state (a recompiler, in a crate of its own).
//!
//! **Times do not go back:** each call has the same `at` as the one before, or a later one. A loaded state goes on from the time that it was saved at.
//!
//! **How its parts are split,** so that a recompiler can be added later: [`decode`] says what each instruction is and what it uses, [`pipeline`]
//! how long it takes, and [`vector`], [`transfer`] and [`Rsp::execute`] what it does. Only `run` fetches and pairs them. The
//! fields of [`Rsp`] are public for that and for tests. **The console only uses its functions.**
#![forbid(unsafe_code)]

mod cache;
pub mod decode;
mod divide;
mod dma;
mod execute;
pub mod pipeline;
mod registers;
mod rsp;
mod run;
mod state;
pub mod transfer;
pub mod vector;

pub use dma::{Direction, Dma, Transfer, row_cycles};
pub use registers::Status;
pub use rsp::{Rsp, Scalar};

/// What the RSP is connected to. Each call has `at`, the RCP cycle at which it happens.
pub trait Bus {
    /// How many RCP cycles a row of a DMA takes that starts now. **It is called once for each row, when the row starts,**
    /// and the time is fixed from then on: what else uses RDRAM later does not change it. `write` is true when RDRAM
    /// is written. With 0, the row takes one cycle.
    ///
    /// **It may change nothing that others can see,** but for the console's own record of who uses RDRAM. The RSP adds
    /// nothing between rows, as in the base. Whether the console does is not known.
    /// [`row_cycles`] gives the time when nothing else uses RDRAM.
    ///
    /// The time that it gave is in the state, so a state from the middle of a row does not call it again.
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32;

    /// Copies a whole row of a DMA from RDRAM into `data`. **It is called once for each row, when the row ends,** and the RSP's
    /// memory has the data from then on. The address has 24 bits, and a row can go past the last one: it goes on at 0.
    /// Addresses past the memory read as zero.
    ///
    /// When the bytes of a row really move on the console is not known. Here, all of them do at its end, as in the base.
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]);

    /// The other way, also once for each row, when it ends. `data` is what is in the RSP's memory then. What goes past RDRAM is lost.
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]);

    /// Reads a register of the RDP's command interface (0 to 7, which are COP0's registers 8 to 15).
    fn read_dpc(&mut self, at: u64, register: u8) -> u32;

    /// Writes one. **It can start the RDP on commands that are in RDRAM or in DMEM,** so the RSP gives its DMEM too.
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]);

    /// The SP interrupt is set (`true`) or cleared.
    fn set_interrupt(&mut self, at: u64, on: bool);
}
