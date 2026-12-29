//! What the processor is connected to: what is at each address, how long it takes, and the events.
//!
//! **Sources:** n64brew's Memory map and MIPS Interface pages, and NEC's manual of the processor. What is a guess is named.

use crate::{
    Region,
    calls::{Cause, Part, Why},
    memory::Bank,
    parts::{Parts, Pif, Rsp, RspBus, RspCounts, RspSpins},
    rcp::Rcp,
    time::{Event, NEVER, PROCESSOR, RCP, of_rcp, to_processor},
    timing::{
        MI_REGISTER, RDP_WAIT, READ_ANSWER, READ_REQUEST, REGISTER, WRITE_REQUEST, WRITE_REST,
    },
};

/// The MI's registers that an idle loop uses when it turns interrupts off and on.
pub(crate) const MI_INTERRUPT: u32 = 0x0430_0008;
pub(crate) const MI_MASK: u32 = 0x0430_000C;
/// Nothing answers a read, so the processor waits until the console is turned off.
pub(crate) const NO_ANSWER: u32 = u32::MAX;
/// How many of its cycles the RSP leads at the most, before it is looked at again.
const LEAD: u64 = 1 << 14;
/// A lead shorter than this many cycles makes the next [`SKIPPED_LEADS`] chances to lead be left out.
const SHORT_LEAD: u64 = 16;
const SKIPPED_LEADS: u32 = 64;
/// After so many short leads in a row.
const SHORT_IN_A_ROW: u32 = 4;
/// Where the memory ends, and its registers begin.
const MEMORY_END: u32 = 0x03F0_0000;

/// How many bytes an access has that goes around the caches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Size {
    Byte,
    Half,
    Word,
    Double,
}

impl Size {
    fn bytes(self) -> usize {
        match self {
            Self::Byte => 1,
            Self::Half => 2,
            Self::Word => 4,
            Self::Double => 8,
        }
    }

    /// How far to the left the stored part is in a word on SysAD. The processor is big endian, so the first
    /// byte is in the highest bits (figure 1-4 of NEC's manual).
    fn shift(self, address: u32) -> u32 {
        match self {
            Self::Byte => (3 - (address & 3)) * 8,
            Self::Half => (2 - (address & 2)) * 8,
            Self::Word | Self::Double => 0,
        }
    }

    /// **The first 32 bits that the processor drives for a store,** which a device takes whatever the size is. The
    /// stored part is in its place, and more of the register is to the left of it. It is the high half of 64 bits.
    ///
    /// n64brew's pages say that the rest of the register can be seen, but their examples of where it is **contradict each
    /// other:** the Memory map has both `S0 << 8` and `S0 << 16` for a byte at offset 1. The MIPS Interface page has `<< 8` for that
    /// byte, and `<< 16` for a halfword at offset 2, where the manual's order has `<< 0`. This is the manual's order.
    /// **What is to the right of the stored part is 0, as the bits come in from there (a guess).**
    fn drive(self, address: u32, value: u64) -> u32 {
        match self {
            Self::Double => (value >> 32) as u32,
            _ => (value as u32) << self.shift(address),
        }
    }

    /// What the processor takes from the word that a device gives.
    fn take(self, address: u32, word: u32) -> u64 {
        let part = word >> self.shift(address);
        match self {
            Self::Byte => u64::from(part as u8),
            Self::Half => u64::from(part as u16),
            Self::Word | Self::Double => u64::from(part),
        }
    }
}

/// How often the processor had to stop for one kind of event. It is in no state, and changes nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stops {
    /// What it stopped for.
    pub name: &'static str,
    /// How often.
    pub count: u64,
    /// How many of its cycles there were since the event before, together.
    pub cycles: u64,
    /// At how many of them it was in a loop that waits.
    pub waiting: u64,
    /// How many of these did not need it to run at all, as it waited.
    pub parked: u64,
    /// How many did not make it return, as they were only the RSP's ([`Bus::pass_stop`]).
    pub went_on: u64,
}

const NAMES: [&str; 8] =
    ["RSP", "RDP", "PI", "SI", "PIF", "AI", "line of the picture", "limit of a frame"];

/// One access of the processor that a [`Probe`] noted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    /// The processor's cycle.
    pub at: u64,
    /// The physical address.
    pub address: u32,
    /// How many bytes, or 16 and 32 for lines.
    pub bytes: u8,
    /// It was a write.
    pub write: bool,
    /// The [`Probe::hash`] after it, which also has the value. **The value itself is not kept.**
    pub hash: u64,
    /// Which RDRAM chip it was for, as the console's model has it, for the memory and its registers.
    pub chip: Chip,
    /// For the chips' registers, which one the model reaches.
    pub register: Option<&'static str>,
    /// The MI's modes then: 1 for repeat, 2 for upper, 4 for EBus.
    pub modes: u8,
}

/// Which RDRAM chip an access was for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chip {
    /// It was not for one.
    #[default]
    NotRdram,
    /// None answers.
    Nobody,
    /// This one, counted from the first of the chain.
    One(u8),
    /// All of them: a broadcast write to the registers.
    All,
}

/// **For developers: notes each access of the processor.** It keeps the time, the address and the size, and a hash of all of it with the
/// values, so that two runs can be compared. It never keeps a value: it is so that nothing can show the game's code or data. It is no part
/// of a state, and costs one comparison for each access while it is off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// The accesses, as far as there is room. Those to the main memory are only in the hash, unless `memory` is set. Those to its chips'
    /// registers are always there.
    pub accesses: Vec<Access>,
    /// How many there can be.
    pub room: usize,
    /// Note accesses to the main memory too.
    pub memory: bool,
    /// A hash of all accesses, with their values.
    pub hash: u64,
    /// How many accesses there were, of all kinds.
    pub count: u64,
}

impl Probe {
    #[allow(clippy::too_many_arguments)]
    fn note(
        &mut self,
        at: u64,
        address: u32,
        bytes: u8,
        write: bool,
        value: u64,
        (chip, register, modes): (Chip, Option<&'static str>, u8),
    ) {
        let mut hash = self.hash;
        for part in [at, u64::from(address), u64::from(bytes) << 1 | u64::from(write), value] {
            // FNV-1a, 8 bytes at a time
            hash = (hash ^ part).wrapping_mul(0x0000_0100_0000_01B3);
        }
        self.hash = hash;
        self.count += 1;
        let kept = self.memory || address >= MEMORY_END;
        if kept && self.accesses.len() < self.room {
            self.accesses.push(Access { at, address, bytes, write, hash, chip, register, modes });
        }
    }
}

pub(crate) struct Bus<P: Parts> {
    pub(crate) rsp: P::Rsp,
    pub(crate) rcp: Rcp<P>,
    pub(crate) stops: [Stops; NAMES.len()],
    last_stop: u64,
    pub(crate) probe: Option<Box<Probe>>,
    /// **For developers:** what [`Rsp::run_to_counted`] counts, when this is there.
    pub(crate) rsp_counts: Option<RspCounts>,
    /// Which way it goes where no source says it.
    pub(crate) guesses: crate::Guesses,
    /// **For tests:** the processor stops at each of the RSP's events, and not only at its signals. Nothing may differ but the speed.
    pub(crate) exact_rsp: bool,
    /// The processor is not run for the RSP's stops while it waits ([`crate::machine::Machine`]'s `parked`). Nothing may differ but the speed.
    pub(crate) parks: bool,
    /// **It is not run for the other events either,** while what it sees stays the same. Nothing may differ but the speed.
    pub(crate) parks_at_events: bool,
    /// **The processor does not return for a stop that is only the RSP's** ([`Bus::pass_stop`]). Nothing may differ but the speed.
    pub(crate) passes_stops: bool,
    /// **For developers:** what is counted of the RSP's loops, while it is there.
    pub(crate) rsp_spins: Option<Box<RspSpins>>,
    /// For the trials: whether the processor reads a word of IMEM that nothing wrote before. It is in no state.
    pub(crate) imem_watch: Option<ImemWatch>,
    /// **The RSP has been run up to this cycle at least,** and its event was looked at since: running it there again does nothing
    /// (`n64_rsp`'s `run_to`). It is never more than the RSP's own time, and 0 after a state was loaded.
    pub(crate) rsp_ran: u64,
    /// **The RSP leads** ([`Bus::lead`]): what it was before, at this cycle, as it has made no call of the bus since.
    lead: Option<u64>,
    /// What its reads of the RDP's registers were answered from, if they were.
    lead_ahead: Option<crate::rcp::Ahead>,
    /// The RSP may lead. Nothing may differ but the speed.
    pub(crate) leads: bool,
    /// **A lead goes on across the RSP's reads of the RDP's registers** where they are known ([`crate::rcp::Ahead`]). Nothing may differ
    /// but the speed.
    pub(crate) reads_ahead: bool,
    /// **For developers:** how often it led, and how often that had to be undone.
    pub(crate) lead_counts: [u64; 2],
    /// How far it leads at the most now: a quarter after it was undone, and twice as far after it was not, up to [`LEAD`]. A processor that
    /// waits for the RSP's memory would otherwise make it run far ahead again and again.
    lead_window: u64,
    /// **For developers, and inexact:** the RSP stops the processor no earlier than this many RCP cycles after now, whatever its signals
    /// say, and does not lead. 0 is off.
    pub(crate) quantum: u64,
    /// After a lead that was short, as in a loop that waits for the RDP (which the RSP passes only when it does not lead), so many
    /// chances to lead are left out.
    lead_skip: u32,
    /// How many leads in a row were short.
    short_leads: u32,
    /// **The RSP is halted, and nothing of it happens by itself** ([`Rsp::next_event`] is `None`): until something is written to it, a
    /// run up to a time changes nothing that a later one would not, so the catch-ups at other accesses and events wait for the next run
    /// that is needed ([`Bus::run_rsp_to`]). Only a call of the RSP can change it, and each is followed by [`Bus::look_at_rsp`].
    rsp_idle: bool,
    /// The RSP is not run while it is idle. Nothing may differ but the speed.
    pub(crate) skips_idle_rsp: bool,
}

/// **Whether the processor reads a word of IMEM before anything wrote it,** for the trials ([`crate::trial`]). On the console, IMEM then has the
/// PIF's own boot program (IPL2), which n64emu does not have (n64brew's PIF-NUS: IPL1 copies IPL2 to IMEM, and IPL2 starts the cartridge's
/// boot code). The processor's writes are followed word by word. **Once the processor starts any DMA of the RSP, nothing more counts,** as such
/// a DMA could have written IMEM. It is a comparison of addresses only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImemWatch {
    written: [u64; 16],
    dma: bool,
    /// A word of IMEM was read before anything wrote it.
    pub(crate) read_unknown: bool,
}

impl ImemWatch {
    fn word(address: u32) -> Option<usize> {
        (address & 0xFFFF_F000 == 0x0400_1000).then_some((address as usize & 0xFFF) >> 2)
    }

    fn read(&mut self, address: u32) {
        if let Some(word) = Self::word(address) {
            self.read_unknown |= !self.dma && self.written[word / 64] >> (word % 64) & 1 == 0;
        }
    }

    fn write(&mut self, address: u32) {
        if let Some(word) = Self::word(address) {
            self.written[word / 64] |= 1 << (word % 64);
        }
        // SP_DMA_RDLEN and SP_DMA_WRLEN start a DMA (n64brew, Reality Signal Processor/Interface)
        self.dma |= matches!(address, 0x0404_0008 | 0x0404_000C);
    }
}

/// **Calls the RSP, and counts the call** ([`crate::calls`]) while the counters are on: its cycles by its own clock, and as
/// [`Part::RspHalted`] when it began halted. For [`Part::RspRunTo`], `why` is what asked for it; the callers of the others note why they
/// ended themselves, from [`crate::calls::SchedulerCalls::last_rsp`].
pub(crate) fn count_rsp<P: Parts, R>(
    rsp: &mut P::Rsp,
    rcp: &mut Rcp<P>,
    part: Part,
    why: Why,
    call: impl FnOnce(&mut P::Rsp, &mut Rcp<P>) -> R,
) -> R {
    if rcp.calls.is_none() {
        return call(rsp, rcp);
    }
    let (halted, clock) = (rsp.halted(), rsp.clock());
    let result = call(rsp, rcp);
    if let Some(calls) = &mut rcp.calls {
        let cycles = rsp.clock().saturating_sub(clock);
        calls.add(if halted { Part::RspHalted } else { part }, cycles);
        calls.last_rsp = (halted, cycles);
        if part == Part::RspRunTo {
            let part = if halted { Part::RspHalted } else { part };
            calls.reason(part, why.name(), false, cycles);
        }
    }
    result
}

/// Folds bytes into a number, for a probe.
fn fold(words: &[u32]) -> u64 {
    words.iter().fold(0, |all: u64, &word| all.rotate_left(17) ^ u64::from(word))
}

impl<P: Parts> Bus<P> {
    pub(crate) fn new(rsp: P::Rsp, rcp: Rcp<P>) -> Self {
        let stops = NAMES.map(|name| Stops { name, ..Stops::default() });
        let mut new = Self {
            rsp,
            rcp,
            stops,
            last_stop: 0,
            probe: None,
            rsp_counts: None,
            guesses: crate::Guesses::default(),
            exact_rsp: false,
            parks: true,
            parks_at_events: true,
            passes_stops: true,
            rsp_spins: None,
            imem_watch: None,
            rsp_ran: 0,
            lead: None,
            lead_ahead: None,
            leads: true,
            reads_ahead: true,
            lead_counts: [0; 2],
            lead_window: LEAD,
            quantum: 0,
            lead_skip: 0,
            short_leads: 0,
            rsp_idle: false,
            skips_idle_rsp: true,
        };
        new.look_at_rsp();
        new
    }

    pub(crate) fn region(&self) -> Region {
        self.rcp.region
    }

    pub(crate) fn stops(&self) -> &[Stops] {
        &self.stops
    }

    /// **When the processor has to stop for the RSP. This is the only place that decides it.** It is when the RSP could next raise its
    /// interrupt or write to the RDP's registers: what others can see without an access. **Everything else that it does runs late:** it is
    /// run up to each access of the processor, each event and each state first ([`Bus::run_rsp_to`]).
    fn rsp_time(&self) -> u64 {
        let next = if self.exact_rsp || self.lead.is_some() {
            self.rsp.next_event()
        } else {
            self.rsp.next_signal()
        };
        if self.quantum > 0 && !self.exact_rsp {
            let least = self.rcp.devices.now / RCP + self.quantum;
            return next.map_or(NEVER, |next| of_rcp(next.max(least)));
        }
        next.map_or(NEVER, of_rcp)
    }

    /// **For developers:** the processor waits at the stop that comes next.
    pub(crate) fn note_wait(&mut self) {
        self.stops[self.rcp.events.first() as usize].waiting += 1;
    }

    /// Every call to the RSP can change that time.
    pub(crate) fn look_at_rsp(&mut self) {
        self.rsp_idle = self.rsp.halted() && self.rsp.next_event().is_none();
        let time = self.rsp_time();
        self.rcp.set_event(Event::Rsp, time);
    }

    /// **The RSP runs up to a time, and at it.** While it does, [`Rcp::now`](crate::rcp::Devices::now) is the time of each of its calls,
    /// so that what else runs late sees them in their order. It never runs past the time.
    ///
    /// **While it is idle** (halted, and nothing of it happens by itself: [`Bus::rsp_idle`]), it is not run for accesses that do not reach
    /// it or the RDP's registers, nor for events: n64-rsp's `run_to` gives the same in any pieces, and until something is written to it, its
    /// next run is the one that is needed. That is before the processor uses its memories or registers or writes the RDP's, at the end
    /// of a frame, and before a state ([`Why::CatchUp`]).
    fn run_rsp_to(&mut self, time: u64, why: Why) {
        let now = &mut self.rcp.devices.now;
        let needed = match why {
            Why::Access(address) => matches!(address >> 20, 0x040 | 0x041),
            Why::Event(_) | Why::Stop => false,
            Why::Back(_) | Why::CatchUp | Why::Boot => true,
        };
        if time / RCP <= self.rsp_ran && self.rsp_spins.is_none()
            || self.rsp_idle && self.skips_idle_rsp && !needed
        {
            *now = time.max(*now);
            return;
        }
        if !needed
            && self.rcp.calls.is_some()
            && !self.rsp.halted()
            && let Some(far) = self.rsp.far_event()
            && let Some(calls) = &mut self.rcp.calls
        {
            let why = if far > time / RCP {
                "no call of the bus by then"
            } else {
                "a call of the bus could come by then"
            };
            calls.reason(Part::RspFar, why, false, crate::calls::SHORT);
        }
        self.rsp_ran = time / RCP;
        // It can call the bus now, which ends what it can undo
        if self.lead.take().is_some() {
            self.lead_window = (self.lead_window * 2).min(LEAD);
        }
        let counts = &mut self.rsp_counts;
        count_rsp(&mut self.rsp, &mut self.rcp, Part::RspRunTo, why, |rsp, rcp| match counts {
            None => rsp.run_to(time / RCP, rcp),
            Some(counts) => rsp.run_to_counted(time / RCP, rcp, counts),
        });
        if let Some(spins) = &mut self.rsp_spins
            && let Some(place) = self.rsp.place()
        {
            spins.note(place);
        }
        let now = &mut self.rcp.devices.now;
        *now = time.max(*now);
        self.look_at_rsp();
    }

    /// **The RSP leads: it runs ahead of the time, up to just before its next call of the bus** ([`Rsp::run_to_call`]). Until then it
    /// uses nothing outside and nothing that runs late sees it, so the processor and the events can go on up to that call, where the
    /// RSP's event is ([`Rsp::next_event`]). **Only what could see or change the RSP itself needs it at an earlier time:** the processor's
    /// accesses to its registers and memories, writes of the RDP's registers (as the RSP could have read them before), a reset, and a
    /// state. Then it goes back to what it was before, and runs up to that time ([`Bus::behind`]).
    fn lead(&mut self) {
        if self.lead.is_some()
            || !self.leads
            || self.quantum > 0
            || self.counts_rsp()
            || self.rsp.next_event().is_none()
        {
            return;
        }
        if self.lead_skip > 0 {
            self.lead_skip -= 1;
            return;
        }
        let from = self.rsp_ran;
        if !self.rsp.mark() {
            return;
        }
        let to = from + self.lead_window;
        if self.reads_ahead {
            self.rcp.ahead = Some(self.rcp.ahead());
        }
        if let Some(calls) = &mut self.rcp.calls {
            calls.lead_channel = Some(self.rcp.devices.bank.channel.clone());
        }
        let reached =
            count_rsp(&mut self.rsp, &mut self.rcp, Part::RspRunToCall, Why::Stop, |rsp, rcp| {
                rsp.run_to_call(to, rcp)
            });
        self.lead_ahead = self.rcp.ahead.take();
        if let Some(calls) = &mut self.rcp.calls
            && let (false, cycles) = calls.last_rsp
        {
            if reached >= to {
                calls.reason(Part::RspRunToCall, "the end of its window", false, cycles);
            } else {
                calls.pend(Part::RspRunToCall, reached, cycles);
            }
        }
        if reached < from + SHORT_LEAD {
            self.short_leads += 1;
            if self.short_leads >= SHORT_IN_A_ROW {
                self.lead_skip = SKIPPED_LEADS;
                self.short_leads = 0;
            }
        } else {
            self.short_leads = 0;
        }
        if reached > from {
            self.lead = Some(from);
            self.rsp_ran = reached;
            self.lead_counts[0] += 1;
        }
        self.look_at_rsp();
    }

    /// Whether the RSP leads now, for the counters.
    pub(crate) const fn leads_now(&self) -> bool {
        self.lead.is_some()
    }

    /// **The RSP is brought back to now, if it leads,** and is no longer ahead. On its way it calls the bus only for the RDP's registers, as
    /// the lead did, and gets the lead's answers: the RDP's interface can have gone on since then, up to now.
    pub(crate) fn behind(&mut self, cause: Cause) {
        let Some(from) = self.lead.take() else { return };
        let cycle = self.rcp.cycle();
        if self.rsp_ran > cycle {
            self.lead_counts[1] += 1;
            self.lead_window = (self.lead_window / 4).max(1);
            let rewound = self.rsp.rewind();
            debug_assert!(rewound, "the RSP lost its mark while it led");
            if let Some(calls) = &mut self.rcp.calls {
                calls.given_up(cause);
            }
            self.rcp.ahead = self.lead_ahead.take();
            count_rsp(
                &mut self.rsp,
                &mut self.rcp,
                Part::RspRunTo,
                Why::Back(cause),
                |rsp, rcp| {
                    rsp.run_to(cycle.max(from), rcp);
                },
            );
            self.rcp.ahead = None;
            self.rsp_ran = cycle.max(from);
        }
        self.look_at_rsp();
    }

    /// **While the processor is parked, the RSP runs up to `bound` at the most, and stops at the first cycle at which it could have
    /// signalled** ([`Rsp::run_to_signal`]). Nothing else may be due up to `bound`, which is not before the RSP's next stop. It gives the
    /// time reached, the start of the RSP's cycle: for a signal, the stop that [`Bus::advance`] would have made there. Only the processor is
    /// left behind then.
    pub(crate) fn run_rsp_to_signal(&mut self, bound: u64) -> u64 {
        self.lead = None;
        if let Some(calls) = &mut self.rcp.calls {
            calls.last_signal = None;
        }
        // At the start of a cycle, so that a signal in the last one is at the time given too
        let cycle =
            count_rsp(&mut self.rsp, &mut self.rcp, Part::RspRunToSignal, Why::Stop, |rsp, rcp| {
                rsp.run_to_signal(bound / RCP, rcp)
            });
        if let Some(calls) = &mut self.rcp.calls
            && let (false, cycles) = calls.last_rsp
        {
            let why = match calls.last_signal {
                _ if cycle >= bound / RCP => "its bound",
                Some(signal) => signal.signal_name(),
                None => "before its bound, with no signal",
            };
            calls.reason(Part::RspRunToSignal, why, false, cycles);
        }
        let time = of_rcp(cycle);
        let stops = &mut self.stops[Event::Rsp as usize];
        stops.count += 1;
        stops.cycles += time.saturating_sub(self.last_stop) / PROCESSOR;
        self.last_stop = time;
        self.rsp_ran = self.rsp_ran.max(cycle);
        let now = &mut self.rcp.devices.now;
        *now = time.max(*now);
        self.look_at_rsp();
        time
    }

    /// Whether the RSP's runs have to stop at each of its stops, also while the processor is parked: they are counted for developers, or a
    /// test stops at each of its events.
    pub(crate) fn counts_rsp(&self) -> bool {
        self.rsp_counts.is_some() || self.rsp_spins.is_some() || self.exact_rsp
    }

    /// The RSP comes up to now.
    fn run_rsp(&mut self) {
        self.run_rsp_to(self.rcp.devices.now, Why::CatchUp);
    }

    /// **Does everything that is due up to a time, in order,** and then it is that time. The RSP comes up to each event first, as it goes
    /// first at the same time.
    pub(crate) fn advance(&mut self, time: u64) {
        while self.rcp.events.next() <= time {
            let (at, event) = (self.rcp.events.next(), self.rcp.events.first());
            let stops = &mut self.stops[event as usize];
            stops.count += 1;
            stops.cycles += at.saturating_sub(self.last_stop) / PROCESSOR;
            self.last_stop = at;
            self.run_rsp_to(at, Why::Event(event));
            // The RSP can only bring events in by its signals, which are events too. Its own one has moved on now, and only
            // what is still due at this time happens.
            if self.rcp.events.next() == at && self.rcp.events.first() != Event::Rsp {
                let event = self.rcp.events.first();
                if let Some(trace) = &mut self.rcp.trace {
                    trace.note(at / RCP, "event", event as u64, at);
                }
                self.rcp.happen(event);
            }
        }
        self.run_rsp_to(time, Why::Stop);
        self.lead();
    }

    /// **For developers:** notes an access of the processor in the trace, with what it gave and how long it took.
    fn traced(&mut self, at: u64, what: &str, address: u32, value: u64, cycles: u32) {
        if let Some(trace) = &mut self.rcp.trace {
            trace.note(
                at * PROCESSOR / RCP,
                what,
                u64::from(address) << 32 | at,
                value ^ u64::from(cycles) << 40,
            );
        }
    }

    /// What a probe notes of an access besides its time, address and size, as the model has it before the access.
    fn seen(&self, address: u32, write: bool) -> (Chip, Option<&'static str>, u8) {
        let devices = &self.rcp.devices;
        let chips = &devices.bank.chips;
        let chip = chips.target(address, write);
        let register = (MEMORY_END..0x0400_0000).contains(&address).then(|| {
            chips.register_reached(address, write, self.guesses.late_writes_take_next_register)
        });
        let mi = &devices.mi;
        let modes = u8::from(mi.repeat) | u8::from(mi.upper) << 1 | u8::from(mi.ebus) << 2;
        (chip, register, modes)
    }

    /// Brings everything up to now that is left behind. It changes nothing that follows.
    pub(crate) fn catch_up(&mut self) {
        self.behind(Cause::CatchUp);
        self.run_rsp();
        self.rcp.catch_up();
    }

    /// **The processor reached its stop, and goes on without returning if it is only the RSP's or RDP's.** That is what
    /// [`crate::machine::Machine`]'s `step` would do: nothing else is due at that time, so it only brings the RSP/RDP up to it, and no
    /// event of the PIF or end of a frame can come of it. A processor that waits returns, so that it can be parked.
    pub(crate) fn pass_stop(&mut self, waiting: bool) -> bool {
        let events = &self.rcp.events;
        let next = events.next();
        let first = events.first();
        let can_pass = match first {
            Event::Rsp => events.after_rsp() > next,
            Event::Rdp => events.after_rdp() > next,
            _ => false,
        };
        if !self.passes_stops || waiting && self.parks || !can_pass {
            return false;
        }
        if waiting {
            self.note_wait();
        }
        self.stops[first as usize].went_on += 1;
        self.advance(next);
        true
    }

    /// The processor has to stop at this cycle.
    pub(crate) fn stop_at(&self) -> u64 {
        to_processor(self.rcp.events.next())
    }

    /// The interrupt pins, with Int0 in bit 0: the MI's, and the reset button's warning on Int2.
    pub(crate) fn interrupts(&self) -> u8 {
        u8::from(self.rcp.devices.mi.line()) | u8::from(self.rcp.pif.warns_of_reset()) << 2
    }

    /// Whether a loop that waits may repeat an access to this address ([`n64_vr4300::Bus::repeats`]): it is MI_INTERRUPT or MI_MASK. These always take the same
    /// time. Reads change nothing, and a write only changes the mask. What developers count or note needs each access.
    pub(crate) fn repeats(&self, address: u32) -> bool {
        matches!(address, MI_INTERRUPT | MI_MASK)
            && self.probe.is_none()
            && self.rcp.trace.is_none()
    }

    /// What the interrupt pins depend on that others than the processor change: the MI's interrupts, and the reset button's warning in bit 8.
    pub(crate) fn raised(&self) -> u32 {
        u32::from(self.rcp.devices.mi.interrupts()) | u32::from(self.rcp.pif.warns_of_reset()) << 8
    }

    /// Exposes a direct pointer to straight plain RDRAM for fast HLE mode.
    pub(crate) fn fastmem_rdram(&mut self) -> Option<(*mut u8, u32)> {
        if !self.rcp.devices.mi.plain() {
            return None;
        }
        let Rcp { memory, devices, .. } = &mut self.rcp;
        memory.fastmem_rdram(&devices.bank)
    }

    /// Exposes a safe mutable slice to straight plain RDRAM for the portable fast HLE interpreter.
    pub(crate) fn fastmem_rdram_slice(&mut self) -> Option<&mut [u8]> {
        if !self.rcp.devices.mi.plain() {
            return None;
        }
        let Rcp { memory, devices, .. } = &mut self.rcp;
        memory.fastmem_rdram_slice(&devices.bank)
    }

    /// Ensures the RDP has finished any pending RDRAM writes before fast HLE CPU accesses RDRAM.
    #[inline]
    pub(crate) fn fastmem_prepare_rdp(&mut self) {
        self.rcp.memory.fastmem_prepare_rdp();
    }

    /// Bitmask of 128 KiB RDRAM regions that may have pending RDP GPU writes.
    #[inline]
    pub(crate) fn fastmem_rdp_write_mask(&self) -> u64 {
        self.rcp.memory.fastmem_rdp_write_mask()
    }

    /// Ensures any pending RDP GPU writes overlapping `[phys, phys + len)` have finished into RDRAM.
    #[inline]
    pub(crate) fn fastmem_prepare_rdp_range(&mut self, phys: u32, len: u32, write: bool) {
        self.rcp.memory.fastmem_prepare_rdp_range(phys, len, write);
    }

    /// A number that is another one after each change of what the RDP will still write.
    #[inline]
    pub(crate) fn fastmem_rdp_changes(&self) -> u64 {
        self.rcp.memory.rdp_changes
    }

    /// Whether the RDP will still write to any of these bytes.
    pub(crate) fn fastmem_rdp_writes(&self, phys: u32, len: u32) -> bool {
        self.rcp.memory.fastmem_rdp_writes(phys, len)
    }

    /// The interrupts of the MI, and the PI's status but for a direct write that is still on the bus, change only with an event. The RSP, which can
    /// change the first, is idle.
    pub(crate) fn fastmem_is_steady(&self, at: u64, phys: u32) -> bool {
        let steady = match phys {
            0x0430_0008 => true,
            0x0460_0010 => self.rcp.devices.pi.writing(at * PROCESSOR / RCP).is_none(),
            _ => false,
        };
        steady && self.fastmem_is_apart(phys, false)
    }

    /// The MI's registers, and reads of the PI's, use no memory. **While the RSP is idle,** it is not run for them either ([`Bus::arrive`]).
    #[inline]
    pub(crate) fn fastmem_is_apart(&self, phys: u32, write: bool) -> bool {
        let apart = matches!((phys >> 20, write), (0x043, _) | (0x046, false));
        apart && self.rsp_idle && self.skips_idle_rsp
    }

    /// Marks the 4 KiB RDRAM pages set in `dirty_pages` as CPU-written for RDP coherence and clears `dirty_pages`.
    #[inline]
    pub(crate) fn fastmem_commit_dirty(&mut self, dirty_pages: &mut [u64; 32]) {
        self.rcp.memory.mark_written_fast(dirty_pages);
    }

    /// Returns and clears the bitmask of 4 KiB RDRAM pages written by DMA since the last check.
    #[inline]
    pub(crate) fn fastmem_take_dma_dirty(&mut self) -> Option<[u64; 32]> {
        self.rcp.memory.take_dma_dirty()
    }

    /// An access begins at this cycle of the processor. It gives the RCP's cycle: its clock is SysAD's.
    ///
    /// **Nothing is ever due here.** The processor only uses the bus at cycles before [`Bus::stop_at`], and such a
    /// cycle begins before the next event.
    #[inline(always)]
    fn arrive(&mut self, at: u64, address: u32) -> u64 {
        let time = at * PROCESSOR;
        debug_assert!(time < self.rcp.events.next(), "an access at or after the stop");
        debug_assert!(time >= self.rcp.devices.now, "an access before the last event or access");
        let is_rsp_or_rdp = matches!(address >> 20, 0x040 | 0x041);
        let cycle = time / RCP;
        if cycle <= self.rsp_ran && self.rsp_spins.is_none()
            || (self.rsp_idle && self.skips_idle_rsp && !is_rsp_or_rdp)
        {
            let now = &mut self.rcp.devices.now;
            *now = time.max(*now);
        } else {
            self.run_rsp_to(time, Why::Access(address));
        }
        // An access to the RSP or the RDP's registers would only undo it
        if !is_rsp_or_rdp && self.lead.is_none() && self.leads && !self.rsp_idle {
            self.lead();
        }
        self.rcp.devices.now.div_ceil(RCP)
    }

    /// How many of its cycles the processor waits until a cycle of the RCP.
    #[inline(always)]
    fn wait(&self, at: u64, until: u64) -> u32 {
        let cycles = to_processor(of_rcp(until)).saturating_sub(at);
        u32::try_from(cycles).unwrap_or(NO_ANSWER).min(NO_ANSWER - 1)
    }

    // How long the memory takes

    /// The memory is asked.
    #[inline(always)]
    fn ask(&mut self, at: u64, address: u32, bytes: u32, write: bool) -> u64 {
        self.rcp.run_rdp();
        self.ask_after_rdp(at, address, bytes, write)
    }

    /// The memory is asked after `rcp.run_rdp()` has already run at the current time.
    #[inline(always)]
    fn ask_after_rdp(&mut self, at: u64, address: u32, bytes: u32, write: bool) -> u64 {
        let devices = &mut self.rcp.devices;
        let wait = if devices.dpc.busy(at) { RDP_WAIT } else { 0 };
        devices.bank.channel.short(at + wait, address, bytes, write)
    }

    /// A read, until this many words of it were on SysAD. The first ones come while the others are still being read.
    #[inline(always)]
    fn read_time(&mut self, at: u64, start: u64, address: u32, bytes: u32, words: u64) -> u32 {
        let done = self.ask(start + READ_REQUEST, address, bytes, false);
        let first = done - u64::from(bytes.div_ceil(8) - 1);
        self.wait(at, first + READ_ANSWER + words)
    }

    /// Same as [`Bus::read_time`] when `rcp.run_rdp()` has already run.
    #[inline(always)]
    fn read_time_after_rdp(
        &mut self,
        at: u64,
        start: u64,
        address: u32,
        bytes: u32,
        words: u64,
    ) -> u32 {
        let done = self.ask_after_rdp(start + READ_REQUEST, address, bytes, false);
        let first = done - u64::from(bytes.div_ceil(8) - 1);
        self.wait(at, first + READ_ANSWER + words)
    }

    /// A write, until the next access can begin.
    #[inline(always)]
    fn write_time(&mut self, at: u64, start: u64, address: u32, bytes: u32) -> u32 {
        let done = self.ask(start + WRITE_REQUEST, address, bytes, true);
        self.wait(at, done + WRITE_REST)
    }

    /// Same as [`Bus::write_time`] when `rcp.run_rdp()` has already run.
    #[inline(always)]
    fn write_time_after_rdp(&mut self, at: u64, start: u64, address: u32, bytes: u32) -> u32 {
        let done = self.ask_after_rdp(start + WRITE_REQUEST, address, bytes, true);
        self.wait(at, done + WRITE_REST)
    }

    // The memory, with the MI's modes

    /// Reads memory. **Guesses:** with EBus mode, the other 28 bits are 0. With upper mode, the word at a multiple of 8 is
    /// read. It does nothing to 64 bits, and neither does the mode for repeated writes to any read.
    fn read_memory(&mut self, address: u32, size: Size) -> u64 {
        if self.rcp.devices.mi.plain() {
            let mut data = [0; 8];
            let bytes = size.bytes();
            self.rcp.read_memory(address, &mut data[8 - bytes..]);
            return u64::from_be_bytes(data);
        }
        if self.rcp.devices.mi.ebus {
            self.rcp.run_rdp();
            let Rcp { memory, devices, .. } = &mut self.rcp;
            let mut read = |address| u32::from(memory.ninth(&mut devices.bank, address));
            return match size {
                Size::Double => u64::from(read(address)) << 32 | u64::from(read(address + 4)),
                _ => size.take(address, read(address & !3)),
            };
        }
        let mut data = [0; 8];
        self.rcp.read_memory(address & !7, &mut data);
        let both = u64::from_be_bytes(data);
        match size {
            Size::Double => both,
            _ if self.rcp.devices.mi.upper || address & 4 == 0 => {
                size.take(address, (both >> 32) as u32)
            }
            _ => size.take(address, both as u32),
        }
    }

    /// Writes bytes of memory. `words` is all that the processor drove for the 8 bytes that they are in. **Guess:** in EBus mode,
    /// the bytes are written too, and upper mode does nothing to a write.
    fn write_memory(&mut self, address: u32, data: &[u8], words: u64) {
        self.rcp.write_memory(address, data);
        if self.rcp.devices.mi.ebus {
            let Rcp { memory, devices, .. } = &mut self.rcp;
            for (place, shift) in [(address & !7, 32), (address | 7, 0)] {
                let place = place & !3;
                let mask = (0..4).fold(0, |mask, byte| {
                    let stored = (place + byte).wrapping_sub(address) < data.len() as u32;
                    mask | u8::from(stored) << (3 - byte)
                });
                if mask != 0 {
                    let bits = (words >> shift) as u8 & 0xF;
                    memory.set_ninth(&mut devices.bank, place, bits, mask);
                }
            }
        }
    }

    /// Repeats 8 bytes, and gives how many bytes the RI sends.
    fn repeat(&mut self, address: u32, pattern: u64) -> u32 {
        let (range, octbytes) = self.rcp.devices.mi.repeated(address);
        let pattern = pattern.to_be_bytes();
        let mut data = [0; 128];
        let length = range.clone().count().min(data.len());
        for (byte, place) in data[..length].iter_mut().zip(range) {
            *byte = pattern[(place & 7) as usize];
        }
        if length > 0 {
            self.rcp.write_memory(address, &data[..length]);
        }
        octbytes * 8
    }

    // The memory's registers

    /// Reads one. The chip's 4 bytes are the first ones of 8, so a register that is not at a multiple of 8 needs
    /// upper mode. **Guess:** the others are 0.
    /// Without a chip, it is `None` when that hangs ([`crate::Guesses`]).
    fn read_chip(&mut self, address: u32, size: Size) -> Option<u64> {
        let Bank { chips, ri, .. } = &mut self.rcp.devices.bank;
        let word = match chips.read(address) {
            Some(word) => word,
            None => {
                ri.note(crate::rdram::NO_CHIP);
                if self.guesses.registers_without_chip_hang {
                    return None;
                }
                0
            }
        };
        Some(match size {
            Size::Double => u64::from(word) << 32,
            _ if self.rcp.devices.mi.upper || address & 4 == 0 => size.take(address, word),
            _ => 0,
        })
    }

    /// Writes one, or several.
    fn write_chip(&mut self, address: u32, size: Size, value: u64) {
        let mi = &mut self.rcp.devices.mi;
        let word = u64::from(size.drive(address, value));
        let (words, sent) = if mi.repeat {
            let words = if size == Size::Double { value } else { word << 32 | word };
            (words, mi.repeated(address).1 as usize * 8)
        } else if size == Size::Double {
            (value, 8)
        } else if mi.upper {
            (word << 32, 8)
        } else {
            // The address chooses the half, and the other is a guess
            let other = match self.guesses.odd_register_writes {
                crate::OddRegisterWrites::Both => word,
                crate::OddRegisterWrites::Zeros => 0,
                crate::OddRegisterWrites::Before if address & 4 == 0 => mi.last & 0xFFFF_FFFF,
                crate::OddRegisterWrites::Before => mi.last >> 32,
            };
            let words = if address & 4 == 0 { word << 32 | other } else { other << 32 | word };
            (words, 8)
        };
        mi.last = words;
        let bytes = words.to_be_bytes();
        let sent = |at: usize| if at < sent { bytes[at % 8] } else { 0 };
        let late = self.guesses.late_writes_take_next_register;
        self.rcp.devices.bank.chips.write(address, sent, late);
    }

    // Devices

    /// Reads 32 bits of a device, and says how long that takes. Nothing answers 64 bits, and some addresses.
    fn read_device(&mut self, at: u64, start: u64, address: u32) -> (u32, u32) {
        match address >> 20 {
            0x040 if address & 0xF_FFFF < 0xC_0000 => {
                if let Some(watch) = &mut self.imem_watch {
                    watch.read(address);
                }
                self.behind(Cause::ReadsRsp);
                self.run_rsp_to(self.rcp.devices.now, Why::Access(address));
                let cycle = self.rcp.cycle();
                let word = self.rsp.read(cycle, address, &mut self.rcp);
                self.look_at_rsp();
                (word, REGISTER)
            }
            0x043 => (self.rcp.read_register(address), MI_REGISTER),
            0x041 | 0x042 | 0x044..=0x048 => (self.rcp.read_register(address), REGISTER),
            0x1FC => {
                let (word, until) = self.rcp.read_pif(address);
                (word, self.wait(at, until))
            }
            0x050..=0x7FF => {
                let (word, time) = self.rcp.read_bus(address);
                (word, time.map_or(REGISTER, |time| self.wait(at, start + time)))
            }
            _ => (0, NO_ANSWER),
        }
    }

    /// Writes 32 bits of a device. **Where nothing answers, the write is lost.** n64brew's Memory map says that it stops the
    /// processor in the RCP's own addresses, and that it is ignored from 80000000 on. What the processor does when a
    /// write gets no answer is not known, so it goes on (a guess).
    fn write_device(&mut self, address: u32, word: u32) -> u32 {
        match address >> 20 {
            0x040 if address & 0xF_FFFF < 0xC_0000 => {
                if let Some(watch) = &mut self.imem_watch {
                    watch.write(address);
                }
                self.behind(Cause::WritesRsp);
                self.run_rsp_to(self.rcp.devices.now, Why::Access(address));
                let cycle = self.rcp.cycle();
                let halted = self.rsp.halted();
                self.rsp.write(cycle, address, word, &mut self.rcp);
                self.rcp.activity.rsp_tasks += u64::from(halted && !self.rsp.halted());
                self.look_at_rsp();
            }
            0x041 => {
                // Commands can be in DMEM, as the RSP left it until now. It is only read where the write takes it.
                self.behind(Cause::WritesDpc);
                self.run_rsp_to(self.rcp.devices.now, Why::Access(address));
                let cycle = self.rcp.cycle();
                let register = (address >> 2 & 7) as u8;
                let mut dmem = [0; 4096];
                if self.rcp.devices.dpc.takes_dmem(register, word) {
                    dmem = self.rsp.dmem(cycle, &mut self.rcp);
                    self.look_at_rsp();
                }
                self.rcp.write_dpc(cycle, register, word, &dmem);
                // What the RSP was told of the registers can be wrong now
                self.rsp.dpc_changed(cycle, self.rcp.devices.dpc.is_frozen());
                self.look_at_rsp();
            }
            0x043 => {
                self.rcp.write_register(address, word);
                return MI_REGISTER;
            }
            0x042 | 0x044..=0x048 => self.rcp.write_register(address, word),
            0x1FC => self.rcp.write_pif(address, word),
            0x050..=0x7FF => self.rcp.write_bus(address, word),
            _ => {}
        }
        REGISTER
    }

    // What the processor calls

    /// Reads, and gives the value in the low bits and how many cycles pass until all of it was on SysAD, or [`NO_ANSWER`].
    pub(crate) fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        let (value, cycles) = self.read_inner(at, address, size);
        self.traced(at, "read", address, value, cycles);
        if self.probe.is_some() {
            let seen = self.seen(address, false);
            if let Some(probe) = &mut self.probe {
                probe.note(at, address, size.bytes() as u8, false, value, seen);
            }
        }
        if cycles == NO_ANSWER {
            self.rcp.activity.no_answer(address);
        }
        (value, cycles)
    }

    fn read_inner(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        let start = self.arrive(at, address);
        if address < 0x0400_0000 {
            let value = if address < MEMORY_END {
                self.read_memory(address, size)
            } else {
                match self.read_chip(address, size) {
                    Some(value) => value,
                    None => return (0, NO_ANSWER),
                }
            };
            let bytes = size.bytes() as u32;
            let words = u64::from(bytes.div_ceil(4));
            return (value, self.read_time(at, start, address, bytes, words));
        }
        if size == Size::Double {
            return (0, NO_ANSWER);
        }
        let (word, cycles) = self.read_device(at, start, address);
        // A device gives its 32 bits. The PI's begin at the address itself, as it only leaves out its lowest bit. So 16 bits that are not
        // at a multiple of 4 come from the next ones, as the Memory map says.
        (size.take(address, word), cycles)
    }

    /// Writes, and gives how many cycles pass until the next access can begin. `value` is the whole register.
    pub(crate) fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
        self.traced(at, "write", address, value, 0);
        if self.probe.is_some() {
            let seen = self.seen(address, true);
            if let Some(probe) = &mut self.probe {
                probe.note(at, address, size.bytes() as u8, true, value, seen);
            }
        }
        let start = self.arrive(at, address);
        if address >= 0x0400_0000 {
            return self.write_device(address, size.drive(address, value));
        }
        let mut bytes = size.bytes() as u32;
        if address >= MEMORY_END {
            self.write_chip(address, size, value);
        } else if self.rcp.devices.mi.repeat {
            let word = u64::from(size.drive(address, value));
            let pattern = if size == Size::Double { value } else { word << 32 | word };
            bytes = self.repeat(address, pattern);
        } else {
            let data = value.to_be_bytes();
            let word = u64::from(size.drive(address, value));
            let words = if size == Size::Double { value } else { word << 32 | word };
            self.write_memory(address, &data[8 - size.bytes()..], words);
        }
        self.write_time(at, start, address, bytes)
    }

    /// Writes the bytes of the 8 at `address & !7` that are in `mask`, with the first one in its highest bit. They are all in
    /// one word. **Guess:** a device gets all 32 bits of that word, also those outside of the mask, as it does for
    /// other stores. No page has this case. A repeated write repeats the word.
    pub(crate) fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        self.traced(at, "write_masked", address, value & u64::from(mask), 0);
        if self.probe.is_some() {
            let seen = self.seen(address, true);
            if let Some(probe) = &mut self.probe {
                probe.note(
                    at,
                    address,
                    mask.count_ones() as u8,
                    true,
                    value & u64::from(mask),
                    seen,
                );
            }
        }
        let start = self.arrive(at, address);
        let second = mask & 0xF0 == 0;
        let word = if second { value as u32 } else { (value >> 32) as u32 };
        let place = address & !7 | if second { 4 } else { 0 };
        if address >= 0x0400_0000 {
            return self.write_device(place, word);
        }
        let first = mask.leading_zeros();
        let address = address & !7 | (first & 7);
        let mut bytes = mask.count_ones();
        if address >= MEMORY_END {
            self.write_chip(place, Size::Word, word.into());
        } else if self.rcp.devices.mi.repeat {
            bytes = self.repeat(address, u64::from(word) << 32 | u64::from(word));
        } else {
            let data = value.to_be_bytes();
            for byte in (0..8).filter(|byte| mask << byte & 0x80 != 0) {
                let place = address & !7 | byte as u32;
                self.write_memory(place, &data[byte..=byte], value);
            }
        }
        self.write_time(at, start, address, bytes)
    }

    /// Fills a line of a cache: 4 words for data, until the first two are there, or 8 for instructions, until all are.
    /// Only the memory answers this, and its registers by the guess in [`crate::Guesses`].
    pub(crate) fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        let cycles = self.read_line_inner(at, address, line);
        if self.rcp.trace.is_some() {
            self.traced(at, "read_line", address, fold(line), cycles);
        }
        if self.probe.is_some() {
            let seen = self.seen(address, false);
            if let Some(probe) = &mut self.probe {
                probe.note(at, address, line.len() as u8 * 4, false, fold(line), seen);
            }
        }
        if cycles == NO_ANSWER {
            self.rcp.activity.no_answer(address);
        }
        cycles
    }

    fn read_line_inner(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        let start = self.arrive(at, address);
        if (MEMORY_END..0x0400_0000).contains(&address) && !self.guesses.register_lines_hang {
            line.fill(0);
            let Some(word) = self.read_chip(address, Size::Word) else { return NO_ANSWER };
            line[0] = word as u32;
            let words = if line.len() > 4 { 8 } else { 2 };
            return self.read_time(at, start, address, 4, words);
        }
        if address >= MEMORY_END {
            return NO_ANSWER;
        }
        let words_to_read = line.len().min(8);
        self.rcp.read_memory_words(address, &mut line[..words_to_read]);
        let words = if line.len() > 4 { 8 } else { 2 };
        let length = (words_to_read * 4) as u32;
        self.read_time_after_rdp(at, start, address, length, words)
    }

    /// Writes back a line of the data cache. **Outside of the memory, it is lost,** as other writes that nothing answers.
    pub(crate) fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        if self.rcp.trace.is_some() {
            self.traced(at, "write_line", address, fold(line), 0);
        }
        if self.probe.is_some() {
            let seen = self.seen(address, true);
            if let Some(probe) = &mut self.probe {
                probe.note(at, address, 16, true, fold(line), seen);
            }
        }
        let start = self.arrive(at, address);
        if address >= MEMORY_END {
            return REGISTER;
        }
        let mut bytes = 16;
        if self.rcp.devices.mi.repeat {
            // Only the last 8 bytes are kept, as the MIPS Interface page says
            let pattern = u64::from(line[2]) << 32 | u64::from(line[3]);
            bytes = self.repeat(address, pattern);
        } else if !self.rcp.devices.mi.ebus {
            // One write of the 16 bytes, which is the same as two of 8: nothing happens between them
            let mut bytes = [0; 16];
            for (to, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(line) {
                *to = word.to_be_bytes();
            }
            self.rcp.write_memory(address, &bytes);
            return self.write_time_after_rdp(at, start, address, 16);
        } else {
            let pairs = [(line[0], line[1]), (line[2], line[3])];
            for ((first, second), place) in pairs.into_iter().zip([0, 8]) {
                let words = u64::from(first) << 32 | u64::from(second);
                self.write_memory(address + place, &words.to_be_bytes(), words);
            }
        }
        self.write_time(at, start, address, bytes)
    }

    // States

    /// What a state has of the bus's counters: nothing. They start again after it was loaded.
    pub(crate) fn loaded(&mut self) {
        self.last_stop = self.rcp.devices.now;
        self.rsp_ran = 0;
        self.lead = None;
        self.rcp.find_events();
        self.rsp.dpc_changed(self.rcp.cycle(), self.rcp.devices.dpc.is_frozen());
        self.look_at_rsp();
    }
}
