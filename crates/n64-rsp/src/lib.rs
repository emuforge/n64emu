//! The RSP: its scalar and vector units, its two memories of 4 KB, its DMA and its registers (SP_*).
//!
//! **The interface is emuforge's, and what is behind it is a port of the RSP of ares** (ISC; `ATTRIBUTION.md`).
//! It knows the console only as a [`Bus`]. Time is in the RCP's cycles since power-on (62.5 MHz).
//!
//! **What its type `Rsp` has** (the names are fixed, and the port writes them):
//! - `new()`, `reset(at)`, and all state as plain data that is `Clone + Debug + PartialEq` and saved with `forge-state`.
//! - `run_to(&mut self, at, bus)` runs up to that time, and does nothing while it is halted. **It may not pass `at`,**
//!   unless one instruction needs it, and then says by how much at most. In any pieces, the result is the same.
//! - `read(&mut self, at, address, bus) -> u32` and `write(..., value, mask, bus)` for what the processor
//!   sees at 04000000 to 040BFFFF. The console has run it up to `at` first.
//! - `next_event(&self) -> Option<u64>`: the first time at which something outside could see it do something by
//!   itself (an interrupt, a DMA that ends, a change to its status). **Too early is fine, and too late never.**
//! - Room for a second way to run it that gives the same state (a recompiler, in a crate of its own).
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
    /// Copies from RDRAM into `data` for one row of a DMA, and returns how many RCP cycles it takes.
    /// What the RSP adds between rows is its own. Addresses past the memory read as zero.
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) -> u32;

    /// The other way. What goes past the memory is lost.
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) -> u32;

    /// Reads a register of the RDP's command interface (0 to 7, which are COP0's registers 8 to 15).
    fn read_dpc(&mut self, at: u64, register: u8) -> u32;

    /// Writes one. **It can start the RDP on commands that are in RDRAM or in DMEM,** so the RSP gives its DMEM too.
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]);

    /// The SP interrupt is set (`true`) or cleared.
    fn set_interrupt(&mut self, at: u64, on: bool);
}
