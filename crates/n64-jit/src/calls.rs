//! **Calls from compiled code into Rust,** for what a unit does not do itself: an access to the rest of the console, a cache miss, an
//! instruction's rare case. The front end writes them as safe Rust functions ([`CallFn`]), by their numbers for each type of host that it
//! runs on ([`OnHost::call`]); this crate makes the `extern "C"` function that compiled code calls, which turns the frame's pointers back into
//! references, calls it, and makes the regions again.
//!
//! **A unit's code does not depend on the host:** it calls the `n`th entry of the frame's table, which [`Jit::run`](crate::Jit::run) fills
//! for the host of that run. So every host's list has to have the same calls in the same order.
//!
//! A call is slow next to compiled code (an indirect call, and the regions made again), so a unit should call out only where the console
//! has to be seen, and never for ordinary instructions.

use std::marker::PhantomData;

use crate::FrontEnd;
use crate::frame::{RawFrame, Slot};
use crate::jit::OnHost;

/// A function that compiled code can call, on a host of type `H`, with two arguments and a result. What they mean is the front end's.
pub type CallFn<F, H> = for<'a> fn(&mut Call<'a, F, H>, u64, u64) -> u64;

/// What a [`CallFn`] is given: the state, the rest of the console, and the time left before the limit.
pub struct Call<'a, F: FrontEnd, H: ?Sized> {
    /// The guest state.
    pub state: &'a mut F::State,
    /// The rest of the console.
    pub host: &'a mut H,
    pub(crate) frame: &'a mut RawFrame,
}

impl<F: FrontEnd, H: ?Sized> Call<'_, F, H> {
    /// The guest cycles that are left before the limit, after what the unit spent so far. It is current: a unit writes it before each call.
    #[must_use]
    pub fn left(&self) -> i64 {
        self.frame.left
    }

    /// The guest cycles that the unit spent since it was entered, up to this call. With [`FrontEnd::now`](crate::FrontEnd::now) of the
    /// state at the entry, it is the time now.
    #[must_use]
    pub fn spent(&self) -> u64 {
        u64::try_from(self.frame.budget - self.frame.left - self.frame.moved).unwrap_or(0)
    }

    /// The call spent these guest cycles more than the block counted, as on a cache miss or a wait for the bus.
    pub fn spend(&mut self, cycles: u64) {
        self.frame.left = self.frame.left.saturating_sub(i64::try_from(cycles).unwrap_or(i64::MAX));
    }

    /// The limit is now `cycles` from here, if that is earlier than it was: something that the scheduler has to see happens then. It
    /// spends nothing, and holds for the rest of the run of the dispatcher.
    pub fn stop_within(&mut self, cycles: u64) {
        let limit = i64::try_from(cycles).unwrap_or(i64::MAX);
        if limit < self.frame.left {
            self.frame.moved += self.frame.left - limit;
            self.frame.left = limit;
        }
    }

    /// **The run stops after this call** ([`Stop::Contact`](crate::Stop::Contact)), if the unit made it with `may_stop`
    /// ([`Emit::call`](crate::Emit::call)): the scheduler has to see what it did now. It spends nothing.
    pub fn stop_now(&mut self) {
        self.frame.contact = 1;
    }
}

/// The most calls into Rust that a front end can have.
pub const MOST_CALLS: usize = 16;

/// **The table of calls for a host of type `H`:** what the frame points to while a unit runs on such a host. Its places from
/// [`FrontEnd::CALL_COUNT`] on are empty, and no unit has a call of them.
///
/// A caller that runs often on one type of host keeps one ([`Jit::run_with`](crate::Jit::run_with)). Whether a table is for a host is in
/// its type, and not found by comparing functions: one can have several addresses, one in each part of the program that it is
/// compiled into.
pub struct Slots<F, H: ?Sized>([Slot; MOST_CALLS], PhantomData<fn(&mut F, &mut H)>);

impl<F: OnHost<H>, H: ?Sized> Default for Slots<F, H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: OnHost<H>, H: ?Sized> Slots<F, H> {
    /// The table for `F` on `H`.
    #[must_use]
    #[inline(always)]
    pub fn new() -> Self {
        const { assert!(F::CALL_COUNT <= MOST_CALLS, "too many calls into Rust") };
        Self(
            std::array::from_fn(|number| {
                if number < F::CALL_COUNT {
                    let function = F::call(number);
                    Slot {
                        trampoline: trampoline::<F, H> as *const u8,
                        function: function as *const u8,
                    }
                } else {
                    Slot { trampoline: std::ptr::null(), function: std::ptr::null() }
                }
            }),
            PhantomData,
        )
    }

    /// Where it starts, for the frame.
    pub(crate) const fn as_ptr(&self) -> *const Slot {
        self.0.as_ptr()
    }
}

/// What compiled code calls for a slot of [`Slots`] for `F` and `H`.
///
/// # Safety
/// `frame` is the frame that the engine made for a run with a front end of type `F` on a host of type `H`, with a pointer from its
/// `&mut F::State` and one to a `&mut H` on its stack (a host can be unsized, so the frame points to the reference), which it does not use
/// while compiled code runs. Compiled code does not touch memory while this runs, so
/// the references made here are the only ones. `slot` is one that [`Slots::new`] made for `F` and `H`, whose `function` is a
/// [`CallFn<F, H>`].
unsafe extern "C" fn trampoline<F: OnHost<H>, H: ?Sized>(
    frame: *mut RawFrame,
    slot: *const Slot,
    a: u64,
    b: u64,
) -> u64 {
    // SAFETY: as above.
    let (frame, slot) = unsafe { (&mut *frame, &*slot) };
    // SAFETY: `slot` made `function` from a `CallFn<F, H>`, and this trampoline is only in slots made for `F` and `H`.
    let function: CallFn<F, H> =
        unsafe { std::mem::transmute::<*const u8, CallFn<F, H>>(slot.function) };
    // SAFETY: as above: the frame's state is a `&mut F::State` and its host points to a `&mut H` on the engine's stack, which nothing else
    // uses now; neither is inside the frame.
    let (state, host): (&mut F::State, &mut H) =
        unsafe { (&mut *frame.state.cast::<F::State>(), &mut **frame.host.cast::<&mut H>()) };
    let result =
        function(&mut Call { state: &mut *state, host: &mut *host, frame: &mut *frame }, a, b);
    let regions = F::regions(state, host);
    if F::FIXED.is_some() {
        // The unit goes on with the addresses that it read at its start
        assert!(
            regions[..F::REGIONS] == frame.regions[..F::REGIONS],
            "a call moved a fixed region"
        );
    } else {
        frame.regions = regions;
    }
    result
}
