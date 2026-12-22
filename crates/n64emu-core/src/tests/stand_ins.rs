//! **Simple parts for tests.** They only do what their traits ask for, so that the console between them can be seen.

use std::{marker::PhantomData, ops::Range};

use forge_state::{StateIo, Stateful, state_enum};

use crate::{
    Counter, Pad, Pak, Parity, Picture, Region,
    bus::{Bus, Size},
    machine::{Machine, Set},
    parts::{Boot, Cartridge, Kept, Parts, Pif, PifEvent, Processor, Rdp, Rsp, RspBus, Start},
    pi::Domain,
    rcp::Rcp,
    time::{NEVER, PROCESSOR},
};

pub(super) const SIZE: u32 = 4 << 20;

/// Numbers that look random and are the same each time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Numbers(pub u64);

impl Stateful for Numbers {
    fn state(&mut self, io: &mut StateIo) {
        self.0.state(io);
    }
}

impl Numbers {
    pub(crate) fn next(&mut self) -> u64 {
        // Steele, Lea and Flood's SplitMix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }

    pub(crate) fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }
}

/// Saves all fields in one section.
macro_rules! section {
    ($t:ident $tag:literal { $($f:ident),* $(,)? }) => {
        impl Stateful for $t {
            fn state(&mut self, io: &mut StateIo) {
                let Self { $($f),* } = self;
                io.section(*$tag, 1, |io, _| { $($f.state(io);)* });
            }
        }
    };
}

/// A console with this processor, RSP and RDP, and simple other parts.
pub(super) struct With<C, R, D>(PhantomData<(C, R, D)>);

/// One line for each kind of console that a test needs.
macro_rules! consoles {
    ($(($c:ty, $r:ty, $d:ty)),* $(,)?) => {$(
        impl $crate::parts::Parts for $crate::tests::stand_ins::With<$c, $r, $d> {
            type Processor = $c;
            type Rsp = $r;
            type Rdp = $d;
            type Cartridge = $crate::tests::stand_ins::Rom;
            type Pif = $crate::tests::stand_ins::Controllers;
        }
    )*};
}
pub(super) use consoles;

consoles!((Script, Copier, Late), (Script, Copier, Early));

/// Nothing but simple parts.
pub(super) type Simple = With<Script, Copier, Late>;

pub(super) fn boot() -> Boot {
    let start = Start { pc: 0xFFFF_FFFF_A400_0040, registers: [0; 32], cop0: [None; 32], wait: 0 };
    let domain = Domain { latency: 64, pulse: 18, page: 7, release: 3 };
    Boot { start, rsp: vec![0; 0x2000].into_boxed_slice().try_into().unwrap(), domain, own: None }
}

/// Makes a console with memory that is set up.
pub(super) fn machine<P>(processor: P::Processor, rsp: P::Rsp, rdp: P::Rdp) -> Machine<P>
where
    P: Parts<Cartridge = Rom, Pif = Controllers>,
{
    let mut machine = Machine::new(Set {
        processor,
        rsp,
        rdp,
        cartridge: Rom::default(),
        pif: Controllers::default(),
        region: Region::Ntsc,
        size: SIZE,
        fill: 0,
        boot: boot(),
        reset: boot(),
    });
    machine.bus.rcp.devices.bank.chips.set_up();
    machine
}

pub(super) fn simple(script: Script) -> Machine<Simple> {
    machine(script, Copier::default(), Late::default())
}

// The processor

/// What a [`Script`] does, at its own time and in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Do {
    Read(u32, Size),
    Write(u32, Size, u64),
    Line(u32),
}

/// A processor that does what it is told. **Like the real one, it uses the bus only before the stop,** and what comes
/// later waits. It notes what it reads, how long each access takes, and each change of the interrupt pins.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Script {
    /// Each with the cycle that it is for. It is done later when the one before takes longer.
    pub todo: Vec<(u64, Do)>,
    done: usize,
    now: u64,
    free: u64,
    pub log: Vec<(u64, u64, u64)>,
    pins: u8,
    /// The times at which the pins changed, as far as a stop showed them.
    pub changes: Vec<(u64, u8)>,
    /// With this, it makes random accesses itself, and forgets the log but for its sum.
    pub random: Option<Numbers>,
    pub sum: u64,
    pub starts: u32,
    pub frozen: bool,
    /// How often it caught up while it waited ([`Processor::run_held`]). It is in no state.
    pub held: u64,
    /// How many times longer its random waits are than at first.
    pub slower: u64,
}

impl Stateful for Script {
    /// What it has to do is no part of it.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"CPU ", 1, |io, _| {
            io.io(&mut self.done);
            io.io(&mut self.now);
            io.io(&mut self.free);
            io.io(&mut self.pins);
            io.io(&mut self.random);
            io.io(&mut self.sum);
            io.io(&mut self.starts);
            io.io(&mut self.frozen);
        });
    }
}

impl Script {
    pub(super) fn new(todo: Vec<(u64, Do)>) -> Self {
        Self { todo, ..Self::default() }
    }

    pub(super) fn random(seed: u64) -> Self {
        Self { random: Some(Numbers(seed)), ..Self::default() }
    }

    /// The next thing to do, and when.
    fn next(&self) -> Option<(u64, Do)> {
        let Some(mut numbers) = self.random else {
            return self.todo.get(self.done).map(|&(at, what)| (at.max(self.free), what));
        };
        let wait = numbers.below(400);
        let at = self.free + wait * wait / 100 * (1 + self.slower);
        // A slower one also starts the RSP again, so that it runs much of the time
        if self.slower != 0 && numbers.below(4) == 0 {
            return Some((at, Do::Write(0x0404_0010, Size::Word, numbers.next())));
        }
        Some((at, random_access(&mut numbers)))
    }

    fn note(&mut self, at: u64, value: u64, cycles: u64) {
        if self.random.is_some() {
            let mut numbers = Numbers(self.sum ^ at);
            let all = numbers.next() ^ value;
            numbers.0 ^= all ^ cycles << 40;
            self.sum = numbers.next();
        } else {
            self.log.push((at, value, cycles));
        }
    }
}

/// An access that a game could make. It can be to anything.
fn random_access(numbers: &mut Numbers) -> Do {
    let size = [Size::Byte, Size::Half, Size::Word, Size::Word][numbers.below(4) as usize];
    let align = |address: u64| address as u32 & !7;
    let value = numbers.next();
    let ram = align(numbers.below(0x3000));
    match numbers.below(40) {
        0..=9 => Do::Read(ram, size),
        10..=15 => Do::Write(ram, size, value),
        16..=19 => Do::Line(ram & !15),
        // Nothing that depends on the VI's own setup, which frames need
        20 => Do::Write(
            0x0440_0000 + [1, 3, 4][numbers.below(3) as usize] * 4,
            Size::Word,
            value & 0x3FFE,
        ),
        21 => Do::Read(0x0440_0010, Size::Word),
        22 => Do::Write(0x0430_000C, Size::Word, value),
        23..=24 => Do::Read(0x0430_0008, Size::Word),
        25 => Do::Write(0x0460_0000, Size::Word, value & 0x2FFF),
        26 => Do::Write(0x0460_0004, Size::Word, 0x1000_0000 | value & 0xFFFE),
        27 => Do::Write(0x0460_0008 | align(value & 8) >> 1, Size::Word, value >> 8 & 0x7FF),
        28 => Do::Write(0x0460_000C, Size::Word, value >> 8 & 0x7FF),
        29 => Do::Read(0x0460_0000 + (numbers.below(5) as u32) * 4, Size::Word),
        30 => Do::Write(0x0480_0000, Size::Word, value & 0x2FF8),
        31 => Do::Write(
            0x0480_0000 + [0x04, 0x08, 0x10, 0x14, 0x18][numbers.below(5) as usize],
            Size::Word,
            0x7C0,
        ),
        32 => Do::Read(0x1FC0_07C0 | ram & 0x3C, size),
        33 => Do::Write(0x0450_0000, Size::Word, value & 0x2FFF),
        34 => Do::Write(0x0450_0004, Size::Word, value >> 16 & 0x7FF),
        35 => Do::Write(
            0x0450_0008 + (numbers.below(4) as u32) * 4,
            Size::Word,
            (value & 0x7FF).max(800) | 1,
        ),
        36 => Do::Read(0x0450_0004 + (numbers.below(3) as u32) * 4, Size::Word),
        37 => Do::Read(0x0410_0000 + (numbers.below(8) as u32) * 4, Size::Word),
        // Commands, which are in the memory that is also written to
        38 => Do::Write(0x0410_0000, Size::Word, value & 0x2FF8),
        _ => Do::Write(0x0410_0004, Size::Word, value & 0x2FF8),
    }
}

impl<P: Parts> Processor<P> for Script {
    fn start(&mut self, _: &Start, _: bool) {
        self.starts += 1;
    }

    fn run(&mut self, bus: &mut Bus<P>) {
        self.run_as(bus, None);
    }

    /// It waits until its next access, as the real one waits in a loop.
    fn waits_until(&self) -> Option<u64> {
        if self.frozen {
            return None;
        }
        Some(self.next().map_or(u64::MAX, |(at, _)| at))
    }

    fn run_held(&mut self, bus: &mut Bus<P>, seen: u32, stop: u64) {
        let until = <Self as Processor<P>>::waits_until(self);
        assert!(stop <= bus.stop_at() && until.is_some_and(|until| stop < until));
        self.held += 1;
        self.run_as(bus, Some((seen as u8, stop)));
    }

    fn freeze(&mut self) {
        self.frozen = true;
    }

    fn fits(read: &Self, at: u64) -> bool {
        read.now >= at
    }
}

impl Script {
    /// Runs, with the pins and the stop of the bus, or these.
    fn run_as<P: Parts>(&mut self, bus: &mut Bus<P>, held: Option<(u8, u64)>) {
        loop {
            let pins = held.map_or_else(|| bus.interrupts(), |held| held.0);
            if pins != self.pins {
                self.pins = pins;
                self.changes.push((self.now, pins));
                self.note(0, pins.into(), 0);
            }
            let stop = held.map_or_else(|| bus.stop_at(), |held| held.1);
            let next = self.next().filter(|&(at, _)| at < stop && !self.frozen);
            let Some((at, what)) = next else {
                self.now = self.now.max(stop);
                return;
            };
            let (value, cycles) = match what {
                Do::Read(address, size) => bus.read(at, address, size),
                Do::Write(address, size, value) => (0, bus.write(at, address, size, value)),
                Do::Line(address) => {
                    let mut line = [0; 4];
                    let cycles = bus.read_line(at, address, &mut line);
                    let sum = line
                        .iter()
                        .fold(0, |sum: u64, &word| sum.rotate_left(13) ^ u64::from(word));
                    (sum, cycles)
                }
            };
            assert!(bus.stop_at() >= at, "{what:x?} at {at} stops at {}", bus.stop_at());
            self.note(at, value, cycles.into());
            // One that is never answered is only noted here
            let cycles = if cycles == u32::MAX { 1 } else { cycles };
            self.now = self.now.max(at);
            self.free = at + u64::from(cycles).max(1);
            if let Some(numbers) = &mut self.random {
                numbers.next();
            }
            self.done += 1;
        }
    }
}

// The RSP

/// An RSP that copies 256 bytes from one place in RDRAM to another, again and again, and then sets its interrupt. It has no
/// program. Writing SP_STATUS (04040010) clears the interrupt, and starts it when it does nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Copier {
    now: u64,
    /// When the next row ends, and whether it reads.
    until: Option<u64>,
    reads: bool,
    place: u32,
    left: u32,
    buffer: Vec<u8>,
    /// What it read of the RDP's registers.
    seen: u64,
}
section!(Copier b"SP  " { now, until, reads, place, left, buffer, seen });

impl Copier {
    fn row<P: Parts>(&mut self, at: u64, bus: &mut Rcp<P>) {
        let place = if self.reads { self.place } else { self.place + 0x400 };
        let cycles = bus.dma_time(at, place, 256, !self.reads);
        self.until = Some(at + u64::from(cycles.max(1)));
    }
}

impl<P: Parts> Rsp<P> for Copier {
    fn run_to(&mut self, at: u64, bus: &mut Rcp<P>) {
        assert!(at >= self.now, "time went back");
        while let Some(end) = self.until.filter(|&end| end <= at) {
            // The RDP's registers move on with time: its clock, and where the commands are
            for register in [2, 3, 4, 5] {
                self.seen = self.seen.rotate_left(7) ^ u64::from(bus.read_dpc(end, register));
            }
            if self.reads {
                self.buffer.resize(256, 0);
                bus.dma_read(end, self.place, &mut self.buffer);
            } else {
                bus.dma_write(end, self.place + 0x400, &self.buffer);
                self.left -= 1;
                self.place += 64;
            }
            self.reads = !self.reads;
            if self.left > 0 {
                self.row(end, bus);
            } else {
                self.until = None;
                bus.set_interrupt(end, true);
                // Commands from DMEM, at the same time: a signal too
                let dmem = <Self as Rsp<P>>::dmem(self, end, bus);
                bus.write_dpc(end, 3, 2, &dmem);
                bus.write_dpc(end, 0, self.place & 0xF80, &dmem);
                bus.write_dpc(end, 1, (self.place & 0xF80) + 0x40, &dmem);
            }
        }
        self.now = at;
    }

    fn next_event(&self) -> Option<u64> {
        self.until
    }

    /// The interrupt comes at the end of the last row. Each row takes [`crate::timing::RSP_DMA_START`] and a cycle at least.
    fn next_signal(&self) -> Option<u64> {
        let rows = (u64::from(self.left) * 2).saturating_sub(u64::from(!self.reads));
        let row = crate::timing::RSP_DMA_START + 1;
        self.until.map(|until| until + rows.saturating_sub(1) * row)
    }

    fn read(&mut self, at: u64, address: u32, bus: &mut Rcp<P>) -> u32 {
        self.run_to(at, bus);
        address ^ self.left
    }

    fn write(&mut self, at: u64, address: u32, value: u32, bus: &mut Rcp<P>) {
        self.run_to(at, bus);
        if address == 0x0404_0010 {
            bus.set_interrupt(at, false);
            if self.until.is_none() {
                (self.reads, self.left, self.place) = (true, value & 7, value >> 4 & 0xFF8);
                if self.left > 0 {
                    self.row(at, bus);
                }
            }
        }
    }

    /// Commands that take some time each, with a full sync among them.
    fn dmem(&mut self, _: u64, _: &mut Rcp<P>) -> [u8; 4096] {
        std::array::from_fn(|i| match i % 64 {
            56 => 0x29,
            n if n % 8 == 0 => 0x36,
            n => n as u8,
        })
    }

    fn fits(read: &Self, at: u64) -> bool {
        read.now == at && read.until.is_none_or(|until| until > at)
    }

    fn halted(&self) -> bool {
        self.until.is_none()
    }
}

// The RDP

/// What both simple RDPs do: **command 01h copies 16 bytes,** from bits 31 to 16 (times 8) to bits 15 to 0 (times 8), and adds one to each. All
/// others do nothing.
fn copies(word: u64) -> Option<[Range<u32>; 2]> {
    let place = |bit: u32| {
        let place = (word >> bit & 0x5FF) as u32 * 8;
        place..place + 16
    };
    (word >> 56 & 0x3F == 1).then(|| [place(16), place(0)])
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Bytes {
    bytes: Vec<u8>,
    ninth: Vec<u8>,
}

impl Default for Bytes {
    fn default() -> Self {
        Self { bytes: vec![0; SIZE as usize], ninth: vec![0xF; SIZE as usize / 4] }
    }
}

impl Bytes {
    fn copy(&mut self, [from, to]: [Range<u32>; 2]) {
        let from: Vec<u8> = self.bytes[from.start as usize..from.end as usize].to_vec();
        for (to, from) in self.bytes[to.start as usize..to.end as usize].iter_mut().zip(from) {
            *to = from.wrapping_add(1);
        }
    }
}

/// How an RDP does its work. Nothing that a game sees may depend on it.
pub(super) trait When: Clone + Default + 'static {
    const LATE: bool;
}
#[derive(Clone, Default)]
pub(super) struct AtOnce;
impl When for AtOnce {
    const LATE: bool = false;
}
#[derive(Clone, Default)]
pub(super) struct AtTheEnd;
impl When for AtTheEnd {
    const LATE: bool = true;
}

/// An RDP that does each command at once, as if the GPU took no time.
pub(super) type Early = Drawer<AtOnce>;
/// **An RDP that does nothing before [`Rdp::finish`],** as the slowest GPU. A call to it that is missing shows old bytes.
pub(super) type Late = Drawer<AtTheEnd>;

#[derive(Clone, Default)]
pub(super) struct Drawer<W: When> {
    memory: Bytes,
    todo: Vec<[Range<u32>; 2]>,
    pending: Vec<Range<u32>>,
    writes: Vec<Range<u32>>,
    /// It cannot go on any more.
    pub broken: bool,
    /// How many commands there were, and how often it had to finish. Neither is in a state.
    pub words: usize,
    pub finished: usize,
    pub shown: Option<([u32; 14], u64)>,
    /// The picture that was started and not taken.
    started: Option<(Vec<u8>, Picture)>,
    when: PhantomData<W>,
}

impl<W: When> Kept for Drawer<W> {
    type Read = Vec<u8>;
    fn save(&mut self, io: &mut StateIo) {
        assert!(self.todo.is_empty(), "saved before it had finished");
        io.section(*b"RDP ", 1, |io, _| io.bytes(&mut self.memory.ninth));
    }
    fn read_state(&self, io: &mut StateIo) -> Vec<u8> {
        let mut ninth = vec![0; self.memory.ninth.len()];
        io.section(*b"RDP ", 1, |io, _| io.bytes(&mut ninth));
        ninth
    }
    fn replace(&mut self, read: Vec<u8>) -> Result<(), String> {
        (self.memory.ninth, self.todo) = (read, Vec::new());
        self.pending.clear();
        self.writes.clear();
        if self.broken { Err("no GPU".into()) } else { Ok(()) }
    }
}

impl<W: When> Rdp for Drawer<W> {
    fn length(first: u64) -> usize {
        match first >> 56 & 0x3F {
            0x0F => 22,
            0x24 | 0x25 => 2,
            _ => 1,
        }
    }
    fn bytes(&mut self) -> &[u8] {
        &self.memory.bytes
    }
    fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        &mut self.memory.bytes[range.start as usize..range.end as usize]
    }
    fn ninth(&mut self, address: u32) -> u8 {
        self.memory.ninth[address as usize / 4]
    }
    fn set_ninth(&mut self, address: u32, bits: u8) {
        self.memory.ninth[address as usize / 4] = bits;
    }
    fn commands(&mut self, words: &[u64]) -> Result<(), String> {
        let mut at = 0;
        while at < words.len() {
            if let Some(copy) = copies(words[at]) {
                self.pending.extend(copy.clone());
                self.writes.push(copy[1].clone());
                if W::LATE {
                    self.todo.push(copy);
                } else {
                    self.memory.copy(copy);
                }
            }
            at += Self::length(words[at]);
        }
        assert_eq!(at, words.len(), "a command was cut");
        self.words += words.len();
        if self.broken { Err("the GPU is gone".into()) } else { Ok(()) }
    }
    fn finish(&mut self) -> Result<(), String> {
        for copy in std::mem::take(&mut self.todo) {
            self.memory.copy(copy);
        }
        self.pending.clear();
        self.writes.clear();
        self.finished += 1;
        Ok(())
    }
    fn pending(&self) -> &[Range<u32>] {
        &self.pending
    }
    fn pending_writes(&self) -> &[Range<u32>] {
        &self.writes
    }
    /// The first 8 bytes as they are after all commands, as a GPU's copy of the memory has them, and does not finish.
    fn picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String> {
        self.shown = Some((*registers, field));
        if self.todo.is_empty() {
            rgba.extend_from_slice(&self.memory.bytes[..8]);
        } else {
            let mut after = self.memory.clone();
            for copy in &self.todo {
                after.copy(copy.clone());
            }
            rgba.extend_from_slice(&after.bytes[..8]);
        }
        let odd = registers[4] & 1 != 0;
        let parity = if odd { Parity::Odd } else { Parity::Even };
        let field = (registers[6] & 1 == 0).then_some(parity);
        Ok(Picture { width: 1, height: 2, field, whole: [1, 2], at: [0, 0] })
    }
    fn start_picture(&mut self, registers: &[u32; 14], field: u64) -> Result<(), String> {
        let mut rgba = Vec::new();
        let picture = self.picture(registers, field, &mut rgba)?;
        self.started = Some((rgba, picture));
        Ok(())
    }
    fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, String> {
        rgba.clear();
        Ok(self.started.take().map(|(bytes, picture)| {
            rgba.extend_from_slice(&bytes);
            picture
        }))
    }
}

// The cartridge

/// A cartridge with 64 KiB of memory at 10000000 that can be written to. Elsewhere, nothing answers.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Rom {
    pub bytes: Vec<u8>,
    changes: u64,
    last: u64,
}
section!(Rom b"CART" { bytes, changes, last });

impl Default for Rom {
    fn default() -> Self {
        let bytes = (0..0x1_0000u32).map(|i| (i ^ i >> 8) as u8).collect();
        Self { bytes, changes: 0, last: 0 }
    }
}

impl Cartridge for Rom {
    fn read(&mut self, at: u64, latched: u32, offset: u32, data: &mut [u8]) {
        assert!(at >= self.last, "time went back");
        self.last = at;
        for (byte, i) in data.iter_mut().zip(offset..) {
            let address = latched + i;
            // The low half of the address that is on the bus, again and again
            let open = latched.to_be_bytes()[2 + (i & 1) as usize];
            let place = address.wrapping_sub(0x1000_0000) as usize;
            *byte = self.bytes.get(place).copied().unwrap_or(open);
        }
    }
    fn write(&mut self, at: u64, latched: u32, offset: u32, data: &[u8]) {
        assert!(at >= self.last, "time went back");
        self.last = at;
        for (&byte, i) in data.iter().zip(offset..) {
            let place = (latched + i).wrapping_sub(0x1000_0000) as usize;
            if let Some(place) = self.bytes.get_mut(place) {
                *place = byte;
                self.changes += 1;
            }
        }
    }
    fn battery(&self) -> Vec<u8> {
        self.bytes[0xFF00..].to_vec()
    }
    fn battery_changes(&self) -> u64 {
        self.changes
    }
    fn counters(&self) -> Vec<Counter> {
        vec![Counter { name: "writes", count: self.changes }]
    }
}

// The PIF

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Reset {
    #[default]
    Off,
    Pressed,
    Warned,
}
state_enum!(Reset { Off, Pressed, Warned });

/// A PIF that only has its memory, and gives the buttons of the first controller for a block. A reset's NMI comes
/// 1,000 cycles after its warning.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Controllers {
    memory: [u8; 64],
    reset: Reset,
    reset_at: u64,
    last: u64,
    pub plugged: [bool; 4],
    pub freeze_at: Option<u64>,
    pub keeps: Vec<u8>,
    paks: [Option<Vec<u8>>; 4],
}
section!(Controllers b"PIF " { memory, reset, reset_at, last, plugged, freeze_at, keeps, paks });

impl Default for Controllers {
    fn default() -> Self {
        Self {
            memory: [0; 64],
            reset: Reset::Off,
            reset_at: 0,
            last: 0,
            plugged: [false; 4],
            freeze_at: None,
            keeps: vec![1, 2, 3],
            paks: [const { None }; 4],
        }
    }
}

impl Controllers {
    fn word(&mut self, at: u64, address: u32) -> &mut [u8] {
        assert!(at >= self.last, "time went back");
        self.last = at;
        let place = (address & 0x3C) as usize;
        &mut self.memory[place..place + 4]
    }
}

impl Pif for Controllers {
    fn read_word(&mut self, at: u64, address: u32) -> u32 {
        let word = self.word(at, address);
        u32::from_be_bytes([word[0], word[1], word[2], word[3]])
    }
    fn write_word(&mut self, at: u64, address: u32, value: u32) {
        self.word(at, address).copy_from_slice(&value.to_be_bytes());
    }
    fn write_block(&mut self, at: u64, address: u32, data: &[u8; 64]) {
        self.word(at, address);
        self.memory = *data;
    }
    fn read_block(&mut self, at: u64, address: u32, pads: &[Pad; 4]) -> ([u8; 64], u64) {
        self.word(at, address);
        self.memory[..2].copy_from_slice(&pads[0].buttons.to_be_bytes());
        (self.memory, 5000)
    }
    fn reset_button(&mut self, at: u64, pressed: bool) {
        if pressed {
            (self.reset, self.reset_at) = (Reset::Pressed, at);
        }
    }
    fn next_event(&self) -> u64 {
        let reset = if self.reset == Reset::Off { NEVER } else { self.reset_at };
        reset.min(self.freeze_at.unwrap_or(NEVER))
    }
    fn event(&mut self, at: u64) -> Option<PifEvent> {
        if self.freeze_at.take_if(|freeze_at| *freeze_at <= at).is_some() {
            return Some(PifEvent::Freeze);
        }
        match self.reset {
            Reset::Pressed if self.reset_at <= at => {
                (self.reset, self.reset_at) = (Reset::Warned, self.reset_at + 1000);
                Some(PifEvent::ResetWarning)
            }
            Reset::Warned if self.reset_at <= at => {
                self.reset = Reset::Off;
                Some(PifEvent::Nmi)
            }
            _ => None,
        }
    }
    fn warns_of_reset(&self) -> bool {
        self.reset == Reset::Warned
    }
    fn plug(&mut self, port: usize, plugged: bool) {
        self.plugged[port] = plugged;
    }
    fn insert(&mut self, port: usize, pak: Pak) -> Result<Option<Vec<u8>>, String> {
        let data = if let Pak::Memory(data) = pak { Some(data) } else { None };
        Ok(std::mem::replace(&mut self.paks[port], data))
    }
    fn pak(&self, port: usize) -> Option<&[u8]> {
        self.paks[port].as_deref()
    }
    fn pak_changes(&self, _: usize) -> u64 {
        0
    }
    fn rumbles(&self, port: usize) -> bool {
        self.plugged[port]
    }
    fn battery(&self, _: u64) -> Vec<u8> {
        self.keeps.clone()
    }
    fn battery_changes(&self) -> u64 {
        0
    }
    fn counters(&self) -> Vec<Counter> {
        vec![Counter { name: "blocks", count: 0 }]
    }
}

/// When an access at this cycle is, in ticks.
pub(super) fn tick(cycle: u64) -> u64 {
    cycle * PROCESSOR
}
