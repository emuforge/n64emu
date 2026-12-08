//! Time: how the clocks are turned into each other, and the list of what happens next.
//!
//! **All times are in ticks of 187.5 MHz since power-on,** where nothing else is said. The processor's
//! cycle is 2 of them, and the RCP's is 3. Both are whole numbers of ticks, as 93.75 and 62.5 MHz have a ratio
//! of 3 to 2. A reset does not set the time back.

use forge_state::state_struct;

/// How many ticks a second has.
pub(crate) const TICKS: u64 = 187_500_000;
/// How many ticks a cycle of the processor has.
pub(crate) const PROCESSOR: u64 = 2;
/// How many ticks a cycle of the RCP has.
pub(crate) const RCP: u64 = 3;
/// It never happens.
pub(crate) const NEVER: u64 = u64::MAX;
/// Times in a state are below this, so that no sum of them is too large. It is over 24 years.
pub(crate) const LAST: u64 = 1 << 57;

/// The time of an RCP cycle, which can be [`NEVER`].
pub(crate) fn of_rcp(cycle: u64) -> u64 {
    cycle.saturating_mul(RCP)
}

/// The processor's first cycle that is not before this time. **An access in an earlier cycle is before it,
/// and one in this cycle is not,** so the processor can run up to it and no further.
pub(crate) fn to_processor(time: u64) -> u64 {
    if time == NEVER { NEVER } else { time.div_ceil(PROCESSOR) }
}

/// A clock that has no whole number of ticks in its cycle: `cycles` of them take `ticks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ratio {
    ticks: u64,
    cycles: u64,
}

impl Ratio {
    /// A clock of `hertz / parts` cycles a second.
    pub(crate) const fn new(hertz: u64, parts: u64) -> Self {
        let (ticks, cycles) = (TICKS * parts, hertz);
        let (mut a, mut b) = (ticks, cycles);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        Self { ticks: ticks / a, cycles: cycles / a }
    }

    /// The edge that comes `cycles` cycles after this one.
    pub(crate) fn after(self, edge: Edge, cycles: u64) -> Edge {
        let sum = edge.rest + cycles * self.ticks;
        Edge { at: edge.at + sum / self.cycles, rest: sum % self.cycles }
    }

    /// How many whole cycles are left at `time` until an edge that is not before it.
    pub(crate) fn until(self, time: u64, edge: Edge) -> u64 {
        ((edge.at - time) * self.cycles + edge.rest) / self.ticks
    }

    /// How many cycles there are in a second, as a fraction.
    pub(crate) const fn hertz(self) -> (u64, u64) {
        (TICKS * self.cycles, self.ticks)
    }

    /// Whether an edge of this clock can be like this.
    pub(crate) fn has(self, edge: Edge) -> bool {
        edge.rest < self.cycles
    }
}

/// An edge of such a clock. **What is left of a tick is kept, so no time is lost,** however many steps
/// it is counted in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edge {
    /// The tick that it is in.
    pub(crate) at: u64,
    /// How far into the tick it is, in parts of the ratio's `cycles`.
    rest: u64,
}
state_struct!(Edge { at, rest });

/// What can happen by itself. **At the same time, they happen in this order.**
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Event {
    /// The RSP could be seen, or use something outside. It is first: what it does in a cycle comes before what
    /// anything else does at that time.
    Rsp,
    /// The RDP could finish a full sync.
    Rdp,
    /// A block of a DMA of the PI ends.
    Pi,
    /// What the SI does ends.
    Si,
    /// The PIF does something to the processor.
    Pif,
    /// The next sound buffer begins.
    Ai,
    /// A line of the picture begins.
    Line,
    /// A frame that has no end by itself ends.
    Frame,
}

const EVENTS: [Event; 8] = [
    Event::Rsp,
    Event::Rdp,
    Event::Pi,
    Event::Si,
    Event::Pif,
    Event::Ai,
    Event::Line,
    Event::Frame,
];

/// When each event happens next, and the first of these times. **There is one time to compare with.** It can
/// be too early, which only costs time, and it is never too late.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Events {
    next: u64,
    times: [u64; EVENTS.len()],
}

impl Default for Events {
    fn default() -> Self {
        Self { next: NEVER, times: [NEVER; EVENTS.len()] }
    }
}

impl Events {
    /// When the next event is.
    pub(crate) fn next(&self) -> u64 {
        self.next
    }

    /// When this one is.
    pub(crate) fn time(&self, event: Event) -> u64 {
        self.times[event as usize]
    }

    pub(crate) fn set(&mut self, event: Event, time: u64) {
        self.times[event as usize] = time;
        self.next = self.times.iter().copied().fold(NEVER, u64::min);
    }

    /// When the first event but the RSP's is.
    pub(crate) fn after_rsp(&self) -> u64 {
        self.times[1..].iter().copied().fold(NEVER, u64::min)
    }

    /// When the first event after RSP and RDP is.
    pub(crate) fn after_rdp(&self) -> u64 {
        self.times[2..].iter().copied().fold(NEVER, u64::min)
    }

    /// The first event.
    pub(crate) fn first(&self) -> Event {
        let place = self.times.iter().position(|&time| time == self.next);
        EVENTS[place.unwrap_or(0)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_counted_in_any_steps_comes_to_the_same_tick() {
        let clock = Ratio::new(49_656_530, 1);
        let whole = clock.after(Edge::default(), 1_000_000);
        let mut edge = Edge::default();
        let mut left = 1_000_000;
        let mut step = 1;
        while left > 0 {
            let now = step.min(left);
            edge = clock.after(edge, now);
            left -= now;
            step = step * 7 % 1009 + 1;
        }
        assert_eq!(edge, whole);
    }

    #[test]
    fn the_cycles_until_an_edge_are_those_that_are_left() {
        let clock = Ratio::new(1_071_000_000, 22);
        let edge = clock.after(Edge::default(), 12_345);
        for cycles in 0..2000 {
            // The edge itself can be within its tick
            assert_eq!(clock.until(edge.at + 1, clock.after(edge, cycles + 1)), cycles, "{cycles}");
        }
    }

    #[test]
    fn a_processor_cycle_before_the_stop_is_before_the_event_and_the_stop_is_not() {
        for time in 0..100 {
            let stop = to_processor(time);
            assert!(stop * PROCESSOR >= time);
            assert!(stop == 0 || (stop - 1) * PROCESSOR < time);
        }
        assert_eq!(to_processor(NEVER), NEVER);
    }

    #[test]
    fn events_at_the_same_time_come_in_their_order() {
        let mut events = Events::default();
        assert_eq!(events.next(), NEVER);
        events.set(Event::Line, 10);
        events.set(Event::Pi, 10);
        events.set(Event::Frame, 9);
        assert_eq!((events.next(), events.first()), (9, Event::Frame));
        events.set(Event::Frame, NEVER);
        assert_eq!((events.next(), events.first()), (10, Event::Pi));
        events.set(Event::Pi, 11);
        assert_eq!((events.next(), events.first()), (10, Event::Line));
    }
}
