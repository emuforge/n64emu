//! **The exit protocol, and what compiled code is given:** the frame. Its layout is fixed (`#[repr(C)]`), and [`Emit`](crate::Emit) has
//! its offsets, so that front ends never name them.
//!
//! A unit's function is `extern "C" fn(frame: *mut RawFrame, entry: u32) -> u32`. `entry` is the number of one of the unit's entries; the
//! result is a [`Stop`]. Before it returns, it writes [`RawFrame::next`], the key of where the run goes on, and the time left in
//! [`RawFrame::left`] is always current at a return and before each call into Rust.

/// Why a unit's function returned.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stop {
    /// The time limit was reached, at the end of a block: `next` is where to go on. It is the only way a run of the dispatcher ends that is
    /// not a contact.
    Limit = 0,
    /// The run goes on at `next`, which is outside this unit. The dispatcher ([`Jit::run`](crate::Jit::run)) looks it up and goes on
    /// without returning to the caller, if a unit has it.
    Leave = 1,
    /// **The rest of the console has to be seen:** a call into Rust changed something that the scheduler has to act on, such as an
    /// interrupt or a stop that moved before now. `next` is where to go on. [`Jit::run`](crate::Jit::run) returns.
    Contact = 2,
    /// The instruction at `next` is not compiled: the interpreter does one step ([`OnHost::interpret`](crate::OnHost::interpret)),
    /// and the run goes on. Each one is counted ([`Counts::fallbacks`](crate::Counts::fallbacks)); they should be rare.
    Fallback = 3,
    /// The words that the unit was made from are not those at `next` any more (code that changed itself, a DMA or a cache fill with other
    /// words). The unit is not used at that key until it is found again by its words.
    Changed = 4,
}

impl Stop {
    /// The stop with this number, which a unit's function returned. Any other number is a fault in the compiled code.
    #[must_use]
    pub const fn from_u32(stop: u32) -> Option<Self> {
        Some(match stop {
            0 => Self::Limit,
            1 => Self::Leave,
            2 => Self::Contact,
            3 => Self::Fallback,
            4 => Self::Changed,
            _ => return None,
        })
    }
}

/// What a unit's function did: why it stopped, where to go on, how many guest cycles it spent, and the front end's note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// Why.
    pub stop: Stop,
    /// The key of where the run goes on ([`FrontEnd::key`](crate::FrontEnd::key) has its form).
    pub next: u64,
    /// The guest's cycles that it spent, which the front end adds to the state's time: those of the blocks that ended, and what was
    /// spent in the middle of one ([`Emit::spend`](crate::Emit::spend), [`Call::spend`](crate::Call::spend)).
    pub cycles: u64,
    /// **What the unit noted for the front end's counters** ([`Emit::note`](crate::Emit::note)), such as why it left: 0 when it noted
    /// nothing. The dispatcher gives it to [`FrontEnd::noted`](crate::FrontEnd::noted). It means nothing to this crate.
    pub note: u32,
}

/// One of the console's memories, as compiled code sees it: where it starts, and the mask for an index into it, so that **no index
/// reaches outside it.** Its size is a power of two: `mask + 1` bytes.
///
/// **Only this crate's constructors make one** ([`RawRegion::of`] and the like, from a slice that is borrowed for as long as the unit runs),
/// so that a front end cannot give compiled code memory that it does not own: its fields are private.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawRegion {
    /// Where its first byte is.
    pub(crate) base: *mut u8,
    /// Its size less one. An access of `n` bytes at `index` uses `index & (mask & !(n - 1))`, so it is aligned and inside.
    pub(crate) mask: u64,
}

impl RawRegion {
    /// A region of no memory, for the places that a front end does not use. Compiled code never reads it: [`Emit`](crate::Emit) refuses
    /// a region past [`FrontEnd::REGIONS`](crate::FrontEnd::REGIONS).
    #[must_use]
    pub const fn none() -> Self {
        Self { base: std::ptr::null_mut(), mask: 0 }
    }

    /// A region of these bytes, whose length has to be a power of two. `None` when it is not.
    pub fn of(memory: &mut [u8]) -> Option<Self> {
        let size = memory.len();
        size.is_power_of_two().then(|| Self { base: memory.as_mut_ptr(), mask: size as u64 - 1 })
    }

    /// **A region of these words,** as bytes in the host's order (little-endian): word `n` is at byte `4 * n`. The number of words has to
    /// be a power of two. For memories that are kept as words, such as the processor's caches.
    pub fn of_words(memory: &mut [u32]) -> Option<Self> {
        let size = memory.len().checked_mul(4)?;
        size.is_power_of_two()
            .then(|| Self { base: memory.as_mut_ptr().cast(), mask: size as u64 - 1 })
    }

    /// The same for doublewords: doubleword `n` is at byte `8 * n`.
    pub fn of_doublewords(memory: &mut [u64]) -> Option<Self> {
        let size = memory.len().checked_mul(8)?;
        size.is_power_of_two()
            .then(|| Self { base: memory.as_mut_ptr().cast(), mask: size as u64 - 1 })
    }

    /// Its size in bytes, 0 for [`RawRegion::none`].
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        if self.base.is_null() { 0 } else { self.mask + 1 }
    }
}

/// **Refuses regions that are not of these sizes** ([`FrontEnd::FIXED`](crate::FrontEnd::FIXED)): units have them in their code.
///
/// # Panics
/// When there are fewer sizes than regions, or one of the first `count` regions has another size.
#[inline(always)]
pub(crate) fn check_fixed(regions: &[RawRegion; REGIONS], sizes: &[u32], count: usize) {
    let same = sizes.len() >= count
        && regions.iter().zip(sizes).take(count).all(|(region, &size)| {
            !region.base.is_null() && region.mask.wrapping_add(1) == u64::from(size)
        });
    assert!(same, "a region that is not of its fixed size");
}

/// The most regions that a front end can give.
pub const REGIONS: usize = 4;

/// What compiled code is given. **Only this crate makes one.** Its fields are in this order for [`Emit`](crate::Emit)'s offsets.
#[repr(C)]
#[derive(Debug)]
pub struct RawFrame {
    /// The guest state, of the front end's type.
    pub(crate) state: *mut u8,
    /// The rest of the console: a pointer to a `&mut H` of the host's type `H`, which can be unsized.
    pub(crate) host: *mut u8,
    /// The table of calls into Rust: one [`Slot`] for each.
    pub(crate) calls: *const Slot,
    /// The guest cycles that are left before the limit. A block subtracts its cycles at its end, and stops with [`Stop::Limit`] when this
    /// is 0 or less. A call into Rust can make it smaller (a stop that moved earlier) or add to what was spent (a cache miss).
    pub(crate) left: i64,
    /// `left` when the unit was entered.
    pub(crate) budget: i64,
    /// Where to go on, written before the function returns.
    pub(crate) next: u64,
    /// How far calls into Rust moved the limit earlier, in cycles that were taken from `left` without being spent. Compiled code never
    /// reads it: it keeps [`Exit::cycles`] right.
    pub(crate) moved: i64,
    /// Not 0 when a call into Rust asked the run to stop after it ([`Call::stop_now`](crate::Call::stop_now)).
    pub(crate) contact: u32,
    /// The unit's note ([`Exit::note`]), 0 at the entry.
    pub(crate) note: u32,
    /// The memories, made again after each call into Rust, as such a call may have moved them.
    pub(crate) regions: [RawRegion; REGIONS],
}

/// One entry of the table of calls: the function that compiled code calls, and the safe Rust function that it calls in turn.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    /// `extern "C" fn(frame: *mut RawFrame, slot: *const Slot, a: u64, b: u64) -> u64`, made for the front end's types.
    pub(crate) trampoline: *const u8,
    /// The front end's function, of type [`CallFn`](crate::CallFn) for its types.
    pub(crate) function: *const u8,
}

/// Offsets in [`RawFrame`], for [`Emit`](crate::Emit).
pub(crate) mod offset {
    use super::{RawFrame, RawRegion, Slot};
    use std::mem::offset_of;

    pub(crate) const STATE: i32 = offset_of!(RawFrame, state) as i32;
    pub(crate) const CALLS: i32 = offset_of!(RawFrame, calls) as i32;
    pub(crate) const LEFT: i32 = offset_of!(RawFrame, left) as i32;
    pub(crate) const NEXT: i32 = offset_of!(RawFrame, next) as i32;
    pub(crate) const CONTACT: i32 = offset_of!(RawFrame, contact) as i32;
    pub(crate) const NOTE: i32 = offset_of!(RawFrame, note) as i32;
    pub(crate) const REGIONS: i32 = offset_of!(RawFrame, regions) as i32;
    pub(crate) const REGION_SIZE: i32 = size_of::<RawRegion>() as i32;
    pub(crate) const REGION_BASE: i32 = offset_of!(RawRegion, base) as i32;
    pub(crate) const REGION_MASK: i32 = offset_of!(RawRegion, mask) as i32;
    pub(crate) const SLOT_SIZE: i32 = size_of::<Slot>() as i32;
    pub(crate) const SLOT_TRAMPOLINE: i32 = offset_of!(Slot, trampoline) as i32;
}
