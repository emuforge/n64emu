//! **Where compiled code is kept:** one region of memory that can be read, written and run, reserved once, with each block's code right
//! after the one before. So the code of all blocks is in few pages, and adding a block needs no call to the system.
//!
//! The region is never given back while the recompiler lives, as code in it may still be running from a pointer that a caller has.

use region::{Allocation, Protection};

/// How much is reserved: 256 MB, more than all the blocks of a game need.
const SIZE: usize = 256 << 20;

/// The region, and how much of it is used.
pub struct Heap {
    region: Allocation,
    used: usize,
}

impl Heap {
    /// Reserves the region.
    ///
    /// # Panics
    /// If the system gives no memory that can be written and run.
    pub fn new() -> Self {
        let region = region::alloc(SIZE, Protection::READ_WRITE_EXECUTE)
            .expect("memory for compiled code that can be written and run");
        Self { region, used: 0 }
    }

    /// Copies code into the region, and gives where it is. None when the region is full.
    pub fn add(&mut self, code: &[u8]) -> Option<*const u8> {
        let at = self.used.next_multiple_of(16);
        if at + code.len() > SIZE {
            return None;
        }
        let base = self.region.as_mut_ptr::<u8>();
        // SAFETY: `at + code.len()` is inside the region, which this owns and nothing else writes. Code that runs is before `at`, as
        // each block is only given out after it was copied.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), base.add(at), code.len());
        }
        self.used = at + code.len();
        // x86-64 sees what was written in its instruction cache. Other hosts would need the cache flushed here.
        #[cfg(not(target_arch = "x86_64"))]
        compile_error!(
            "the recompiler's code heap only flushes nothing, which is right on x86-64 only"
        );
        // SAFETY: as above.
        Some(unsafe { base.add(at) }.cast_const())
    }

    /// How many bytes are used.
    pub const fn used(&self) -> usize {
        self.used
    }
}
