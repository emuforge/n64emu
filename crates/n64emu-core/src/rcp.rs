//! The RCP but for the RSP and the RDP's inside: all its devices, what happens by itself, and the registers.
//!
//! [`Rcp::now`] is the time of what happens now, and never goes back. Everything that is due before it has happened.

use forge_state::{StateIo, Stateful};

use crate::{
    Counter, Pad, Region,
    ai::Ai,
    calls::{Part, RspCall, SchedulerCalls},
    dpc::{Dpc, Fetch},
    memory::{Bank, Memory, User},
    mi::{Interrupt, Mi},
    parts::{Cartridge, Parts, Pif, PifEvent, Rdp, RspBus},
    pi::{BLOCK, Direction, Pi, Stage},
    si::{Job, PIF_BLOCK, Si, WORD},
    time::{Edge, Event, Events, LAST, RCP, Ratio, of_rcp},
    timing::{LONGEST_FRAME, SHORTEST_FRAME},
    vi::{CURRENT, Vi},
};

/// All that is the console's own, as plain data. It is what a state has of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Devices {
    pub(crate) now: u64,
    /// When the frame began, and when it ends if nothing else ends it.
    pub(crate) frame_began: u64,
    frame_limit: u64,
    pub(crate) bank: Bank,
    pub(crate) mi: Mi,
    pub(crate) pi: Pi,
    pub(crate) si: Si,
    pub(crate) ai: Ai,
    pub(crate) vi: Vi,
    pub(crate) dpc: Dpc,
}

impl Devices {
    pub(crate) fn new(region: Region, size: u32) -> Self {
        Self {
            now: 0,
            frame_began: 0,
            frame_limit: 0,
            bank: Bank::new(size),
            mi: Mi::default(),
            pi: Pi::default(),
            si: Si::default(),
            ai: Ai::default(),
            vi: Vi::new(region.clock()),
            dpc: Dpc::default(),
        }
    }

    /// Whether they can be like this. They were loaded.
    pub(crate) fn is_sane(&self, clock: Ratio) -> bool {
        let (now, cycle) = (self.now, self.now / RCP);
        now < LAST
            && self.frame_began <= now
            && self.frame_limit > now
            && self.frame_limit - now <= LONGEST_FRAME
            && self.bank.channel.is_sane(cycle)
            && self.pi.is_sane(cycle)
            && self.si.is_sane(cycle)
            && self.ai.is_sane(now, clock)
            && self.vi.is_sane(now, clock)
            && self.dpc.is_sane(cycle)
    }
}

impl Stateful for Devices {
    fn state(&mut self, io: &mut StateIo) {
        let Self { now, frame_began, frame_limit, bank, mi, pi, si, ai, vi, dpc } = self;
        io.section(*b"TIME", 1, |io, _| {
            now.state(io);
            frame_began.state(io);
            frame_limit.state(io);
        });
        io.section(*b"RI  ", 1, |io, _| bank.state(io));
        io.section(*b"MI  ", 1, |io, _| mi.state(io));
        io.section(*b"PI  ", 1, |io, _| pi.state(io));
        io.section(*b"SI  ", 1, |io, _| si.state(io));
        io.section(*b"AI  ", 1, |io, _| ai.state(io));
        io.section(*b"VI  ", 1, |io, _| vi.state(io));
        io.section(*b"DPC ", 1, |io, _| dpc.state(io));
    }
}

/// **What the RCP did, for developers.** It is in no state, and changes nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Activity {
    pub(crate) rsp_tasks: u64,
    rsp_rows: u64,
    pi_transfers: u64,
    si_reads: u64,
    si_writes: u64,
    sound_buffers: u64,
    rdp_commands: u64,
    full_syncs: u64,
    no_answers: u64,
    /// The address of the first read without an answer, and 1 more, or 0.
    first_no_answer: u64,
}

impl Activity {
    pub(crate) fn no_answer(&mut self, address: u32) {
        if self.no_answers == 0 {
            self.first_no_answer = u64::from(address) + 1;
        }
        self.no_answers += 1;
    }

    fn counters(&self) -> Vec<Counter> {
        let Self {
            rsp_tasks,
            rsp_rows,
            pi_transfers,
            si_reads,
            si_writes,
            sound_buffers,
            rdp_commands,
            full_syncs,
            no_answers,
            first_no_answer,
        } = *self;
        [
            ("rsp_tasks", rsp_tasks),
            ("rsp_dma_rows", rsp_rows),
            ("pi_dmas", pi_transfers),
            ("si_reads_of_64_bytes", si_reads),
            ("si_writes_of_64_bytes", si_writes),
            ("sound_buffers", sound_buffers),
            ("rdp_commands", rdp_commands),
            ("rdp_full_syncs", full_syncs),
            ("reads_without_answer", no_answers),
            ("first_read_without_answer_plus_1", first_no_answer),
        ]
        .map(|(name, count)| Counter { name, count })
        .to_vec()
    }
}

/// All devices, the memory with the RDP, and what is on both buses.
pub(crate) struct Rcp<P: Parts> {
    pub(crate) devices: Devices,
    pub(crate) events: Events,
    pub(crate) region: Region,
    pub(crate) clock: Ratio,
    pub(crate) memory: Memory<P::Rdp>,
    pub(crate) cartridge: P::Cartridge,
    pub(crate) pif: P::Pif,
    /// What the PIF did to the processor, until the console does it. There is hardly ever more than one.
    pub(crate) for_processor: Vec<PifEvent>,
    /// What is held, for when a game asks.
    pub(crate) pads: [Pad; 4],
    /// The sound of this frame, and whether there has to be any.
    pub(crate) sound: Vec<i16>,
    pub(crate) sound_on: bool,
    /// The frame has ended, and the next one has not begun.
    pub(crate) frame_ended: bool,
    pub(crate) activity: Activity,
    /// **For developers:** IS-Viewer 64, while this is there. It is in no state.
    pub(crate) isviewer: Option<IsViewer>,
    /// **For developers:** a hash of the RSP's calls, the processor's accesses and the events, while this is there. It is in no state.
    pub(crate) trace: Option<Box<Trace>>,
    /// **For developers:** how long the scheduler's calls into each part run ([`crate::calls`]), while this is there. It is in no state.
    pub(crate) calls: Option<Box<SchedulerCalls>>,
    /// **While the RSP leads:** the RDP's registers as they are when the lead began, and until when each of them stays so
    /// ([`Ahead`]). It is in no state, and there only during [`crate::bus::Bus`]'s lead.
    pub(crate) ahead: Option<Ahead>,
}

/// **The RDP's registers as they are at a lead's start,** to answer the RSP's reads of them ahead of the console, where they are known
/// (`n64_rsp::Bus::may_call_ahead`): a read at a cycle before a register's steady time gives its value now. `Dpc::steady_until` says
/// until when each reads the same, if only the interface's own steps happen; it can be too early and never too late. What else could
/// change them earlier undoes the lead: the processor's writes of these registers (`Bus::behind`), and the RSP's own writes, which end a
/// lead before them. The processor's other uses of RDRAM can only delay the RDP's fetches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ahead {
    /// The cycle of the lead's start.
    pub(crate) from: u64,
    /// Each register's value.
    pub(crate) values: [u32; 8],
    /// Each register's first cycle at which it could read otherwise.
    pub(crate) steady: [u64; 8],
}

/// **For developers: what the console did, as a hash,** to find where two runs that should be the same part. Times are the RCP's cycles.
/// Inside `window`, each thing is also kept as a line, with a hash of its value and never the value.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    /// The hash of all so far, and how many.
    pub hash: u64,
    pub count: u64,
    /// The RCP's cycles from which and before which lines are kept.
    pub window: (u64, u64),
    pub lines: Vec<String>,
}

impl Trace {
    pub(crate) fn note(&mut self, cycle: u64, what: &str, place: u64, value: u64) {
        // How often the RSP asks this depends on how its runs are cut, so it is only kept as a line
        if what == "steady" {
            if (self.window.0..self.window.1).contains(&cycle) && self.lines.len() < 1_000_000 {
                self.lines.push(format!("{cycle} {what} {place:x} {value} -"));
            }
            return;
        }
        // Each thing's own hash is added, so that the order of things at the same time, which is the order of calls, does not count
        let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
        let kind = u64::from(what.as_bytes()[0]) << 8 | u64::from(what.as_bytes()[what.len() - 1]);
        for part in [cycle, kind, place, value] {
            hash = (hash ^ part).wrapping_mul(0x0000_0100_0000_01B3);
        }
        self.hash = self.hash.wrapping_add(hash ^ hash >> 29);
        self.count += 1;
        if (self.window.0..self.window.1).contains(&cycle) && self.lines.len() < 1_000_000 {
            let value = (value ^ 0xCBF2_9CE4_8422_2325).wrapping_mul(0x0000_0100_0000_01B3);
            self.lines.push(format!("{cycle} {what} {place:x} {value:016x} {hash:016x}"));
        }
    }
}

/// **For developers, and only for test programs:** IS-Viewer 64 in the cartridge's space, as `docs/development.md` proposes it (from
/// nemu64-test's README): 512 bytes at `13FF0020h` that read back what was written (a guess), and a word written to `13FF0014h` that gives that
/// many bytes of them as text. It goes over what the cartridge has there.
#[derive(Clone, Debug)]
pub(crate) struct IsViewer {
    buffer: [u8; ISVIEWER_SIZE as usize],
    /// What was given as text and not taken yet, up to [`ISVIEWER_KEPT`] bytes.
    pub(crate) text: Vec<u8>,
}

const ISVIEWER_LENGTH: u32 = 0x13FF_0014;
const ISVIEWER_BUFFER: u32 = 0x13FF_0020;
const ISVIEWER_SIZE: u32 = 0x200;
const ISVIEWER_KEPT: usize = 1 << 20;

impl Default for IsViewer {
    fn default() -> Self {
        Self { buffer: [0; ISVIEWER_SIZE as usize], text: Vec::new() }
    }
}

impl IsViewer {
    fn place(address: u32) -> Option<usize> {
        let at = address.wrapping_sub(ISVIEWER_BUFFER);
        (at < ISVIEWER_SIZE).then_some(at as usize)
    }
}

/// Reads from the cartridge's bus, and from IS-Viewer where it is there.
fn cartridge_read<C: Cartridge>(
    cartridge: &mut C,
    isviewer: &Option<IsViewer>,
    at: u64,
    (latched, offset): (u32, u32),
    data: &mut [u8],
) {
    cartridge.read(at, latched, offset, data);
    if let Some(viewer) = isviewer {
        for (i, byte) in data.iter_mut().enumerate() {
            let address = latched.wrapping_add(offset).wrapping_add(i as u32);
            if let Some(place) = IsViewer::place(address) {
                *byte = viewer.buffer[place];
            }
        }
    }
}

/// Writes to the cartridge's bus, and to IS-Viewer where it is there.
fn cartridge_write<C: Cartridge>(
    cartridge: &mut C,
    isviewer: &mut Option<IsViewer>,
    at: u64,
    (latched, offset): (u32, u32),
    data: &[u8],
) {
    cartridge.write(at, latched, offset, data);
    let Some(viewer) = isviewer else { return };
    let first = latched.wrapping_add(offset);
    for (i, &byte) in data.iter().enumerate() {
        if let Some(place) = IsViewer::place(first.wrapping_add(i as u32)) {
            viewer.buffer[place] = byte;
        }
    }
    if let (ISVIEWER_LENGTH, &[a, b, c, d]) = (first, data) {
        let length = (u32::from_be_bytes([a, b, c, d]).min(ISVIEWER_SIZE)) as usize;
        if viewer.text.len() + length <= ISVIEWER_KEPT {
            viewer.text.extend_from_slice(&viewer.buffer[..length]);
        }
    }
}

/// What the RDP's command interface needs, while it runs.
struct Commands<'a, R> {
    memory: &'a mut Memory<R>,
    bank: &'a mut Bank,
    ai: &'a mut Ai,
    clock: Ratio,
    sound: Option<&'a mut Vec<i16>>,
    buffer_began: bool,
    synced: bool,
    started: u64,
}

impl<R: Rdp> Fetch for Commands<'_, R> {
    fn length(first: u64) -> usize {
        R::length(first)
    }

    fn fetch(&mut self, at: u64, address: u32, words: &mut [u64]) -> u64 {
        let user = std::mem::replace(&mut self.memory.user, User::Fetch);
        let mut bytes = [0u8; crate::timing::COMMAND_BATCH * 8];
        let len = words.len() * 8;
        self.memory.read(self.bank, address, &mut bytes[..len]);
        for (word, chunk) in words.iter_mut().zip(bytes[..len].as_chunks::<8>().0) {
            *word = u64::from_be_bytes(*chunk);
        }
        self.memory.user = user;
        self.bank.channel.long(at, address, len as u32, false)
    }

    fn start(&mut self, at: u64, words: &[u64]) {
        // The samples that are read before this command are from before it
        let (memory, bank) = (&mut *self.memory, &mut *self.bank);
        let user = std::mem::replace(&mut memory.user, User::Sound);
        self.buffer_began |= self.ai.run_to(
            of_rcp(at),
            self.clock,
            |address, data| memory.read(bank, address, data),
            self.sound.as_deref_mut(),
        );
        memory.user = user;
        self.memory.start(words);
        self.started += 1;
    }

    fn synced(&mut self) {
        self.synced = true;
    }
}

impl<P: Parts> Rcp<P> {
    pub(crate) fn new(
        region: Region,
        size: u32,
        rdp: P::Rdp,
        cartridge: P::Cartridge,
        pif: P::Pif,
    ) -> Self {
        let mut new = Self {
            devices: Devices::new(region, size),
            events: Events::default(),
            region,
            clock: region.clock(),
            memory: Memory::new(rdp, size),
            cartridge,
            pif,
            for_processor: Vec::with_capacity(4),
            pads: [Pad::default(); 4],
            sound: Vec::with_capacity(2 * 8192),
            sound_on: true,
            frame_ended: false,
            activity: Activity::default(),
            isviewer: None,
            trace: None,
            calls: None,
            ahead: None,
        };
        new.begin_frame(0);
        new.find_events();
        new
    }

    /// This time in the RCP's cycles.
    pub(crate) fn cycle(&self) -> u64 {
        self.devices.now / RCP
    }

    /// When an event is. The RSP's is not known here.
    fn time_of(&self, event: Event) -> Option<u64> {
        let devices = &self.devices;
        Some(match event {
            Event::Rsp => return None,
            Event::Rdp => of_rcp(devices.dpc.next_sync::<Commands<P::Rdp>>()),
            Event::Pi => of_rcp(devices.pi.next()),
            Event::Si => of_rcp(devices.si.next()),
            Event::Pif => of_rcp(self.pif.next_event()),
            Event::Ai => devices.ai.next(self.clock),
            Event::Line => {
                if self.memory.hle {
                    devices.vi.next_hle(self.clock)
                } else {
                    devices.vi.next()
                }
            }
            Event::Frame => devices.frame_limit,
        })
    }

    /// **No event is before now.** One that is found for an earlier time is due at once, so that the processor is never
    /// told to stop before its last access.
    pub(crate) fn set_event(&mut self, event: Event, time: u64) {
        self.events.set(event, time.max(self.devices.now));
    }

    /// Looks again when an event is. **Everything that can change it has to call this.**
    pub(crate) fn look_at(&mut self, event: Event) {
        if let Some(time) = self.time_of(event) {
            self.set_event(event, time);
        }
    }

    /// Finds all that follows from the rest, after a state was loaded. The RSP's event is the bus's to find.
    pub(crate) fn find_events(&mut self) {
        self.devices.dpc.find_next::<Commands<P::Rdp>>();
        for event in
            [Event::Rdp, Event::Pi, Event::Si, Event::Pif, Event::Ai, Event::Line, Event::Frame]
        {
            self.look_at(event);
        }
    }

    /// Does what is due now. [`Rcp::now`] is the event's time.
    pub(crate) fn happen(&mut self, event: Event) {
        if let Some(calls) = &mut self.calls {
            // The RDP and the AI are counted where they run, as they also run at other times
            let part = match event {
                Event::Pi => Some(Part::Pi),
                Event::Si => Some(Part::Si),
                Event::Pif => Some(Part::Pif),
                Event::Line => Some(Part::Line),
                Event::Frame => Some(Part::Frame),
                Event::Rsp | Event::Rdp | Event::Ai => None,
            };
            if let Some(part) = part {
                calls.device(part, self.devices.now / RCP);
            }
        }
        match event {
            Event::Rsp => {}
            Event::Rdp => self.run_rdp(),
            Event::Pi => self.pi_step(),
            Event::Si => self.si_ends(),
            Event::Pif => {
                let cycle = self.cycle();
                while let Some(event) = self.pif.event(cycle) {
                    self.for_processor.push(event);
                }
                self.look_at(Event::Pif);
            }
            Event::Ai => self.run_ai(),
            Event::Line => self.line_begins(),
            Event::Frame => self.end_frame(),
        }
    }

    // Frames

    /// When the frame ends by itself. With the VI on, it is only a limit.
    fn begin_frame(&mut self, at: u64) {
        let devices = &mut self.devices;
        devices.frame_began = at;
        let field = self.clock.after(Edge::default(), self.region.usual_field()).at;
        let length = if devices.vi.on() { LONGEST_FRAME } else { field };
        devices.frame_limit = at + length;
    }

    fn end_frame(&mut self) {
        self.frame_ended = true;
        self.begin_frame(self.devices.now);
        self.look_at(Event::Frame);
    }

    fn line_begins(&mut self) {
        if self.memory.hle {
            self.run_rdp();
            self.catch_up_vi();
            self.look_at(Event::Line);
            return;
        }
        let cycle = self.cycle();
        self.run_rdp();
        let devices = &mut self.devices;
        let line = devices.vi.begin_line(self.clock);
        if line.interrupt {
            devices.mi.set(Interrupt::Vi, true);
        }
        let Bank { ri, channel, .. } = &mut devices.bank;
        ri.refresh(cycle, channel);
        let (address, bytes) = line.reads.unwrap_or_default();
        channel.picture_line(cycle, devices.vi.line_time() / RCP, address, bytes);
        if line.picture_ends && devices.now - devices.frame_began >= SHORTEST_FRAME {
            self.end_frame();
        }
        self.look_at(Event::Line);
    }

    /// Advances VI state through all skipped scanlines up to `self.devices.now` in CPU-HLE mode.
    fn catch_up_vi(&mut self) {
        let now = self.devices.now;
        let mut lines = 0u32;
        while self.devices.vi.next() <= now {
            let line = self.devices.vi.begin_line(self.clock);
            lines += 1;
            if line.interrupt {
                self.devices.mi.set(Interrupt::Vi, true);
            }
            if line.picture_ends && self.devices.now - self.devices.frame_began >= SHORTEST_FRAME {
                self.end_frame();
            }
        }
        if (lines & 1) != 0 {
            let cycle = self.cycle();
            let Bank { ri, channel, .. } = &mut self.devices.bank;
            ri.refresh(cycle, channel);
        }
    }

    /// Brings everything up to now that is left behind. It changes nothing that follows.
    pub(crate) fn catch_up(&mut self) {
        if self.memory.hle {
            self.catch_up_vi();
            self.look_at(Event::Line);
        }
        self.run_ai();
        let cycle = self.cycle();
        self.devices.bank.channel.picture_to(cycle);
    }

    // The memory

    /// The RDP's command interface comes up to now. **This comes before every use of the memory, and of its channel,** whoever
    /// makes it. The interface fetches its commands from there at earlier times, and has to come first.
    pub(crate) fn run_rdp(&mut self) {
        let cycle = self.cycle();
        let devices = &mut self.devices;
        if devices.dpc.next() > cycle {
            return;
        }
        let mut commands = Commands {
            memory: &mut self.memory,
            bank: &mut devices.bank,
            ai: &mut devices.ai,
            clock: self.clock,
            sound: self.sound_on.then_some(&mut self.sound),
            buffer_began: false,
            synced: false,
            started: 0,
        };
        if let Some(calls) = &mut self.calls {
            calls.device(Part::Rdp, cycle);
        }
        devices.dpc.run_to(cycle, &mut commands);
        let (began, synced) = (commands.buffer_began, commands.synced);
        self.activity.rdp_commands += commands.started;
        self.activity.full_syncs += u64::from(synced);
        self.activity.sound_buffers += u64::from(began);
        if synced {
            devices.mi.set(Interrupt::Dp, true);
        }
        if began {
            devices.mi.set(Interrupt::Ai, true);
            self.look_at(Event::Ai);
        }
        self.look_at(Event::Rdp);
    }

    /// **The RDP's registers now, for a lead of the RSP** ([`Ahead`]): the interface comes up to now first, as before any use of the
    /// memory. Its fetches up to now take their turn at the memory now rather than at its next use, which comes later and is not earlier in
    /// time, so nothing that uses the memory changes.
    pub(crate) fn ahead(&mut self) -> Ahead {
        self.run_rdp();
        let cycle = self.cycle();
        let (values, steady) = self.devices.dpc.ahead(cycle);
        Ahead { from: cycle, values, steady }
    }

    /// The AI comes up to now, after what the RDP did until then.
    fn run_ai(&mut self) {
        self.run_rdp();
        if let Some(calls) = &mut self.calls {
            calls.device(Part::Ai, self.devices.now / RCP);
        }
        let (memory, devices) = (&mut self.memory, &mut self.devices);
        let bank = &mut devices.bank;
        let user = std::mem::replace(&mut memory.user, User::Sound);
        let began = devices.ai.run_to(
            devices.now,
            self.clock,
            |address, data| memory.read(bank, address, data),
            self.sound_on.then_some(&mut self.sound),
        );
        memory.user = user;
        if began {
            devices.mi.set(Interrupt::Ai, true);
            self.activity.sound_buffers += 1;
        }
        self.look_at(Event::Ai);
    }

    /// **Our own start:** what the game's boot code would have left in the memory and the RCP ([`crate::parts::OwnBoot`]).
    pub(crate) fn own_start(&mut self, own: &crate::parts::OwnBoot) {
        let n64_pif::boot::Rdram { delay, mode, ras_interval, ref_row, ri } = own.rdram;
        let bank = &mut self.devices.bank;
        bank.chips.set_up_with(delay, mode, ras_interval, ref_row);
        bank.ri.set(ri);
        self.devices.mi.set_count(own.mi_repeat);
        (self.devices.pi.memory, self.devices.pi.bus) = own.pi_addresses;
        self.write_memory(own.copy_to, &own.copy);
        for &(address, word) in &own.words {
            self.write_memory(address, &word.to_be_bytes());
        }
    }

    /// Prepares RDP and AI once before executing an HLE RSP task.
    pub(crate) fn hle_begin_task(&mut self) {
        self.run_rdp();
        self.run_ai();
    }

    /// Mirrors an F3DEX/F3DEX2 FIFO microcode's initial `DPC` setup: clears `XBUS` (leaving
    /// `FREEZE` untouched, as only the CPU clears it), and when `DPC_FREEZE` is set, stages a
    /// zero-length `DPC_START`/`DPC_END` transfer so `DPC_STATUS` reports `START_VALID | END_VALID`
    /// (`0x682`) just like real FIFO microcode waiting for `DPC_CLR_FREEZE`.
    /// Returns `true` when `DPC_FREEZE` is active and the HLE task must pause until thaw.
    pub(crate) fn hle_setup_dpc_fifo(&mut self, output_buff: u32) -> bool {
        let cycle = self.cycle();
        // Real F3DEX/F3DEX2 FIFO microcode clears XBUS (bit 0) and leaves FREEZE (bit 2) untouched.
        self.devices.dpc.write::<Commands<P::Rdp>>(cycle, 3, 0x01, &[0; 4096]);
        let frozen = self.devices.dpc.is_frozen();
        if frozen {
            let addr = output_buff & 0x00FF_FFF8;
            self.devices.dpc.write::<Commands<P::Rdp>>(cycle, 0, addr, &[0; 4096]);
            self.devices.dpc.write::<Commands<P::Rdp>>(cycle, 1, addr, &[0; 4096]);
        }
        self.look_at(Event::Rdp);
        frozen
    }

    /// Clears `DPC_FREEZE` when draining a paused HLE graphics task (before saving state or leaving HLE).
    pub(crate) fn hle_clear_dpc_freeze(&mut self) {
        let cycle = self.cycle();
        self.devices.dpc.write::<Commands<P::Rdp>>(cycle, 3, 0x04, &[0; 4096]);
        self.look_at(Event::Rdp);
    }

    /// Writes to RDRAM directly for RSP HLE, noting DMA-dirty pages so `FastmemJit` stays coherent.
    pub(crate) fn hle_rdram_write(&mut self, address: u32, data: &[u8]) {
        self.before_write(address, data.len());
        self.memory.user = User::RspDma;
        self.memory.write(&mut self.devices.bank, address, data);
        self.memory.user = User::Processor;
    }

    /// Returns a direct read-only slice of contiguous RDRAM when straight-mapped (assumes `hle_begin_task` ran).
    #[inline]
    pub(crate) fn hle_rdram_slice(&mut self) -> Option<&[u8]> {
        if self.devices.bank.chips.straight() { Some(self.memory.rdp.bytes()) } else { None }
    }

    /// Reads from RDRAM directly for RSP HLE (assumes `hle_begin_task` already ran).
    pub(crate) fn hle_rdram_read(&mut self, address: u32, data: &mut [u8]) {
        if self.devices.bank.chips.straight() {
            let mem = self.memory.rdp.bytes();
            let start = address as usize;
            let end = start.saturating_add(data.len());
            if end <= mem.len() {
                data.copy_from_slice(&mem[start..end]);
                return;
            }
        }
        self.memory.user = User::RspDma;
        self.memory.read(&mut self.devices.bank, address, data);
        self.memory.user = User::Processor;
    }

    /// Feeds a single 64-bit RDP command emitted by RSP HLE directly into `RealRdp`.
    pub(crate) fn hle_emit_rdp(&mut self, words: &[u64]) {
        self.memory.start(words);
        self.activity.rdp_commands += 1;
    }

    /// Flushes batched RDP commands and raises `MI_INTR_DP` after an HLE-emitted `SyncFull`.
    pub(crate) fn hle_rdp_full_sync(&mut self) {
        self.memory.hand_over();
        self.activity.full_syncs += 1;
        self.devices.mi.set(Interrupt::Dp, true);
    }

    pub(crate) fn read_memory(&mut self, address: u32, data: &mut [u8]) {
        self.run_rdp();
        self.memory.read(&mut self.devices.bank, address, data);
    }

    pub(crate) fn read_memory_words(&mut self, address: u32, line: &mut [u32]) {
        self.run_rdp();
        self.memory.read_words(&mut self.devices.bank, address, line);
    }

    pub(crate) fn write_memory(&mut self, address: u32, data: &[u8]) {
        self.before_write(address, data.len());
        self.memory.write(&mut self.devices.bank, address, data);
    }

    /// Comes before these bytes are changed.
    pub(crate) fn before_write(&mut self, address: u32, length: usize) {
        self.run_rdp();
        let watched = self.devices.ai.watched();
        let end = address.saturating_add(length as u32);
        let seen = address < watched.end && watched.start < end;
        // While chips are elsewhere, two addresses can be the same memory
        if seen || !watched.is_empty() && !self.devices.bank.chips.straight() {
            self.run_ai();
        }
    }

    /// Splits what a DMA moves where its addresses, which have 24 bits, go on at 0.
    fn around(address: u32, length: usize) -> [(u32, std::ops::Range<usize>); 2] {
        let address = address & 0xFF_FFFF;
        let first = length.min((0x100_0000 - address) as usize);
        [(address, 0..first), (0, first..length)]
    }

    fn dma_from_memory(&mut self, user: User, address: u32, data: &mut [u8]) {
        let user = std::mem::replace(&mut self.memory.user, user);
        for (address, part) in Self::around(address, data.len()) {
            self.read_memory(address, &mut data[part]);
        }
        self.memory.user = user;
    }

    fn dma_to_memory(&mut self, user: User, address: u32, data: &[u8]) {
        let user = std::mem::replace(&mut self.memory.user, user);
        for (address, part) in Self::around(address, data.len()) {
            self.write_memory(address, &data[part]);
        }
        self.memory.user = user;
    }

    // The PI

    fn start_pi(&mut self, direction: Direction, length: u32) {
        if self.devices.pi.can_start() {
            self.activity.pi_transfers += 1;
            self.devices.pi.start(direction, length);
            self.begin_block(self.cycle());
        }
    }

    /// The next block of a DMA. One to the bus is first read from the memory.
    fn begin_block(&mut self, mut at: u64) {
        if self.devices.pi.direction == Direction::ToBus {
            let (kept, address) = self.devices.pi.kept();
            let kept = kept.start as usize..kept.end as usize;
            let mut data = [0; BLOCK];
            self.dma_from_memory(User::PiDma, address, &mut data[kept.clone()]);
            self.devices.pi.buffer[kept.clone()].copy_from_slice(&data[kept.clone()]);
            at = self.devices.bank.channel.long(at, address, kept.len() as u32, false);
        }
        self.devices.pi.begin_block(at);
        self.look_at(Event::Pi);
    }

    fn pi_step(&mut self) {
        let cycle = self.cycle();
        if self.devices.pi.stage != Stage::Block {
            self.devices.pi.stop();
            self.devices.mi.set(Interrupt::Pi, true);
            return self.look_at(Event::Pi);
        }
        let pi = &mut self.devices.pi;
        let (kept, address) = pi.kept();
        let kept = kept.start as usize..kept.end as usize;
        let (direction, skipped) = (pi.direction, pi.skipped());
        let mut data = pi.buffer;
        let mut done = 0;
        while let Some(piece) = pi.piece(done) {
            let part = &mut data[(skipped + done) as usize..][..piece.bytes as usize];
            match direction {
                Direction::ToMemory => {
                    let place = (piece.latched, piece.offset);
                    cartridge_read(&mut self.cartridge, &self.isviewer, cycle, place, part);
                }
                Direction::ToBus => {
                    let place = (piece.latched, piece.offset);
                    cartridge_write(&mut self.cartridge, &mut self.isviewer, cycle, place, part);
                }
            }
            done += piece.bytes;
        }
        pi.buffer = data;
        let mut at = cycle;
        if direction == Direction::ToMemory {
            self.dma_to_memory(User::PiDma, address, &data[kept.clone()]);
            at = self.devices.bank.channel.long(cycle, address, kept.len() as u32, true);
        }
        if self.devices.pi.end_block() {
            self.begin_block(at);
        } else {
            self.devices.pi.begin_ending(at.max(cycle + 1));
            self.look_at(Event::Pi);
        }
    }

    /// The processor reads 32 bits from the bus. It also gives how long it takes, if the bus is used.
    pub(crate) fn read_bus(&mut self, address: u32) -> (u32, Option<u64>) {
        let cycle = self.cycle();
        if let Some(word) = self.devices.pi.writing(cycle) {
            return (word, None);
        }
        let address = address & !1;
        let mut data = [0; 4];
        cartridge_read(&mut self.cartridge, &self.isviewer, cycle, (address, 0), &mut data);
        (u32::from_be_bytes(data), Some(self.devices.pi.direct(address)))
    }

    /// The processor writes 32 bits to it, and does not wait. One that comes during another is lost. **Guess:** the
    /// cartridge sees it at once, and not at its end.
    pub(crate) fn write_bus(&mut self, address: u32, word: u32) {
        let cycle = self.cycle();
        if self.devices.pi.writing(cycle).is_none() {
            let address = address & !1;
            let data = word.to_be_bytes();
            cartridge_write(&mut self.cartridge, &mut self.isviewer, cycle, (address, 0), &data);
            self.devices.pi.write_direct(cycle, address, word);
        }
    }

    // The SI

    /// Does what the job does to the PIF, once. It is at the job's end, or earlier when a read has to wait for it.
    fn finish_job(&mut self) {
        let cycle = self.cycle();
        let si = &mut self.devices.si;
        if std::mem::replace(&mut si.done, true) {
            return;
        }
        match si.job {
            Job::None | Job::ReadBlock => {}
            Job::WriteWord => self.pif.write_word(cycle, si.address, si.word),
            Job::ReadWord => si.word = self.pif.read_word(cycle, si.address),
            Job::WriteBlock => self.pif.write_block(cycle, si.address, &si.block),
        }
        self.look_at(Event::Pif);
    }

    fn si_ends(&mut self) {
        self.finish_job();
        if self.devices.si.job == Job::ReadBlock {
            let (block, address) = (self.devices.si.block, self.devices.si.memory);
            self.dma_to_memory(User::SiDma, address, &block);
            let cycle = self.cycle();
            self.devices.bank.channel.long(cycle, address, 64, true);
        }
        self.devices.si.end();
        self.devices.mi.set(Interrupt::Si, true);
        self.look_at(Event::Si);
    }

    /// The processor reads a word of the PIF, and waits for it: first until what the SI does now is over, and then for
    /// the word. **Guess:** it waits for a DMA as it does for a write. It gives the cycle at which the word is there.
    pub(crate) fn read_pif(&mut self, address: u32) -> (u32, u64) {
        let cycle = self.cycle();
        let mut from = cycle;
        if self.devices.si.busy() {
            self.finish_job();
            from = self.devices.si.next();
        }
        let address = address & 0x7FC;
        let word = self.pif.read_word(cycle, address);
        (self.devices.si.address, self.devices.si.word) = (address, word);
        self.look_at(Event::Pif);
        (word, from + WORD)
    }

    /// The processor writes a word of the PIF, and does not wait.
    pub(crate) fn write_pif(&mut self, address: u32, word: u32) {
        if self.devices.si.can_start(false) {
            self.devices.si.address = address & 0x7FC;
            self.start_word(Job::WriteWord, word);
        }
    }

    fn start_word(&mut self, job: Job, word: u32) {
        self.devices.si.word = word;
        self.devices.si.start(job, self.cycle() + WORD);
        self.look_at(Event::Si);
    }

    fn write_si(&mut self, register: u32, value: u32) {
        let cycle = self.cycle();
        let address = value & 0x7FC;
        match register {
            0 => self.devices.si.memory = value & 0xFF_FFFF,
            1 if self.devices.si.can_start(true) => {
                self.activity.si_reads += 1;
                let (block, wait) = self.pif.read_block(cycle, address, &self.pads);
                let si = &mut self.devices.si;
                (si.address, si.block) = (address, block);
                si.start(Job::ReadBlock, cycle + PIF_BLOCK + wait.min(1 << 31));
                si.done = true;
                self.look_at(Event::Pif);
            }
            4 if self.devices.si.can_start(true) => {
                self.activity.si_writes += 1;
                let from = self.devices.si.memory;
                let mut block = [0; 64];
                // **Guess:** all of it is read at the start
                self.dma_from_memory(User::SiDma, from, &mut block);
                self.devices.bank.channel.long(cycle, from, 64, false);
                let si = &mut self.devices.si;
                (si.address, si.block) = (address, block);
                si.start(Job::WriteBlock, cycle + PIF_BLOCK);
            }
            2 if self.devices.si.can_start(true) => self.start_word(Job::WriteWord, value),
            5 if self.devices.si.can_start(true) => self.start_word(Job::ReadWord, value),
            6 => self.devices.mi.set(Interrupt::Si, false),
            _ => {}
        }
        self.look_at(Event::Si);
    }

    // Registers, but for the RSP's

    /// Reads a register, from 04100000 to 048FFFFF.
    pub(crate) fn read_register(&mut self, address: u32) -> u32 {
        let (now, cycle) = (self.devices.now, self.cycle());
        let register = address >> 2 & 0xF;
        match address >> 20 & 0xF {
            1 => {
                self.run_rdp();
                self.devices.dpc.read(cycle, (register & 7) as u8)
            }
            3 => self.devices.mi.read(register & 3),
            4 => {
                if self.memory.hle {
                    self.catch_up_vi();
                }
                self.devices.vi.read(register as usize)
            }
            5 => {
                self.run_ai();
                self.devices.ai.read(now, register & 7, self.clock)
            }
            6 => self.devices.pi.read(cycle, register, self.devices.mi.has(Interrupt::Pi)),
            7 => {
                self.run_rdp();
                let Bank { ri, channel, .. } = &mut self.devices.bank;
                channel.picture_to(cycle);
                ri.read(register & 7, channel)
            }
            8 => self.devices.si.read(register, self.devices.mi.has(Interrupt::Si)),
            // The tests of the RDP's memories (042) are not emulated
            _ => 0,
        }
    }

    /// Writes one, but for the RDP's ([`RspBus::write_dpc`]).
    pub(crate) fn write_register(&mut self, address: u32, value: u32) {
        let cycle = self.cycle();
        let register = address >> 2 & 0xF;
        match address >> 20 & 0xF {
            3 => self.devices.mi.write(register & 3, value),
            4 => {
                if self.memory.hle {
                    self.catch_up_vi();
                }
                if register as usize == CURRENT {
                    self.devices.mi.set(Interrupt::Vi, false);
                }
                if self.devices.vi.write(register as usize, value) {
                    // It was turned on or off, so the frame has another limit. That is never before now.
                    let (now, began) = (self.devices.now, self.devices.frame_began);
                    self.begin_frame(began);
                    let limit = &mut self.devices.frame_limit;
                    *limit = (*limit).max(now + 1);
                    self.look_at(Event::Frame);
                }
                if self.memory.hle {
                    self.look_at(Event::Line);
                }
            }
            5 => {
                self.run_ai();
                let began = self.devices.ai.write(register & 7, value);
                if register & 7 == 3 {
                    self.devices.mi.set(Interrupt::Ai, false);
                }
                self.activity.sound_buffers += u64::from(began);
                if began {
                    self.devices.mi.set(Interrupt::Ai, true);
                }
                self.look_at(Event::Ai);
            }
            6 => match register {
                2 => self.start_pi(Direction::ToBus, value),
                3 => self.start_pi(Direction::ToMemory, value),
                4 => {
                    if value & 1 != 0 {
                        self.devices.pi.reset();
                        self.look_at(Event::Pi);
                    }
                    if value & 2 != 0 {
                        self.devices.mi.set(Interrupt::Pi, false);
                    }
                }
                _ => self.devices.pi.write(register, value),
            },
            7 => {
                self.run_rdp();
                let Bank { ri, channel, .. } = &mut self.devices.bank;
                channel.picture_to(cycle);
                ri.write(register & 7, value, channel);
            }
            8 => self.write_si(register, value),
            _ => {}
        }
    }

    /// The data of a port's Controller Pak, if one is plugged in, and a number that changes with it.
    pub(crate) fn pif_pak(&self, port: usize) -> Option<&[u8]> {
        self.pif.pak(port)
    }

    pub(crate) fn pif_pak_changes(&self, port: usize) -> u64 {
        self.pif.pak_changes(port)
    }

    /// What was counted on both buses.
    pub(crate) fn counters(&self) -> Vec<Counter> {
        [self.activity.counters(), self.cartridge.counters(), self.pif.counters()].concat()
    }
}

impl<P: Parts> Rcp<P> {
    /// The RSP runs late. **When it calls, it is its time,** so that what else runs late sees its calls in their order. Its times never go
    /// back, and are never past the time up to which it runs.
    fn traced(&mut self, at: u64, what: &str, place: u64, value: u64) {
        if let Some(trace) = &mut self.trace {
            trace.note(at, what, place, value);
        }
    }

    /// The RSP calls the bus at this cycle: the time is that call's, and the counters see what it was.
    fn rsp_calls(&mut self, at: u64, call: RspCall) {
        if let Some(calls) = &mut self.calls {
            calls.rsp_call(call, at);
        }
        let now = &mut self.devices.now;
        // Only a question about its last read can come late ([`RspBus::dpc_steady_until`]): all else would be answered from a later state
        debug_assert!(
            at >= *now / RCP || call == RspCall::DpcSteadyUntil,
            "{call:?} of the RSP at {at}, and it is {} already",
            *now / RCP
        );
        *now = of_rcp(at).max(*now);
    }
}

impl<P: Parts> RspBus for Rcp<P> {
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32 {
        self.rsp_calls(at, RspCall::DmaTime);
        self.run_rdp();
        self.activity.rsp_rows += 1;
        let start = at + crate::timing::RSP_DMA_START;
        if let Some(calls) = &mut self.calls {
            calls.lead_dma(start, &self.devices.bank.channel);
        }
        let until = self.devices.bank.channel.long(start, address & 0xFF_FFFF, bytes as u32, write);
        let time = u32::try_from(until - at).unwrap_or(u32::MAX);
        self.traced(
            at,
            "dma_time",
            u64::from(address) << 16 | bytes as u64,
            u64::from(time) << 1 | u64::from(write),
        );
        time
    }

    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) {
        self.rsp_calls(at, RspCall::DmaRead);
        self.dma_from_memory(User::RspDma, address, data);
        if self.trace.is_some() {
            let sum = data.iter().fold(0u64, |sum, &byte| sum.rotate_left(5) ^ u64::from(byte));
            self.traced(at, "dma_read", u64::from(address), sum);
        }
    }

    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) {
        self.rsp_calls(at, RspCall::DmaWrite);
        if self.trace.is_some() {
            let sum = data.iter().fold(0u64, |sum, &byte| sum.rotate_left(5) ^ u64::from(byte));
            self.traced(at, "dma_write", u64::from(address), sum);
        }
        self.dma_to_memory(User::RspDma, address, data);
    }

    fn read_dpc(&mut self, at: u64, register: u8) -> u32 {
        self.rsp_calls(at, RspCall::ReadDpc(register));
        self.run_rdp();
        let value = self.devices.dpc.read(self.cycle(), register);
        let counts = &mut self.memory.counts;
        let r = usize::from(register & 7);
        counts.rsp_register_reads += 1;
        counts.rsp_register_reads_each[r] += 1;
        counts.rsp_register_reads_same[r] += u64::from(counts.rsp_register_last[r] == value);
        counts.rsp_register_last[r] = value;
        self.traced(at, "read_dpc", u64::from(register), u64::from(value));
        value
    }

    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
        self.rsp_calls(at, RspCall::WriteDpc(register));
        self.traced(at, "write_dpc", u64::from(register), u64::from(value));
        self.run_rdp();
        let cycle = self.cycle();
        self.devices.dpc.write::<Commands<P::Rdp>>(cycle, register, value, dmem);
        self.look_at(Event::Rdp);
    }

    fn set_interrupt(&mut self, at: u64, on: bool) {
        self.rsp_calls(at, RspCall::SetInterrupt(on));
        self.traced(at, "set_interrupt", 0, u64::from(on));
        self.devices.mi.set(Interrupt::Sp, on);
    }

    fn dpc_steady_until(&mut self, at: u64, registers: u8) -> u64 {
        self.rsp_calls(at, RspCall::DpcSteadyUntil);
        self.run_rdp();
        // The RSP can ask after a cut for the time of its last read, and a register can have changed since then
        let (now, dpc) = (self.cycle(), &self.devices.dpc);
        let changed = dpc.changed_after(at, now, registers);
        let until = if changed { at + 1 } else { dpc.steady_until(now, registers) };
        self.traced(at, "steady", u64::from(registers), until);
        until
    }
}
