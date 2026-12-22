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
        let mut signal = self.signal_bound::<true>();
        while let Some(next) = self.next_event().filter(|&next| next <= at) {
            // It can be between two steps. Then there is nothing to do, but it is a stop.
            if far.is_some_and(|far| far < next) {
                counts.far_stops += 1;
                far = self.far_event();
            }
            if signal.is_some_and(|signal| signal < next) {
                counts.signal_stops += 1;
                signal = self.signal_bound::<true>();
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
                signal = self.signal_bound::<true>();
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

/// **For developers: what the RSP's program accessed, and how far apart its calls of the [`Bus`] are,** since the RSP was made
/// ([`Rsp::accesses`]). It is no part of the state and changes nothing; a [`Rsp::rewind`] takes back what was counted after the mark, so
/// each access is counted once.
#[derive(Clone, Copy, Debug, Default)]
pub struct Accesses {
    /// MFC0 by COP0's register: 0 to 7 are the RSP's own (SP_DMA_SPADDR, SP_DMA_RAMADDR, SP_DMA_RDLEN, SP_DMA_WRLEN, SP_STATUS,
    /// SP_DMA_FULL, SP_DMA_BUSY, SP_SEMAPHORE), and 8 to 15 the RDP's command registers (DPC_START, DPC_END, DPC_CURRENT, DPC_STATUS,
    /// DPC_CLOCK, DPC_BUFBUSY, DPC_PIPEBUSY, DPC_TMEM). Only 8 to 15 call the [`Bus`].
    pub reads: [u64; 16],
    /// MTC0 by register, in the same order. 2 and 3 start a DMA (a call of [`Bus::dma_time`]) when none runs, 4 can set or clear the
    /// interrupt, and 8 to 15 call [`Bus::write_dpc`].
    pub writes: [u64; 16],
    /// BREAK.
    pub breaks: u64,
    /// Calls of [`Bus::set_interrupt`].
    pub interrupts: u64,
    /// Rows of a DMA that started ([`Bus::dma_time`]), by the program or by the processor.
    pub rows_started: u64,
    /// Rows of a DMA that ended ([`Bus::dma_read`] or [`Bus::dma_write`]).
    pub rows_ended: u64,
    /// Calls of [`Bus::dpc_steady_until`], which only ask.
    pub dpc_asks: u64,
    /// Calls of the [`Bus`] that the console has to see (all but [`Bus::dpc_steady_until`]).
    pub calls: u64,
    /// The RSP's cycles from one such call to the next, in all.
    pub between: u64,
    /// How many of those spaces fell in each power of two of cycles: `[0]` for 0, `[n]` for `2^(n-1)` to `2^n - 1`, and the last for more.
    pub by_length: [u64; 24],
    /// The time of the last call.
    last: Option<u64>,
}

impl Accesses {
    /// A call of the [`Bus`] at this time.
    #[inline]
    pub(crate) fn call(&mut self, at: u64) {
        self.calls += 1;
        if let Some(last) = self.last {
            let space = at.saturating_sub(last);
            self.between += space;
            let bucket = (u64::BITS - space.leading_zeros()) as usize;
            self.by_length[bucket.min(self.by_length.len() - 1)] += 1;
        }
        self.last = Some(at);
    }

    /// Text of a few lines that start with `rsp_accesses`.
    #[must_use]
    pub fn report(&self) -> String {
        let list = |counts: &[u64; 16]| {
            counts
                .iter()
                .enumerate()
                .filter(|&(_, &n)| n > 0)
                .map(|(register, n)| format!("{register}:{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let lengths = self
            .by_length
            .iter()
            .enumerate()
            .filter(|&(_, &n)| n > 0)
            .map(|(bucket, n)| {
                format!("{}:{n}", if bucket == 0 { 0 } else { 1u64 << (bucket - 1) })
            })
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "rsp_accesses mfc0 [{}] mtc0 [{}] breaks {} interrupts {} rows_started {} rows_ended {} dpc_asks {}\n\
             rsp_accesses bus_calls {} mean_cycles_between {:.1} between_by_length [{lengths}]\n",
            list(&self.reads),
            list(&self.writes),
            self.breaks,
            self.interrupts,
            self.rows_started,
            self.rows_ended,
            self.dpc_asks,
            self.calls,
            if self.calls > 1 { self.between as f64 / (self.calls - 1) as f64 } else { 0.0 },
        )
    }
}

/// **For developers: how the console calls the RSP while it has a recompiler:** the calls of [`Rsp::run_to`] and the others in which a
/// program ran, and the RSP's cycles in each.
#[derive(Clone, Copy, Debug, Default)]
pub struct Calls {
    /// Calls.
    pub calls: u64,
    /// Cycles in all.
    pub cycles: u64,
    /// Calls by the cycles that each ran: `[0]` for 0, `[n]` for `2^(n-1)` up to `2^n - 1`, and the last for all that are more.
    pub by_length: [u64; 24],
}

impl Calls {
    /// Counts a call that ran these cycles.
    #[inline(always)]
    pub(crate) fn add(&mut self, cycles: u64) {
        self.calls += 1;
        self.cycles += cycles;
        let bucket = (u64::BITS - cycles.leading_zeros()) as usize;
        self.by_length[bucket.min(self.by_length.len() - 1)] += 1;
    }

    /// Text of one line that starts with `rsp_jit calls`.
    #[must_use]
    pub fn report(&self) -> String {
        let lengths = self
            .by_length
            .iter()
            .enumerate()
            .filter(|&(_, &n)| n > 0)
            .map(|(bucket, n)| {
                format!("{}:{n}", if bucket == 0 { 0 } else { 1u64 << (bucket - 1) })
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mean = if self.calls > 0 { self.cycles as f64 / self.calls as f64 } else { 0.0 };
        format!(
            "rsp_jit calls {} cycles {} per_call {mean:.1} by_length [{lengths}]\n",
            self.calls, self.cycles
        )
    }
}

/// It says nothing about the state.
impl PartialEq for Calls {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// It says nothing about the state.
impl PartialEq for Accesses {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Rsp {
    /// For developers: what the program accessed ([`Accesses`]).
    #[must_use]
    pub fn accesses(&self) -> Accesses {
        self.accesses
    }
}
