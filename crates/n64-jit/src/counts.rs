//! **Counters before speed:** each front end and the scheduler report them from the first day, so that short calls,
//! compiling during play and fallbacks are seen before any other work. They are for developers, and change nothing that comes out.

/// How many kinds of [`Stop`](crate::Stop) there are.
pub const STOPS: usize = 5;

/// What a [`Jit`](crate::Jit) did since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Calls of [`Jit::run`](crate::Jit::run): how often the scheduler entered the recompiler.
    pub runs: u64,
    /// The cycles per call of [`Jit::run`](crate::Jit::run): the target is thousands.
    pub run_cycles: CallStats,
    /// Units entered, from the scheduler or from another unit.
    pub entries: u64,
    /// The entries that came from another unit, in the same frame ([`FrontEnd::EXIT_IS_KEY`](crate::FrontEnd::EXIT_IS_KEY)).
    pub followed: u64,
    /// Guest cycles that compiled code spent.
    pub compiled_cycles: u64,
    /// Guest cycles that the interpreter spent inside a run: in fallbacks, and at keys without a unit.
    pub interpreted_cycles: u64,
    /// The exits of units, by [`Stop`](crate::Stop) as a number.
    pub stops: [u64; STOPS],
    /// Steps of the interpreter for [`Stop::Fallback`](crate::Stop::Fallback).
    pub fallbacks: u64,
    /// Steps of the interpreter at keys that no unit has (yet), and after a unit found its words changed ([`Stop::Changed`](crate::Stop::Changed)).
    pub not_compiled: u64,
    /// Steps of the interpreter up to the limit, after a unit stopped before it as its next block would have passed it
    /// ([`Emit::begin_block`](crate::Emit::begin_block)).
    pub limit_steps: u64,
    /// Units compiled at the start, from the [`HotList`](crate::HotList).
    pub compiled_at_start: u64,
    /// **Units compiled during play:** the target is none after the first run of a game.
    pub compiled_in_play: u64,
    /// The host's time that compiling took, in nanoseconds, on all threads. **It is the host's clock,** only reported.
    pub compile_nanos: u64,
    /// The part of it in which the game waited: all of it, but for what another thread did ([`Jit::set_compile_in_background`](crate::Jit::set_compile_in_background)).
    pub held_nanos: u64,
    /// The longest time that the game waited for one unit.
    pub longest_held_nanos: u64,
    /// **Units compiled as pieces** beside others of the same source, for a key that none of them had (included in
    /// [`Counts::compiled_in_play`]).
    pub pieces: u64,
    /// Units that were found again by their words, instead of being compiled again.
    pub found_again: u64,
    /// Keys that were entered again at once after a [`Stop::Changed`](crate::Stop::Changed), as the front end found the words the same
    /// ([`FrontEnd::recheck`](crate::FrontEnd::recheck)).
    pub rechecked: u64,
    /// Bytes of machine code.
    pub code_bytes: u64,
    /// Units compared with the interpreter ([`Check::Lockstep`](crate::Check::Lockstep)).
    pub compared: u64,
}

/// **How long the calls into one part run:** how many there were, the cycles in all, and how many fell in each power of two of cycles per
/// call. The scheduler keeps one for each part it calls (the processor, the RSP, the RDP, the AI...), and the front ends one for their runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallStats {
    /// Calls.
    pub calls: u64,
    /// Cycles in all, in the part's own cycles.
    pub cycles: u64,
    /// Calls by the cycles that each ran: `[0]` for 0, `[n]` for `2^(n-1)` up to `2^n - 1`, and the last for all that are more.
    pub by_length: [u64; 24],
}

impl CallStats {
    /// Counts a call that ran these cycles.
    pub fn add(&mut self, cycles: u64) {
        self.calls += 1;
        self.cycles += cycles;
        let bucket = (u64::BITS - cycles.leading_zeros()) as usize;
        self.by_length[bucket.min(self.by_length.len() - 1)] += 1;
    }

    /// Cycles per call, on average; 0 with no calls.
    #[must_use]
    pub fn mean(&self) -> f64 {
        if self.calls == 0 { 0.0 } else { self.cycles as f64 / self.calls as f64 }
    }

    /// What was counted since `before`, which is an earlier copy of this one (for each frame).
    #[must_use]
    pub fn since(&self, before: &Self) -> Self {
        let mut by_length = self.by_length;
        for (now, then) in by_length.iter_mut().zip(before.by_length) {
            *now -= then;
        }
        Self { calls: self.calls - before.calls, cycles: self.cycles - before.cycles, by_length }
    }
}
