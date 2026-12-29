//! **For developers: how long the scheduler's calls into each part run:** counters before speed.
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
//!
//! # Why calls end
//! For the processor's runs and the RSP's runs, it also counts **what ended each call** ([`Reasons`]), apart for calls under 16 cycles:
//! - **The processor's run** ends at the next event ([`Event`]), which is the first in the scheduler's list when it returns. The RSP's
//!   event is its next call of the bus while it leads, and its next signal otherwise. Whether the processor then waits in a loop is noted.
//! - **`rsp_run_to`** ends at the time that its caller asked for: an access of the processor (by what it reaches), an event, the
//!   processor's stop, a catch-up at a frame's end or a state, or the way back after a lead was given up (by what gave it up).
//! - **A lead (`rsp_run_to_call`)** ends at the end of its window, or just before the RSP's next call of the bus ([`crate::parts::RspBus`]),
//!   which is seen when the RSP makes it: its kind, and for the RDP's registers which one. A lead that is undone before that call is
//!   "given up", with what gave it up. When the RSP's next call comes later than the cycle after the lead's end, nothing that the core sees
//!   ended it: "no call at its end".
//! - **`rsp_run_to_signal`** ends at its bound, or before a call of the bus, as a lead does.

use std::collections::HashMap;

#[cfg(not(target_arch = "wasm32"))]
use n64_jit::CallStats;

#[cfg(target_arch = "wasm32")]
/// Call-length histogram matching `n64_jit::CallStats` when `n64-jit` is omitted on `wasm32`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallStats {
    /// Calls.
    pub calls: u64,
    /// Cycles in all, in the part's own cycles.
    pub cycles: u64,
    /// Calls by the cycles that each ran: `[0]` for 0, `[n]` for `2^(n-1)` up to `2^n - 1`.
    pub by_length: [u64; 24],
}

#[cfg(target_arch = "wasm32")]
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

    /// What was counted since `before`.
    #[must_use]
    pub fn since(&self, before: &Self) -> Self {
        let mut by_length = self.by_length;
        for (now, then) in by_length.iter_mut().zip(before.by_length) {
            *now -= then;
        }
        Self { calls: self.calls - before.calls, cycles: self.cycles - before.cycles, by_length }
    }
}

use crate::time::Event;

/// The parts that the scheduler calls, in the order in which they are reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// **Counts only, no calls:** what happened when a processor that waits was not parked, as the next event was not the RSP's.
    ProcessorWaits,
    /// **Counts only:** at the end of a lead before a row of the RSP's DMA starts, whether the RDRAM channel was as at the lead's start.
    LeadDma,
    /// **Counts only:** at a run of the RSP that the console asked for and did not need, whether the RSP's far bound
    /// (`n64_rsp::Rsp::far_event`) said that it makes no call of the bus by then.
    RspFar,
}

/// How many parts there are.
const PARTS: usize = 16;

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
    ("processor_waits", "processor"),
    ("rsp_lead_dma", "rcp"),
    ("rsp_far", "rcp"),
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

/// **What asked the RSP to run up to a time** ([`Part::RspRunTo`]), or what ended a call of another part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// An access of the processor, at this physical address.
    Access(u32),
    /// This event came due.
    Event(Event),
    /// The processor's stop, after the events that were due.
    Stop,
    /// After a lead was undone, back to now, for this.
    Back(Cause),
    /// Everything comes up to now: a frame's end, a state.
    CatchUp,
    /// The game's boot code begins.
    Boot,
}

/// What undid a lead of the RSP ([`crate::bus::Bus::behind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The processor reads the RSP's memories or registers.
    ReadsRsp,
    /// It writes them.
    WritesRsp,
    /// It writes the RDP's registers, which the RSP could have read.
    WritesDpc,
    /// A frame's end or a state.
    CatchUp,
    /// A reset.
    Reset,
    /// A developer's setting changed.
    Developer,
}

/// An event's name, as a reason.
const fn event_name(event: Event) -> &'static str {
    match event {
        Event::Rsp => "event: the RSP",
        Event::Rdp => "event: the RDP's full sync",
        Event::Pi => "event: PI",
        Event::Si => "event: SI",
        Event::Pif => "event: PIF",
        Event::Ai => "event: AI",
        Event::Line => "event: a line of the picture",
        Event::Frame => "event: the limit of a frame",
    }
}

impl Why {
    /// Its name in the table.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Access(address) => match address >> 20 {
                0x000..0x03F => "access: RDRAM",
                0x03F => "access: RDRAM's registers",
                0x040 => "access: the RSP",
                0x041 => "access: the RDP's registers",
                0x042..=0x048 => "access: MI, VI, AI, PI, RI or SI",
                0x1FC => "access: the PIF",
                0x050..=0x7FF => "access: the cartridge's bus",
                _ => "access: nothing",
            },
            Self::Event(event) => event_name(event),
            Self::Stop => "the processor's stop",
            Self::Back(cause) => match cause {
                Cause::ReadsRsp => "back after a lead: the processor reads the RSP",
                Cause::WritesRsp => "back after a lead: the processor writes the RSP",
                Cause::WritesDpc => "back after a lead: the processor writes the RDP's registers",
                Cause::CatchUp => "back after a lead: a frame's end or a state",
                Cause::Reset => "back after a lead: a reset",
                Cause::Developer => "back after a lead: a developer's setting",
            },
            Self::CatchUp => "catch-up: a frame's end or a state",
            Self::Boot => "the boot",
        }
    }
}

/// **A call of the RSP to the rest of the console** ([`crate::parts::RspBus`]), as a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RspCall {
    /// A row of its DMA starts.
    DmaTime,
    /// A row of its DMA is read from RDRAM.
    DmaRead,
    /// One is written to it.
    DmaWrite,
    /// It reads one of the RDP's registers.
    ReadDpc(u8),
    /// It writes one.
    WriteDpc(u8),
    /// It raises or clears its interrupt.
    SetInterrupt(bool),
    /// It asks until when the RDP's registers stay as they are.
    DpcSteadyUntil,
}

impl RspCall {
    /// Its name in the table, for a run up to a signal that ended right after it.
    pub(crate) fn signal_name(self) -> &'static str {
        match self {
            Self::WriteDpc(1) => "its signal: writes DPC_END",
            Self::WriteDpc(0) => "its signal: writes DPC_START",
            Self::WriteDpc(3) => "its signal: writes DPC_STATUS",
            Self::WriteDpc(_) => "its signal: writes another of the RDP's registers",
            Self::SetInterrupt(true) => "its signal: raises its interrupt",
            Self::SetInterrupt(false) => "its signal: clears its interrupt",
            _ => "its signal: another call",
        }
    }

    /// Its name in the table. The RDP's registers are by their numbers, with n64brew's names (Reality Display Processor/Interface).
    fn name(self) -> &'static str {
        const READS: [&str; 8] = [
            "its call: reads DPC_START",
            "its call: reads DPC_END",
            "its call: reads DPC_CURRENT",
            "its call: reads DPC_STATUS",
            "its call: reads DPC_CLOCK",
            "its call: reads DPC_BUFBUSY",
            "its call: reads DPC_PIPEBUSY",
            "its call: reads DPC_TMEM",
        ];
        const WRITES: [&str; 8] = [
            "its call: writes DPC_START",
            "its call: writes DPC_END",
            "its call: writes DPC_CURRENT",
            "its call: writes DPC_STATUS",
            "its call: writes DPC_CLOCK",
            "its call: writes DPC_BUFBUSY",
            "its call: writes DPC_PIPEBUSY",
            "its call: writes DPC_TMEM",
        ];
        match self {
            Self::DmaTime => "its call: a row of its DMA starts",
            Self::DmaRead => "its call: a row of its DMA is read",
            Self::DmaWrite => "its call: a row of its DMA is written",
            Self::ReadDpc(register) => READS[register as usize & 7],
            Self::WriteDpc(register) => WRITES[register as usize & 7],
            Self::SetInterrupt(true) => "its call: raises its interrupt",
            Self::SetInterrupt(false) => "its call: clears its interrupt",
            Self::DpcSteadyUntil => "its call: asks until when the RDP's registers stay",
        }
    }
}

/// A call whose cycles are under this many is short.
pub(crate) const SHORT: u64 = 16;

/// **Why the calls of each part ended:** for each part, reason and whether the processor waited after it (for the processor's runs), how
/// many calls were short ([`SHORT`]) and how many were not.
pub(crate) type Reasons = HashMap<(Part, &'static str, bool), [u64; 2]>;

/// A lead or a run up to a signal that ended before a call of the RSP to the bus: the call is waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    part: Part,
    /// The RSP's cycle that it reached.
    end: u64,
    short: bool,
}

/// How many calls of a part ended for one reason ([`crate::Console::calls_ended`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallsEnded {
    /// The part, as [`PartCalls::name`] has it.
    pub part: &'static str,
    /// What ended them.
    pub reason: &'static str,
    /// For the processor: it waited in a loop then, so that it could be parked.
    pub waits: bool,
    /// Those under 16 cycles.
    pub short: u64,
    /// The others.
    pub long: u64,
}

/// The counters of all parts, while they are on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SchedulerCalls {
    stats: [CallStats; PARTS],
    /// For the devices: the RCP's cycle of the call before.
    last: [u64; PARTS],
    /// Why the calls ended.
    reasons: Reasons,
    pending: Option<Pending>,
    /// The last call of the RSP: whether it began halted, and its cycles.
    pub(crate) last_rsp: (bool, u64),
    /// The RSP's last signal of the bus (an interrupt or a write of the RDP's registers), for what ended a run up to one.
    pub(crate) last_signal: Option<RspCall>,
    /// The RDRAM channel when the lead that is pending began ([`Part::LeadDma`]).
    pub(crate) lead_channel: Option<crate::rdram::Channel>,
    /// A lead just ended at a row of the DMA that starts.
    lead_dma_due: bool,
}

impl SchedulerCalls {
    /// A call of `part` that ran `cycles` ended for this reason.
    pub(crate) fn reason(&mut self, part: Part, why: &'static str, waits: bool, cycles: u64) {
        let counts = self.reasons.entry((part, why, waits)).or_default();
        counts[usize::from(cycles >= SHORT)] += 1;
    }

    /// A lead or a run up to a signal ended at this cycle of the RSP, for a reason that its next call of the bus says.
    pub(crate) fn pend(&mut self, part: Part, end: u64, cycles: u64) {
        self.settle("no call at its end");
        self.pending = Some(Pending { part, end, short: cycles < SHORT });
    }

    /// The pending call ends for this reason, if there is one.
    fn settle(&mut self, why: &'static str) {
        if let Some(Pending { part, short, .. }) = self.pending.take() {
            self.reason(part, why, false, if short { 0 } else { SHORT });
        }
    }

    /// The RSP calls the bus at this cycle: the reason of the pending call, if it is at its end.
    pub(crate) fn rsp_call(&mut self, call: RspCall, at: u64) {
        if matches!(call, RspCall::WriteDpc(_) | RspCall::SetInterrupt(_)) {
            self.last_signal = Some(call);
        }
        if let Some(pending) = self.pending {
            let at_end = at <= pending.end + 1;
            self.lead_dma_due =
                at_end && pending.part == Part::RspRunToCall && call == RspCall::DmaTime;
            self.settle(if at_end { call.name() } else { "no call at its end" });
        }
    }

    /// The lead was undone before its call.
    pub(crate) fn given_up(&mut self, cause: Cause) {
        if matches!(self.pending, Some(Pending { part: Part::RspRunToCall, .. })) {
            self.settle(match cause {
                Cause::ReadsRsp => "given up: the processor reads the RSP",
                Cause::WritesRsp => "given up: the processor writes the RSP",
                Cause::WritesDpc => "given up: the processor writes the RDP's registers",
                Cause::CatchUp => "given up: a frame's end or a state",
                Cause::Reset => "given up: a reset",
                Cause::Developer => "given up: a developer's setting",
            });
        }
    }

    /// The processor's run ended at this event, as the first in the list; the RSP's while it leads or not.
    pub(crate) fn processor_ended(&mut self, event: Event, leads: bool, waits: bool, cycles: u64) {
        let why = match event {
            Event::Rsp if leads => "event: the RSP's next call of the bus (it leads)",
            Event::Rsp => "event: the RSP's signal",
            event => event_name(event),
        };
        self.reason(Part::Processor, why, waits, cycles);
    }

    /// Counts a call of `part` that ran these cycles.
    pub(crate) fn add(&mut self, part: Part, cycles: u64) {
        self.stats[part as usize].add(cycles);
    }

    /// Counts a call of a device at this cycle of the RCP: it ran from its call before.
    pub(crate) fn device(&mut self, part: Part, cycle: u64) {
        let last = std::mem::replace(&mut self.last[part as usize], cycle);
        self.add(part, cycle.saturating_sub(last));
    }

    /// Why the calls ended, for each part and reason, with the most first.
    pub(crate) fn why(&self) -> Vec<CallsEnded> {
        let mut all: Vec<CallsEnded> = self
            .reasons
            .iter()
            .map(|(&(part, reason, waits), &[short, long])| CallsEnded {
                part: NAMES[part as usize].0,
                reason,
                waits,
                short,
                long,
            })
            .collect();
        all.sort_by_key(|ended| {
            (ended.part, std::cmp::Reverse(ended.short + ended.long), ended.reason, ended.waits)
        });
        all
    }

    /// At a row of the RSP's DMA that ends a lead (after the RDP's interface came up to it), whether the channel is as it was when the
    /// lead began. `start` is when the row asks the channel.
    pub(crate) fn lead_dma(&mut self, start: u64, channel: &crate::rdram::Channel) {
        let Some(mut before) = self.lead_channel.take() else { return };
        if !std::mem::take(&mut self.lead_dma_due) {
            return;
        }
        let mut now = channel.clone();
        before.picture_to(start);
        now.picture_to(start);
        let why = if before == now {
            "the channel is as at the lead's start"
        } else {
            "others used the channel"
        };
        self.reason(Part::LeadDma, why, false, SHORT);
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
