//! The RDP, and the VI's filters, on Vulkan.
//!
//! **The interface is emuforge's, and what is behind it is a port of paraLLEl-RDP** (MIT; `ATTRIBUTION.md`).
//! It knows no time, no registers of the command interface and no console: it gets commands, RDRAM and the VI's registers,
//! and gives back RDRAM and a picture. **How long the GPU takes is never seen.** The console decides from its own
//! time when a command's results are there, and calls `Rdp::finish` before anything can see them.
//!
//! **What its type `Rdp` has** (the names are fixed, and the port writes them):
//! - `new(gpu, rdram_size) -> Result<Rdp, String>`. `gpu` is a Vulkan device that the front end has (handles and queue), or one that
//!   this crate makes itself. It needs no window. Nothing is opened before that call.
//! - `length(first: u64) -> usize` (a free function): how many 64-bit words the command that starts with `first` has.
//! - `commands(&mut self, words: &[u64], memory: &mut Rdram)`: whole commands only. The console cuts them, with `length`.
//! - `Rdram`: the type of this crate that has the memory and implements [`Memory`]. `Rdp` makes it.
//! - `finish(&mut self, memory: &mut Rdram)`: all of them are done, and `memory` is as the RDP left it.
//! - `pending(&self) -> &[Range<u32>]`: what the commands since the last `finish` could read or write in RDRAM. **It may be too
//!   much, and never too little.** The console calls `finish` before anything else reads there, and before anything writes there.
//! - `picture(&mut self, registers: &ViRegisters, memory: &mut Rdram, rgba: &mut Vec<u8>) -> (u32, u32)`: the VI's picture with its filters. Later,
//!   a GPU image too, so that nothing has to be copied.
//! - Its state (the ninth bits of RDRAM, TMEM, and every register that commands set), saved with `forge-state` after a `finish`.
//!   A state from one GPU works on another.
//! - Reset, and a fresh start after the GPU is lost: an error that the console can report, and never a panic.
//!
//! **The same commands give the same bytes on every driver.** A test compares two drivers where there are two.
#![deny(unsafe_code)]

/// The main memory as the RDP and the console share it. Who owns the bytes, and how the GPU reaches them, is
/// this crate's to decide. The console only has these calls, and they are safe.
pub trait Memory {
    /// Its bytes, in the N64's order. The console calls `finish` first, where `pending` says so.
    fn bytes(&mut self) -> &mut [u8];

    /// The processor or a DMA wrote here. It also changes the ninth bits: see the port's documentation for how.
    fn wrote(&mut self, range: std::ops::Range<u32>);
}

/// The VI's registers, in their order from 04400000.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViRegisters(pub [u32; 14]);
