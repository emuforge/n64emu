//! **Fast HLE direct-RDRAM x86_64 dynarec for the N64 VR4300 processor.**
//!
//! Trades away cycle-exact cache-tag simulation for a direct-RDRAM fast path, flat 16 MiB demand-paged
//! PC-to-code table, inline SSE2 single/double FPU, 4 KiB dirty page tracking, and coarse RCP sync.

use std::fmt;

#[cfg(all(target_arch = "x86_64", unix))]
mod fastmem;
#[cfg(all(target_arch = "x86_64", unix))]
mod plan;
#[cfg(all(target_arch = "x86_64", unix))]
mod x64;

/// Failure creating or allocating space in the VR4300 fast HLE dynarec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Executable memory could not be mapped on this host.
    NoMemory,
    /// The executable code heap is full.
    Full,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoMemory => f.write_str("no executable memory for fast HLE dynarec"),
            Self::Full => f.write_str("fast HLE dynarec code heap is full"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(all(target_arch = "x86_64", unix))]
pub use fastmem::{FastCounts, FastmemJit};

/// Diagnostic counters for [`FastmemJit`].
#[cfg(not(all(target_arch = "x86_64", unix)))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastCounts {
    /// Calls to [`FastmemJit::run`].
    pub runs: u64,
    /// Entries from Rust into native code.
    pub entries: u64,
    /// Basic blocks compiled.
    pub blocks_compiled: u64,
    /// 4 KiB code pages invalidated by DMA or `CACHE` ops.
    pub page_invalidations: u64,
    /// Guest VR4300 instructions executed inside compiled code.
    pub compiled_instructions: u64,
    /// Guest instructions of loops that wait, which were passed and not executed.
    pub passed_instructions: u64,
    /// Guest VR4300 instructions stepped via interpreter fallback.
    pub interp_steps: u64,
    /// In-JIT cycle-limit sync hits.
    pub limit_hits: u64,
    /// Slow memory helper calls (MMIO, ROM, TLB, partial loads/stores).
    pub mem_slow_calls: u64,
    /// How often the TLB or the address space changed.
    pub tlb_changes: u64,
    /// Host nanoseconds spent compiling blocks.
    pub compile_nanos: u64,
    /// Bytes of hot machine code allocated.
    pub code_bytes: u64,
}

/// Fallback stub on hosts where the x86-64 Unix fast HLE dynarec is unavailable.
#[cfg(not(all(target_arch = "x86_64", unix)))]
#[derive(Debug)]
pub struct FastmemJit;

#[cfg(not(all(target_arch = "x86_64", unix)))]
impl FastmemJit {
    /// Returns [`Error::NoMemory`] on unsupported hosts so callers fall back to the interpreter.
    pub fn new() -> Result<Self, Error> {
        Err(Error::NoMemory)
    }

    /// Returns [`Error::NoMemory`] on unsupported hosts.
    pub fn new_lockstep() -> Result<Self, Error> {
        Err(Error::NoMemory)
    }

    /// First lockstep divergence reported, if any.
    #[must_use]
    pub fn lockstep_error(&self) -> Option<&str> {
        None
    }

    /// Number of compiled basic blocks verified cleanly in lockstep mode.
    #[must_use]
    pub const fn lockstep_checked_blocks(&self) -> u64 {
        0
    }

    /// Discards compiled blocks (no-op on unsupported hosts).
    pub fn forget(&mut self) {}

    /// Returns zeroed diagnostic counters.
    #[must_use]
    pub fn counts(&self) -> FastCounts {
        FastCounts::default()
    }

    /// Runs the interpreter directly on unsupported hosts.
    pub fn run<B: n64_vr4300::Bus>(
        &mut self,
        cpu: &mut n64_vr4300::Vr4300,
        bus: &mut B,
        until: u64,
    ) {
        cpu.run(bus, until);
    }
}
