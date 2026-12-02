//! Counts for developers: how often the rest of the console would have to stop for the RSP. The
//! standard way to run it does not use any of this, and no result depends on it.

use crate::cache::Kind;
use crate::{Bus, Rsp};

/// What [`Rsp::run_to_counted`] counts. It is not part of any state.
///
/// A stop is when the console has run up to the time of an event, lets the RSP run up to it, and asks for
/// the next one. `cycles / near_stops` is how far ahead [`Rsp::next_event`] is on average, and `cycles / far_stops` how
/// far [`Rsp::far_event`] would be, and `cycles / signal_stops` how far [`Rsp::next_signal`] is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// The cycles that the program's steps took. Time in which only a DMA ran is not in them, but its stops are.
    pub cycles: u64,
    /// The stops with the next step or the end of a DMA's row, as [`Rsp::next_event`] has them.
    pub near_stops: u64,
    /// The stops with the shortest way through the program, as [`Rsp::far_event`] has them.
    pub far_stops: u64,
    /// The stops with [`Rsp::next_signal`], which only looks for the interrupt and writes to the RDP's registers.
    pub signal_stops: u64,
    /// How often what is found ahead had to be found again for a change of IMEM.
    pub found: u64,
}

impl Rsp {
    /// What [`Rsp::next_event`] could be with the shortest way to an instruction that can be seen: over all ways that the program in
    /// IMEM could take, with two instructions in each cycle. A jump to an address in a register can lead to
    /// any of them. **It is only for counting how much this would help.** `next_event` does not use it.
    ///
    /// The same is true for it: it is never later than the first call to any function of [`Bus`], and always
    /// later than the last call. That also takes a few microseconds after each change of IMEM.
    pub fn far_event(&mut self) -> Option<u64> {
        let program = if self.status.halted {
            None
        } else {
            self.cache.look_ahead(&self.imem);
            let quiet = self.cache.quiet(Kind::Seen, self.scalar.pc, self.scalar.next_pc);
            (quiet != u16::MAX).then(|| self.clock.saturating_add(u64::from(quiet / 2)))
        };
        self.earlier(program)
    }

    /// The same as [`Rsp::run_to`], and it counts. It is much slower.
    pub fn run_to_counted<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B, counts: &mut Counts) {
        let before = self.cache.times_found();
        let mut far = self.far_event();
        let (mut signal, mut kind) = self.signal_bound::<true>();
        while let Some(next) = self.next_event().filter(|&next| next <= at) {
            // It can be between two steps. Then there is nothing to do, but it is a stop.
            if far.is_some_and(|far| far < next) {
                counts.far_stops += 1;
                far = self.far_event();
            }
            if signal.is_some_and(|signal| signal < next) {
                counts.signal_stops += 1;
                self.cache.bounds[kind] += 1;
                (signal, kind) = self.signal_bound::<true>();
            }
            let clock = self.clock;
            self.run_to(next, bus);
            counts.near_stops += 1;
            if far.is_some_and(|far| far <= next) {
                counts.far_stops += 1;
                far = self.far_event();
            }
            if signal.is_some_and(|signal| signal <= next) {
                counts.signal_stops += 1;
                self.cache.bounds[kind] += 1;
                (signal, kind) = self.signal_bound::<true>();
            }
            counts.cycles += self.clock - clock;
        }
        // A loop that is known to wait has no event of its own: the rest is passed here.
        let clock = self.clock;
        self.run_to(at, bus);
        counts.cycles += self.clock - clock;
        counts.found += self.cache.times_found() - before;
    }
}
