//! Random programs with a random console: however a run is cut, also with a state saved and loaded at each cut, and
//! with or without the shortcuts, everything is the same. And what is in a state.

use forge_state::{StateIo, Stateful};

use super::asm::*;
use super::rig::*;
use crate::processor::{Stage, Vr4300};
use crate::{AFTER_ANSWER, BEHIND, Bus, NO_ANSWER, Size, register};

/// What the console does at some time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// Changes the pins.
    Pins(u8),
    /// Changes a word of memory.
    Memory(u32, u32),
    /// Nothing, but the processor has to stop.
    Nothing,
}

/// Where the console's device is. A write there changes the pins at once, or makes an event.
const DEVICE: u32 = 0x0400_0000;

/// A bus whose device makes events.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Console {
    bus: TestBus,
    events: Vec<(u64, Event)>,
    /// How many writes made the stop earlier, or changed the pins.
    earlier: usize,
    changed: usize,
}

impl Console {
    fn update(&mut self) {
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
            _ => self.bus.pins = 0,
        }
        self.events.truncate(6);
        self.update();
        self.earlier += usize::from(self.bus.stop < before);
    }

    /// Does what is due at a time, when nothing is before it.
    fn act(&mut self, time: u64) {
        let due: Vec<_> = self.events.extract_if(.., |event| event.0 == time).collect();
        for (_, event) in due {
            match event {
                Event::Pins(pins) => self.bus.pins = pins,
                Event::Memory(address, value) => self.bus.set_word(address, value),
                Event::Nothing => {}
            }
        }
        self.update();
    }
}

impl Bus for Console {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        let (value, wait) = self.bus.read(at, address, size);
        // It depends on the time, so that a difference there is seen.
        (value, if wait == NO_ANSWER { wait } else { wait + (at % 5) as u32 })
    }

    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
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
        self.bus.interrupts()
    }

    fn failed(&mut self) -> bool {
        self.bus.failed()
    }
}

/// Registers 1 to 4 and 24 have addresses, and only these are bases, but for a few times: cached, uncached, mapped, the device, and the program.
const BASES: [(usize, u64); 5] =
    [(1, DATA), (2, UNCACHED), (3, 0x4000), (4, 0xFFFF_FFFF_A400_0000), (24, START)];

/// A random instruction. It writes to registers 5 to 12.
fn instruction(random: &mut Random) -> u32 {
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
const LENGTH: usize = 160;

/// A random program. All exceptions go to one that chooses, by Count, where to go on.
fn start(random: &mut Random) -> (Vr4300, Console) {
    let words: Vec<u32> = (0..LENGTH).map(|_| instruction(random)).collect();
    start_with(random, words)
}

/// The same with this program, which goes on at its start after its end.
fn start_with(random: &mut Random, mut words: Vec<u32>) -> (Vr4300, Console) {
    words.extend([2 << 26 | PROGRAM >> 2, NOP, NOP]);
    let mut rig = Rig::new(&words);
    let handler = [
        mfc0(26, register::COUNT),
        imm(0x0C, 26, 26, 0x1FC),
        ori(27, 0, PROGRAM as i32),
        lui(25, 0x8000),
        addu(27, 27, 25),
        addu(26, 26, 27),
        // The device takes this as "no pins".
        ori(27, 0, 6),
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
    let mut console = Console { bus: rig.bus, events, earlier: 0, changed: 0 };
    console.bus.waits = [(); 5].map(|()| random.below(40) as u32);
    console.update();
    (rig.cpu, console)
}

/// What can be done at each cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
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
struct Seen {
    cuts: usize,
    in_data: usize,
    in_fetch: usize,
    in_ex: usize,
    with_writes: usize,
    late_writes: usize,
}

/// Runs both to a time.
fn drive(
    (cpu, console): &mut (Vr4300, Console),
    end: u64,
    how: How,
    random: &mut Random,
    seen: &mut Seen,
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
        cpu.run(console, until);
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

#[test]
fn a_run_is_the_same_however_it_is_cut() {
    let mut random = Random(0x0DDB_1A5E_5BAD_5EED);
    let mut seen = Seen::default();
    let mut codes = [0usize; 32];
    let (mut earlier, mut changed, mut instructions, mut stopped, mut asked) = (0, 0, 0, 0, 0);
    for program in 0..250 {
        let begin = start(&mut random);
        let end = 3000 + random.below(3000);
        let mut whole = begin.clone();
        drive(&mut whole, end, How::Whole, &mut random, &mut Seen::default());
        for how in [How::One, How::Random, How::Random, How::Saved] {
            for careful in [false, true] {
                let mut other = begin.clone();
                other.0.set_careful(careful);
                drive(&mut other, end, how, &mut random, &mut seen);
                let name = format!("program {program}, {how:?}, {careful}");
                let (calls, expected) = (&other.1.bus.calls, &whole.1.bus.calls);
                if let Some(at) = (0..calls.len().max(expected.len()))
                    .find(|&at| calls.get(at) != expected.get(at))
                {
                    panic!("{name}: {:?}, not {:?} (call {at})", calls.get(at), expected.get(at));
                }
                assert!(other.1 == whole.1, "{name}: the console differs");
                assert_eq!(other.0.registers, whole.0.registers, "{name}");
                assert_eq!(other.0.pipe, whole.0.pipe, "{name}");
                assert_eq!(other.0.cop0, whole.0.cop0, "{name}");
                assert!(other.0 == whole.0, "{name}: something else differs");
            }
        }
        codes[whole.0.system(register::CAUSE) as usize >> 2 & 31] += 1;
        earlier += whole.1.earlier;
        changed += whole.1.changed;
        instructions += whole.0.instructions;
        stopped += usize::from(whole.0.is_stopped());
        asked += whole.1.bus.asked;
    }
    // All of what is to be tested came up often enough.
    println!(
        "{seen:?}, codes {codes:?}, {earlier} earlier stops, {changed} changes of pins, {instructions} instructions, {asked} reads, {stopped} without an answer"
    );
    assert!(seen.in_data > 1000 && seen.in_fetch > 1000 && seen.in_ex > 100, "{seen:?}");
    assert!(seen.with_writes > 1000 && seen.late_writes > 100, "{seen:?}");
    assert!(earlier > 500 && changed > 500, "{earlier} {changed}");
    assert!(codes.iter().filter(|&&count| count > 0).count() >= 6, "{codes:?}");
    assert!(instructions > 100_000 && stopped > 5, "{instructions} {stopped}");
}

#[test]
fn a_write_at_the_stop_comes_after_what_is_due_then() {
    // The write is due at 5 cycles after the store or a little more, and the next instructions go on.
    let program = [sw(3, 0, 2), special(0x1E, 3, 4, 0, 0), NOP, NOP];
    let mut rig = Rig::new(&program).with(&[(2, UNCACHED), (3, 5), (4, 7)]);
    let begin = rig.run_words(0);
    let due = crate::timing::write(begin);
    // Up to its own time, it is not made, although the processor's time is far past it.
    let mut at = rig.clone();
    at.cpu.run(&mut at.bus, due);
    assert!(at.cpu.now() > due && at.calls().is_empty());
    assert_eq!((at.cpu.buffer.count, at.cpu.buffer.due()), (1, due));
    // It is made in the next run, at its time, and before anything else.
    at.bus.set_word(0x4000, 99);
    at.cpu.run(&mut at.bus, due + 1);
    assert_eq!(at.bus.calls, [(due, Call::Write(0x4000, Size::Word, 5))]);
    assert_eq!(at.bus.word(0x4000), 5);
    // One cycle later, it is made at the next boundary. That is the same, but for what was done in between.
    rig.cpu.run(&mut rig.bus, due + 1);
    assert_eq!((&rig.cpu, &rig.bus.calls), (&at.cpu, &at.bus.calls));
}

#[test]
fn pins_that_a_write_changes_are_seen_at_the_next_boundary() {
    let program = [sw(3, 0, 4), NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP];
    let rig = Rig::new(&program).with(&[(3, 1 << 3), (4, 0xFFFF_FFFF_A400_0000)]);
    let mut rig = rig.with_system(register::STATUS, STATUS | 0xFF01);
    let begin = rig.run_words(0);
    let due = crate::timing::write(begin);
    let mut console = Console { bus: rig.bus, events: vec![], earlier: 0, changed: 0 };
    rig.cpu.run(&mut console, due + 2);
    // The instruction that begins at that time is not run.
    assert_eq!(rig.cpu.system(register::EPC), START + 4 * (due - begin));
}

#[test]
fn a_write_can_bring_the_stop_to_a_time_that_has_passed() {
    // The event is due 2 cycles after the write, while DDIV is in EX.
    let value = 5 | 2 << 8;
    let ddiv = special(0x1E, 3, 4, 0, 0);
    let mut rig = Rig::new(&[sw(5, 0, 6), NOP, ddiv, NOP, NOP]);
    rig = rig.with(&[(3, 5), (4, 7), (5, value), (6, 0xFFFF_FFFF_A400_0000)]);
    let begin = rig.run_words(0);
    let due = crate::timing::write(begin);
    let mut console = Console { bus: rig.bus, events: vec![], earlier: 0, changed: 0 };
    rig.cpu.run(&mut console, u64::MAX);
    assert_eq!(console.bus.stop, due + 2);
    // It stopped at the end of EX, before DDIV has done anything.
    assert_eq!((rig.cpu.now(), rig.cpu.pc()), (begin + 2 + 68, START + 8));
    assert_eq!(rig.cpu.hi_lo(), (0, 0));
    console.act(due + 2);
    rig.cpu.run(&mut console, begin + 2 + 69);
    assert_eq!((rig.cpu.now(), rig.cpu.hi_lo()), (begin + 2 + 69, (5, 0)));
}

/// A bus whose stop is too early after a write.
struct Faulty(TestBus);

impl Bus for Faulty {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        self.0.read(at, address, size)
    }
    fn write(&mut self, at: u64, _: u32, _: Size, _: u64) -> u32 {
        self.0.stop = at - 1;
        10
    }
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        self.0.write_masked(at, address, value, mask)
    }
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        self.0.read_line(at, address, line)
    }
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        self.0.write_line(at, address, line)
    }
    fn stop_at(&self) -> u64 {
        self.0.stop
    }
    fn interrupts(&self) -> u8 {
        0
    }
    fn failed(&mut self) -> bool {
        self.0.failed()
    }
}

#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "the stop is before the access"))]
fn a_stop_before_the_access_that_set_it_is_a_fault_of_the_bus() {
    let mut rig = Rig::new(&[sw(3, 0, 2), NOP, NOP, NOP]).with(&[(2, UNCACHED)]);
    let due = crate::timing::write(rig.run_words(0));
    let mut bus = Faulty(rig.bus);
    rig.cpu.run(&mut bus, u64::MAX);
    // Without the check, the write's own time counts.
    assert_eq!((rig.cpu.now(), rig.cpu.stop(&bus)), (due, due));
}

#[test]
fn a_damaged_state_is_refused_or_can_be_run() {
    let mut random = Random(0x5EED_0FD0_0DAD_1234);
    let (mut cpu, mut console) = start(&mut random);
    cpu.run(&mut console, 3000);
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let bytes = io.into_bytes();
    // Everything but the caches, which are at the end, and can have any content.
    let before_caches = bytes.len() - 4 * (2048 + 512 + 4096 + 512);
    let mut refused = 0;
    for _ in 0..4000 {
        let mut bytes = bytes.clone();
        for _ in 0..1 + random.below(3) {
            let at = 16 + random.below(before_caches as u64 - 16) as usize;
            bytes[at] = random.one(&[0, 0xFF, 0x80, random.0 as u8]);
        }
        let mut io = StateIo::load(bytes);
        let mut loaded = cpu.clone();
        loaded.state(&mut io);
        if io.failed().is_some() {
            refused += 1;
            continue;
        }
        let mut console = console.clone();
        console.bus.calls.clear();
        console.bus.stop = u64::MAX;
        console.events.clear();
        let now = loaded.now();
        loaded.run(&mut console, now + 300);
    }
    assert!((50..3900).contains(&refused), "{refused} were refused");
}

/// When this fails, what is in a state changed: give its section a new version, and still read
/// the one before.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Vr4300::new().state(&mut io);
    assert_eq!(io.shape_hash(), 4711548035400859161, "{} bytes of shape", io.shape().len());
}

/// A loop that waits, or one that looks like one and is not. Each ends with an interrupt, or by itself.
fn wait_loop(random: &mut Random) -> Vec<u32> {
    let (a, b) = (5 + random.below(8) as u32, 5 + random.below(8) as u32);
    let offset = random.below(16) as i32 * 4;
    match random.below(9) {
        // Until an interrupt: idle, and waiting for a cached word or a register that the loop does not change.
        0 | 1 => vec![beq(0, 0, -1), NOP],
        2 => vec![lw(a, offset, 1), NOP, beq(a, a, -3), NOP],
        3 => vec![addu(a, b, 0), bne(a, 0, -2), random.one(&[NOP, addu(b, a, 0)])],
        // A store in it, also of the same value.
        4 => vec![lw(a, offset, 1), sw(a, offset, 1), beq(0, 0, -3), NOP],
        // A word that the console changes, without the cache.
        5 => vec![lw(a, offset & 0xFC0, 2), NOP, beq(a, a, -3), NOP],
        // Count and Random, which change with time.
        6 => vec![mfc0(a, register::COUNT), NOP, special(0x2B, a, 0, b, 0), beq(0, 0, -4), NOP],
        7 => vec![mfc0(a, register::RANDOM), NOP, bne(a, 0, -3), NOP],
        // One that counts down, which is no wait.
        _ => vec![ori(a, 0, 40), addiu(a, a, -1), bne(a, 0, -2), NOP],
    }
}

#[test]
fn waits_that_are_passed_leave_everything_as_each_step_would() {
    let mut random = Random(0x5EED_0FA1_1009);
    let (mut passed, mut run) = (0, 0);
    for program in 0..120 {
        let mut words = Vec::new();
        while words.len() < LENGTH {
            words.extend((0..random.below(12)).map(|_| instruction(&mut random)));
            words.extend(wait_loop(&mut random));
        }
        let begin = start_with(&mut random, words);
        let end = 4000 + random.below(4000);
        let mut exact = begin.clone();
        exact.0.pass_waits(false);
        drive(&mut exact, end, How::Whole, &mut random, &mut Seen::default());
        assert_eq!(exact.0.wait_counts().rounds_passed, 0);
        for how in [How::Whole, How::Random, How::Saved] {
            let mut other = begin.clone();
            drive(&mut other, end, how, &mut random, &mut Seen::default());
            let name = format!("program {program}, {how:?}");
            assert_eq!(other.1.bus.calls, exact.1.bus.calls, "{name}");
            assert!(other.1 == exact.1, "{name}: the console differs");
            assert_eq!(other.0.registers, exact.0.registers, "{name}");
            assert_eq!(other.0.pipe, exact.0.pipe, "{name}");
            assert_eq!(other.0.cop0, exact.0.cop0, "{name}");
            assert_eq!(other.0.now(), exact.0.now(), "{name}");
            assert!(other.0 == exact.0, "{name}: something else differs");
            let counts = other.0.wait_counts();
            (passed, run) = (passed + counts.cycles_passed, run + counts.cycles_run);
        }
    }
    println!("{passed} cycles passed in waits, {run} run");
    assert!(passed > 100_000 && run > 1000, "{passed} {run}");
}
