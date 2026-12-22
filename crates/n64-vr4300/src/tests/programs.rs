//! Random programs with a random console, which the tests run cut in different ways. Also for the tests of a recompiler.

use forge_state::{StateIo, Stateful};

use super::asm::*;
use super::rig::*;
use crate::processor::{Stage, Vr4300};
use crate::{AFTER_ANSWER, BEHIND, Bus, NO_ANSWER, Size, register};

/// What the console does at some time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Changes the pins.
    Pins(u8),
    /// Changes what [`MASK`] lets through to a pin.
    Raised(u8),
    /// Changes a word of memory.
    Memory(u32, u32),
    /// Nothing, but the processor has to stop.
    Nothing,
}

/// Where the console's device is. A write there changes the pins at once, or makes an event.
pub const DEVICE: u32 = 0x0400_0000;

/// A register that a loop that waits may use again and again, as the MI's mask: which bits of [`Console::raised`] get to a pin. A write of 32 bits
/// sets it, and the time of its accesses is always the same.
pub const MASK: u32 = DEVICE + 0x1000;

/// A bus whose device makes events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Console {
    pub bus: TestBus,
    pub events: Vec<(u64, Event)>,
    /// What [`MASK`] lets through, and the mask.
    pub raised: u8,
    pub mask: u8,
    /// How many writes made the stop earlier, or changed the pins.
    pub earlier: usize,
    pub changed: usize,
}

impl Console {
    pub fn update(&mut self) {
        self.bus.stop = self.events.iter().map(|event| event.0).min().unwrap_or(u64::MAX);
    }

    fn device(&mut self, at: u64, value: u64) {
        let before = self.bus.stop;
        // From the same time on up to 127 cycles later.
        let time = at + (value >> 8 & 0x7F);
        match value & 7 {
            0 | 1 => {
                self.bus.pins = (value >> 3) as u8 & 0x1F;
                self.changed += 1;
            }
            2 | 3 => self.events.push((time, Event::Pins((value >> 3) as u8 & 0x1F))),
            4 => {
                self.events.push((time, Event::Memory(value as u32 & 0xFC0 | 0x4000, value as u32)))
            }
            5 => self.events.push((time, Event::Nothing)),
            6 if value & 0x8000 != 0 => self.raised = (value >> 3) as u8,
            7 => self.events.push((time, Event::Raised((value >> 3) as u8))),
            _ => self.bus.pins = 0,
        }
        if value == 0x8006 {
            self.bus.pins = 0;
        }
        self.events.truncate(6);
        self.update();
        self.earlier += usize::from(self.bus.stop < before);
    }

    /// Does what is due at a time, when nothing is before it.
    pub fn act(&mut self, time: u64) {
        let due: Vec<_> = self.events.extract_if(.., |event| event.0 == time).collect();
        for (_, event) in due {
            match event {
                Event::Pins(pins) => self.bus.pins = pins,
                Event::Raised(raised) => self.raised = raised,
                Event::Memory(address, value) => self.bus.set_word(address, value),
                Event::Nothing => {}
            }
        }
        self.update();
    }
}

impl Bus for Console {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        if self.repeats(address) && size == Size::Word {
            self.bus.read(at, address, size);
            return (self.mask.into(), 2);
        }
        let (value, wait) = self.bus.read(at, address, size);
        // It depends on the time, so that a difference there is seen.
        (value, if wait == NO_ANSWER { wait } else { wait + (at % 5) as u32 })
    }

    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
        if self.repeats(address) && size == Size::Word {
            self.bus.calls.push((at, Call::Write(address, size, value)));
            self.mask = value as u8;
            return 2;
        }
        if (DEVICE..DEVICE + 0x1000).contains(&address) {
            self.bus.calls.push((at, Call::Write(address, size, value)));
            self.device(at, value);
            return 3 + (value & 0x1F) as u32;
        }
        self.bus.write(at, address, size, value)
    }

    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        self.bus.write_masked(at, address, value, mask)
    }

    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        self.bus.read_line(at, address, line)
    }

    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        self.bus.write_line(at, address, line)
    }

    fn stop_at(&self) -> u64 {
        self.bus.stop_at()
    }

    fn interrupts(&self) -> u8 {
        self.bus.interrupts() | u8::from(self.raised & self.mask != 0) << 1
    }

    fn repeats(&self, address: u32) -> bool {
        address == MASK
    }

    fn kept(&self) -> u32 {
        self.mask.into()
    }

    fn raised(&self) -> u32 {
        u32::from(self.raised) << 8 | u32::from(self.bus.pins)
    }

    fn failed(&mut self) -> bool {
        self.bus.failed()
    }
}

/// Registers 1 to 4 and 24 have addresses, and only these are bases, but for a few times: cached, uncached, mapped, the device, and the program.
pub const BASES: [(usize, u64); 5] =
    [(1, DATA), (2, UNCACHED), (3, 0x4000), (4, 0xFFFF_FFFF_A400_0000), (24, START)];

/// A random instruction. It writes to registers 5 to 12.
pub fn instruction(random: &mut Random) -> u32 {
    let to = 5 + random.below(8) as u32;
    let from = random.one(&[0, 5, 6, 7, 8, 9, 10, 11, 12, 1]);
    let other = 5 + random.below(8) as u32;
    let offset = random.below(64) as i32;
    let base = random.one(&[1, 1, 1, 1, 2, 2, 3, 3, 3, 24]);
    match random.below(40) {
        0..=7 => {
            let opcode = random.one(&[9, 9, 10, 11, 12, 13, 14, 15, 0x19, 8]);
            imm(opcode, from, to, random.next() as i32)
        }
        8..=13 => {
            let function = random.one(&[
                0, 2, 3, 4, 6, 7, 0x21, 0x23, 0x24, 0x25, 0x27, 0x2A, 0x2B, 0x2D, 0x2F, 0x3C, 0x3F,
                0x10, 0x12, 0x20,
            ]);
            special(function, from, other, to, offset as u32 & 31)
        }
        14 | 15 => special(0x18 + random.below(8) as u32, from, other, 0, 0),
        // Loads, with sizes that fit the offset but for a few.
        16..=20 => {
            let (opcode, mask) = random.one(&[
                (0x20, 0),
                (0x21, 1),
                (0x23, 3),
                (0x23, 3),
                (0x24, 0),
                (0x25, 1),
                (0x27, 3),
                (0x37, 7),
                (0x22, 0),
                (0x26, 0),
                (0x1A, 0),
                (0x30, 3),
            ]);
            let mask = if random.below(50) == 0 { 0 } else { mask };
            let far = random.one(&[0, 0, 0, 0x1000, 0x2000, 0x3000]);
            imm(opcode, base, to, offset & !mask | far)
        }
        21..=25 => {
            let (opcode, mask) = random.one(&[
                (0x28, 0),
                (0x29, 1),
                (0x2B, 3),
                (0x2B, 3),
                (0x3F, 7),
                (0x2A, 0),
                (0x2E, 0),
                (0x2D, 0),
                (0x38, 3),
            ]);
            let far = random.one(&[0, 0, 0, 0x1000, 0x2000, 0x3000]);
            // Not to the program: it may only change there rarely.
            let base = if base == 24 && random.below(20) != 0 { 1 } else { base };
            imm(opcode, base, other, offset & !mask | far)
        }
        26 | 27 => sw(other, offset & !3, 4),
        // Branches.
        28..=31 => {
            let to = random.below(12) as i32 - 4;
            match random.below(6) {
                0 => beq(from, other, to),
                1 => bne(from, other, to),
                2 => beql(from, other, to),
                3 => imm(0x17, from, 0, to),
                4 => regimm(random.one(&[0, 1, 2, 3, 0x11, 0x12]), from, to),
                _ => cop(1, 8, random.below(4) as u32, 0) | to as u32 & 0xFFFF,
            }
        }
        // Floating point.
        32..=34 => {
            let [fs, ft, fd] = [(); 3].map(|()| 2 * random.below(4) as u32);
            let format = random.one(&[16, 17, 17, 20, 21]);
            let function = random.one(&[0, 1, 2, 3, 4, 5, 6, 7, 13, 32, 33, 36, 37, 50, 60]);
            match random.below(8) {
                0 => cop(1, random.one(&[0, 1, 4, 5]), other, fs),
                1 => imm(random.one(&[0x35, 0x3D]), base, fs, offset & !7),
                _ => float(format, function, fs, ft, fd),
            }
        }
        35 => {
            let operation = random.one(&[0, 16, 20, 1, 5, 9, 13, 17, 21, 25, 4, 8, 24]);
            cache(operation, offset | random.one(&[0, 0x1000]), random.one(&[1, 1, 1, 3, 24]))
        }
        36 => mfc0(to, random.one(&[0, 1, 8, 9, 12, 13, 14, 17, 28])),
        // COMPARE, WIRED, INDEX, ENTRY_HI, ENTRY_LO0, COUNT, TAG_LO, WATCH_LO and EPC.
        37 => mtc0(from, random.one(&[11, 11, 11, 6, 0, 10, 2, 9, 28, 14])),
        38 => random.one(&[
            TLBP,
            TLBR,
            TLBWI,
            TLBWR,
            SYSCALL,
            BREAK,
            special(0x34, from, other, 0, 0),
        ]),
        _ => NOP,
    }
}

/// How long the program is.
pub const LENGTH: usize = 160;

/// A random program. All exceptions go to one that chooses, by Count, where to go on.
pub fn start(random: &mut Random) -> (Vr4300, Console) {
    let words: Vec<u32> = (0..LENGTH).map(|_| instruction(random)).collect();
    start_with(random, words)
}

/// The same with this program, which goes on at its start after its end.
pub fn start_with(random: &mut Random, mut words: Vec<u32>) -> (Vr4300, Console) {
    words.extend([2 << 26 | PROGRAM >> 2, NOP, NOP]);
    let mut rig = Rig::new(&words);
    let handler = [
        mfc0(26, register::COUNT),
        imm(0x0C, 26, 26, 0x1FC),
        ori(27, 0, PROGRAM as i32),
        lui(25, 0x8000),
        addu(27, 27, 25),
        addu(26, 26, 27),
        // The device takes this as "no pins" and "nothing is raised".
        ori(27, 0, 0x8006),
        sw(27, 0, 4),
        ori(27, 0, 0),
        sw(27, 0, 4),
        mtc0(0, register::WATCH_LO),
        mtc0(26, register::EPC),
        // This ends the timer's interrupt and starts it again.
        mfc0(26, register::COUNT),
        NOP,
        addiu(26, 26, 300),
        mtc0(26, register::COMPARE),
        NOP,
        ERET,
    ];
    for vector in [0, 0x80, 0x180] {
        rig.bus.set_words(vector, &handler);
    }
    for at in 0..0x400 {
        rig.bus.set_word(0x4000 + 4 * at, random.next() as u32);
    }
    let low = 0x4000 >> 6 | 0x1F;
    rig.cpu.tlb.write(0, 0, 0x4000, [low, low + 0x40]);
    rig.cpu.tlb.write(1, 0, 0x6000, [low | 1, (low + 0x40) | 1]);
    let mut rig = rig.with(&BASES);
    for number in 5..13 {
        rig.cpu.set_register(number, random.next() >> random.below(64));
    }
    for number in 0..8 {
        rig.cpu.set_float(number, f64::from(number as u32).to_bits());
    }
    // With and without FR, and KX.
    let more = random.one(&[0, 1 << 26]) | random.one(&[0, 0x80]);
    rig.cpu.set_system(register::STATUS, STATUS | 0xFF01 | more);
    // In some, a line of data or of the program cannot be read, or a read of data has no answer.
    let line = 0x4000 + 16 * random.below(4) as u32 + 0x1000 * random.below(2) as u32;
    match random.below(16) {
        0 | 1 => rig.bus.bad = line,
        2 => rig.bus.bad = PROGRAM + 0x140,
        3 => rig.bus.dead = line,
        _ => {}
    }
    // Half of the programs run in mapped memory, so that they use the micro-TLB.
    if random.below(2) == 0 {
        let low = PROGRAM >> 6 | 0x1F;
        rig.cpu.tlb.write(2, 0, 0x1_0000, [low - 0x40, low]);
        rig.cpu.set_pc(0x1_1000);
    }
    if random.below(2) == 0 {
        rig.cpu.code.tags = [0; 512];
    }
    let events = vec![(200 + random.below(300), Event::Pins(1)), (50, Event::Nothing)];
    let mut console = Console { bus: rig.bus, events, raised: 0, mask: 0, earlier: 0, changed: 0 };
    console.bus.waits = [(); 5].map(|()| random.below(40) as u32);
    console.update();
    (rig.cpu, console)
}

/// What can be done at each cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// As few cuts as there can be.
    Whole,
    /// A cut after each cycle that can be told apart, so that no more than one instruction runs.
    One,
    /// Random cuts.
    Random,
    /// Random cuts, with a state that is saved and loaded by a new processor.
    Saved,
}

/// What happened at the cuts.
#[derive(Debug, Default)]
pub struct Seen {
    pub cuts: usize,
    pub in_data: usize,
    pub in_fetch: usize,
    pub in_ex: usize,
    pub with_writes: usize,
    pub late_writes: usize,
}

/// Runs both to a time.
pub fn drive(
    state: &mut (Vr4300, Console),
    end: u64,
    how: How,
    random: &mut Random,
    seen: &mut Seen,
) {
    drive_with(state, end, how, random, seen, |cpu, console, until| cpu.run(console, until));
}

/// The same, with a way to run the processor of its own, which has to do what [`Vr4300::run`] does.
pub fn drive_with(
    (cpu, console): &mut (Vr4300, Console),
    end: u64,
    how: How,
    random: &mut Random,
    seen: &mut Seen,
    mut run: impl FnMut(&mut Vr4300, &mut Console, u64),
) {
    let mut clock = 0;
    while clock < end {
        let until = match how {
            How::Whole => end,
            How::One => (clock + 1).max(cpu.now() + 1),
            How::Random | How::Saved => clock + 1 + random.below(120),
        };
        let until = until.min(end);
        let calls = console.bus.calls.len();
        run(cpu, console, until);
        // What is due at the stop has not been done, and nothing at or after it was used.
        let stop = until.min(console.bus.stop);
        assert!(console.bus.calls[calls..].iter().all(|call| call.0 < until));
        assert!(cpu.now() >= stop);
        let answer = u64::from(*console.bus.waits.iter().max().unwrap()).max(34) + 4;
        assert!(cpu.now() - stop <= BEHIND.max(answer + AFTER_ANSWER), "{}", cpu.now() - stop);
        assert!(cpu.buffer.due() >= stop, "a write was not made");
        seen.cuts += 1;
        seen.in_data += usize::from(cpu.pipe.stage == Stage::Data);
        seen.in_fetch += usize::from(cpu.pipe.stage == Stage::Fetch && cpu.pipe.is_waiting);
        seen.in_ex += usize::from(cpu.pipe.stage == Stage::Start && cpu.pipe.waited > 60);
        seen.with_writes += usize::from(cpu.buffer.count != 0);
        seen.late_writes += usize::from(cpu.buffer.due() < cpu.now());
        clock = stop;
        if console.bus.stop == stop && stop < end {
            console.act(stop);
        }
        if how == How::Saved {
            let careful = cpu.scratch.careful;
            let mut io = StateIo::save();
            cpu.state(&mut io);
            let mut io = StateIo::load(io.into_bytes());
            let mut loaded = Vr4300::new();
            loaded.set_careful(careful);
            loaded.state(&mut io);
            assert_eq!(io.failed(), None);
            assert_eq!(loaded, *cpu);
            *cpu = loaded;
        }
    }
}
