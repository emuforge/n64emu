//! **Where compiled code is kept:** one region of memory, reserved once, with each unit's code right after the one before. So the code of
//! all units is in few pages, and adding a block needs no call to the system. The region is forge's (`forge-jit-memory`): the code is
//! written at one address and run from another, so that no page is both writable and executable, and new code is made visible to the
//! processor's instruction fetch before it is given out (on AArch64, the caches are synced over it).
//!
//! The region is never given back while the recompiler lives, as code in it may still be running from a pointer that a caller has.

use forge_jit_memory::CodeMemory;

/// The region.
pub struct Heap {
    memory: CodeMemory,
}

impl Heap {
    /// Reserves the region, of `size` bytes. `None` if the system gives no memory that can be run, or the host is not one that
    /// `forge-jit-memory` knows (Linux and Android on x86-64 and AArch64, and macOS on AArch64).
    pub fn new(size: usize) -> Option<Self> {
        Some(Self { memory: CodeMemory::new(size).ok()? })
    }

    /// Copies code into the region, at a multiple of 16 bytes, and gives where it runs. None when the region is full.
    pub fn add(&mut self, code: &[u8]) -> Option<*const u8> {
        self.memory.align(16);
        self.memory.push(code)
    }

    /// How many bytes are used.
    pub const fn used(&self) -> usize {
        self.memory.used()
    }
}
