//! **Calls from compiled code into Rust,** for what a unit does not do itself: an access to the rest of the console, a cache miss, an
//! instruction's rare case. The front end writes them as safe Rust functions ([`CallFn`]); this crate makes the `extern "C"` function that
//! compiled code calls, which turns the frame's pointers back into references, calls it, and makes the regions again.
//!
//! A call is slow next to compiled code (an indirect call, and the regions made again), so a unit should call out only where the console
//! has to be seen, and never for ordinary instructions.

use crate::FrontEnd;
use crate::frame::{RawFrame, Slot};

/// A function that compiled code can call, with two arguments and a result. What they mean is the front end's.
pub type CallFn<F> = for<'a> fn(&mut Call<'a, F>, u64, u64) -> u64;

/// What a [`CallFn`] is given: the state, the rest of the console, and the time left before the limit.
pub struct Call<'a, F: FrontEnd> {
    /// The guest state.
    pub state: &'a mut F::State,
    /// The rest of the console.
    pub host: &'a mut F::Host,
    pub(crate) frame: &'a mut RawFrame,
}

impl<F: FrontEnd> Call<'_, F> {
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
    /// spends nothing.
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

/// A front end's table of calls. [`Emit::call`](crate::Emit::call) names one by its number in the table, in the order given here.
pub struct Calls<F: FrontEnd> {
    pub(crate) slots: Box<[Slot]>,
    _front: std::marker::PhantomData<fn(F)>,
}

impl<F: FrontEnd> Calls<F> {
    /// The table of these functions.
    #[must_use]
    pub fn new(functions: &[CallFn<F>]) -> Self {
        let slots = functions
            .iter()
            .map(|&function| Slot {
                trampoline: trampoline::<F> as *const u8,
                function: function as *const u8,
            })
            .collect();
        Self { slots, _front: std::marker::PhantomData }
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

impl<F: FrontEnd> std::fmt::Debug for Calls<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Calls").field("len", &self.slots.len()).finish()
    }
}

/// What compiled code calls for a slot of a [`Calls<F>`].
///
/// # Safety
/// `frame` is the frame that [`Engine::enter`](crate::Engine::enter) made for a run with a front end of type `F`, with pointers from its
/// `&mut F::State` and `&mut F::Host`, which it does not use while compiled code runs. Compiled code does not touch memory while this runs,
/// so the references made here are the only ones. `slot` is one of that run's `Calls<F>`, whose `function` is a [`CallFn<F>`].
unsafe extern "C" fn trampoline<F: FrontEnd>(
    frame: *mut RawFrame,
    slot: *const Slot,
    a: u64,
    b: u64,
) -> u64 {
    // SAFETY: as above.
    let (frame, slot) = unsafe { (&mut *frame, &*slot) };
    // SAFETY: `Calls::new` made `function` from a `CallFn<F>`, and this is only called through a `Calls<F>`'s slot.
    let function: CallFn<F> = unsafe { std::mem::transmute::<*const u8, CallFn<F>>(slot.function) };
    // SAFETY: as above: the frame's state and host are a `&mut F::State` and a `&mut F::Host` that nothing else uses now, and they are
    // not inside the frame, which lives on `Engine::enter`'s stack.
    let (state, host) =
        unsafe { (&mut *frame.state.cast::<F::State>(), &mut *frame.host.cast::<F::Host>()) };
    let result =
        function(&mut Call { state: &mut *state, host: &mut *host, frame: &mut *frame }, a, b);
    frame.regions = F::regions(state, host);
    result
}
