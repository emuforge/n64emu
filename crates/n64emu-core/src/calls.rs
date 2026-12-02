//! **For developers: how long the scheduler's calls into each part run** (`n64-bench/modern/PLAN.md`, part 2: counters before speed).
//!
//! A recompiler only helps a part that is called for long pieces: each call costs the same glue whatever it runs, so many short calls
//! lose. The scheduler ([`crate::machine::Machine`], [`crate::bus::Bus`] and [`crate::rcp::Rcp`]) keeps an [`n64_jit::CallStats`] for each
//! part that it calls, while they are on (`n64emu-dev --calls`): how many calls there were, the cycles that they ran, and how many fell
//! in each power of two of cycles per call.
//!
//! **They change nothing that comes out.** They are in no state, read only times that the parts already have, and decide nothing. Off,
//! they cost one test of an `Option` at each call that they would count.
//!
//! What a call's cycles are, in each part's own clock:
//! - **The processor** ([`Part::Processor`], [`Part::ProcessorHeld`]): its own cycles (93.75 MHz) from before the call to after it. A call
//!   goes on over the RSP's stops that it passes ([`crate::bus::Bus::pass_stop`]), so it is one piece of the processor's work.
//! - **The RSP:** its own cycles (the RCP's, 62.5 MHz) from before the call to after it, by its clock, with each kind of call apart. A call
//!   that begins while it is halted runs no program, and is counted in [`Part::RspHalted`] whatever its kind.
//! - **The other devices** that events advance: the RCP's cycles since the device's call before. The RDP's command interface is counted
//!   where it runs ([`crate::rcp::Rcp::run_rdp`]), which is also before uses of the memory, and the AI where it runs too.

use n64_jit::CallStats;

/// The parts that the scheduler calls, in the order in which they are reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Part {
    /// The processor runs up to the next stop ([`crate::parts::Processor::run`]).
    Processor,
    /// The processor catches up while it was parked ([`crate::parts::Processor::run_held`]).
    ProcessorHeld,
    /// [`crate::parts::Rsp::run_to`], while it runs a program.
    RspRunTo,
    /// [`crate::parts::Rsp::run_to_call`] (it leads), while it runs a program.
    RspRunToCall,
    /// [`crate::parts::Rsp::run_to_signal`] (the processor is parked), while it runs a program.
    RspRunToSignal,
    /// Any of the three while it is halted.
    RspHalted,
    /// The RDP's command interface runs.
    Rdp,
    /// A block of a DMA of the PI ends.
    Pi,
    /// What the SI does ends.
    Si,
    /// The PIF does something to the processor.
    Pif,
    /// The AI runs.
    Ai,
    /// A line of the picture begins.
    Line,
    /// A frame that has no end by itself ends.
    Frame,
}

/// How many parts there are.
const PARTS: usize = 13;

/// Each part's name and the clock that its cycles are in, by [`Part`].
const NAMES: [(&str, &str); PARTS] = [
    ("processor", "processor"),
    ("processor_held", "processor"),
    ("rsp_run_to", "rcp"),
    ("rsp_run_to_call", "rcp"),
    ("rsp_run_to_signal", "rcp"),
    ("rsp_halted", "rcp"),
    ("rdp_commands", "rcp"),
    ("pi", "rcp"),
    ("si", "rcp"),
    ("pif", "rcp"),
    ("ai", "rcp"),
    ("vi_line", "rcp"),
    ("frame_limit", "rcp"),
];

/// What was counted for one part ([`crate::Console::calls`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartCalls {
    /// The part, and for the RSP the kind of call (`rsp_run_to`, `rsp_run_to_call`, `rsp_run_to_signal`, `rsp_halted`).
    pub name: &'static str,
    /// Which clock its cycles are in: `processor` (93.75 MHz) or `rcp` (62.5 MHz).
    pub clock: &'static str,
    /// Its calls.
    pub stats: CallStats,
}

/// The counters of all parts, while they are on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SchedulerCalls {
    stats: [CallStats; PARTS],
    /// For the devices: the RCP's cycle of the call before.
    last: [u64; PARTS],
}

impl SchedulerCalls {
    /// Counts a call of `part` that ran these cycles.
    pub(crate) fn add(&mut self, part: Part, cycles: u64) {
        self.stats[part as usize].add(cycles);
    }

    /// Counts a call of a device at this cycle of the RCP: it ran from its call before.
    pub(crate) fn device(&mut self, part: Part, cycle: u64) {
        let last = std::mem::replace(&mut self.last[part as usize], cycle);
        self.add(part, cycle.saturating_sub(last));
    }

    /// What was counted, for each part.
    pub(crate) fn parts(&self) -> Vec<PartCalls> {
        NAMES
            .iter()
            .zip(self.stats)
            .map(|(&(name, clock), stats)| PartCalls { name, clock, stats })
            .collect()
    }
}
