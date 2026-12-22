//! Random programs with a random console: however a run is cut, also with a state saved and loaded at each cut, and
//! with or without the shortcuts, everything is the same. And what is in a state.

use forge_state::{StateIo, Stateful};

use super::asm::*;
use super::programs::*;
use super::rig::*;
use crate::processor::Vr4300;
use crate::{Bus, Size, register};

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
    let mut console =
        Console { bus: rig.bus, events: vec![], raised: 0, mask: 0, earlier: 0, changed: 0 };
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
    let mut console =
        Console { bus: rig.bus, events: vec![], raised: 0, mask: 0, earlier: 0, changed: 0 };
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

/// A loop in which something moves by the same step in each round, or nearly so, and one that uses the mask of interrupts.
fn moving_loop(random: &mut Random) -> Vec<u32> {
    let (a, b, c) = (5 + random.below(3) as u32, 8 + random.below(2) as u32, 10);
    let offset = random.below(16) as i32 * 8;
    let step = random.one(&[1, -1, 3, 8, -20, 0x40]);
    let far = random.one(&[40, 300, 900, 0x7FFF]);
    match random.below(16) {
        // Counters in a register, in the cache, of 32 and 64 bits, and up to a number
        0 => vec![beq(0, 0, -1), addiu(a, a, step)],
        1 => vec![lw(a, offset, 1), addiu(a, a, step), sw(a, offset, 1), beq(0, 0, -4), NOP],
        2 => vec![ld(a, offset, 1), imm(0x19, a, a, step), sd(a, offset, 1), beq(0, 0, -4), NOP],
        3 => vec![ori(a, 0, far), addiu(a, a, -1), bne(a, 0, -2), addiu(b, b, step)],
        4 => vec![ori(a, 0, 0), addiu(a, a, 1), imm(0x0A, a, b, far), bne(b, 0, -3), NOP],
        // Until a time
        5 => vec![
            mfc0(a, register::COUNT),
            NOP,
            mfc0(b, register::COUNT),
            NOP,
            special(0x23, b, a, b, 0),
            imm(0x0B, b, c, far),
            bne(c, 0, -5),
            random.one(&[NOP, addiu(12, 12, 1)]),
        ],
        6 => vec![
            mfc0(a, register::COUNT),
            addiu(a, a, far),
            mfc0(b, register::COUNT),
            special(0x2B, b, a, c, 0),
            bne(c, 0, -3),
            NOP,
        ],
        // What is made of a value that moves: masks, shifts, products and other sums
        7 => vec![
            addiu(a, a, step),
            special(random.one(&[0, 2, 3, 0x38, 0x3A, 0x3C, 0x3F]), 0, a, b, 1 + offset as u32 / 8),
            imm(random.one(&[0x0C, 0x0D, 0x0E]), a, c, random.one(&[0xFF, 0x700, 0x8000, 0])),
            beq(0, 0, -4),
            NOP,
        ],
        8 => vec![
            addiu(a, a, step),
            ori(b, 0, 7),
            special(random.one(&[0x18, 0x19, 0x1C, 0x1D]), a, b, 0, 0),
            special(0x12, 0, 0, c, 0),
            beq(0, 0, -5),
            NOP,
        ],
        9 => vec![
            addiu(a, a, step),
            special(random.one(&[0x24, 0x25, 0x26, 0x27, 0x2A, 0x2B, 0x2F, 0x21]), a, b, c, 0),
            random.one(&[NOP, sw(c, offset, 1), sd(c, offset, 1), imm(0x28, 1, c, offset)]),
            random.one(&[bne(b, 11, -4), beq(0, 0, -4), regimm(1, b, -4)]),
            NOP,
        ],
        // Addresses that move, or a value that goes to CP1 or to a device
        10 => vec![
            addiu(a, a, 1),
            lw(b, 0, 1),
            sw(a, offset, random.one(&[1, 2])),
            beq(0, 0, -4),
            NOP,
        ],
        11 => vec![addiu(a, a, 1), cop(1, 4, a, 2), beq(0, 0, -3), NOP],
        // The mask of interrupts off and on again, as in an idle loop
        12 | 13 => {
            let ones = random.one(&[0x01, 0x0F, 0xF0]);
            let mut words = vec![
                ori(a, 0, ones),
                lw(b, 0x1000, 4),
                sw(0, 0x1000, 4),
                random.one(&[NOP, addiu(c, c, 1)]),
                sw(a, 0x1000, 4),
            ];
            // The last write has to be done before the branch
            words.extend((0..8 + random.below(20)).map(|_| {
                random.one(&[
                    NOP,
                    lw(12, offset, 1),
                    addiu(11, 11, step),
                    sw(11, offset, 1),
                    mfc0(12, register::CAUSE),
                ])
            }));
            // It ends with an interrupt, or when Cause has the mask's pin
            words.extend([mfc0(12, register::CAUSE), NOP, imm(0x0C, 12, 12, 0x800)]);
            words.extend([beq(12, 0, -1 - words.len() as i32), NOP]);
            words
        }
        // Status
        14 => vec![
            mfc0(a, register::STATUS),
            mtc0(a, register::STATUS),
            NOP,
            addiu(b, b, random.one(&[0, 1])),
            beq(0, 0, -5),
            NOP,
        ],
        // Several values that take each other's place
        _ => vec![
            addu(b, a, 0),
            addiu(a, a, step),
            special(0x2B, b, c, 12, 0),
            beq(0, 0, -4),
            special(0x21, b, a, 11, 0),
        ],
    }
}

#[test]
fn loops_that_count_or_mask_interrupts_are_passed_as_each_step_would() {
    let mut random = Random(0x5EED_0FA1_2024);
    let (mut moving, mut with_bus, mut failed) = (0, 0, 0);
    for program in 0..400 {
        let mut words = Vec::new();
        while words.len() < LENGTH {
            words.extend((0..random.below(8)).map(|_| instruction(&mut random)));
            words.extend(moving_loop(&mut random));
        }
        let mut begin = start_with(&mut random, words);
        // Some that begin near the end of what a number can have
        for number in 5..8 {
            if random.below(3) == 0 {
                let near = 0x7FFF_FFFF - random.below(3000);
                begin.0.set_register(number, random.one(&[near, near << 32, 0]));
            }
        }
        if random.below(3) == 0 {
            begin.0.set_system(register::COUNT, 0x7FFF_FFFF - random.below(3000));
        }
        // Without interrupts, their pins are only seen in Cause
        if random.below(3) == 0 {
            begin.0.set_system(register::STATUS, begin.0.system(register::STATUS) & !1);
        }
        let end = 6000 + random.below(4000);
        let mut exact = begin.clone();
        exact.0.pass_waits(false);
        drive(&mut exact, end, How::Whole, &mut random, &mut Seen::default());
        assert_eq!(exact.0.wait_counts().rounds_passed, 0);
        for how in [How::Whole, How::Random, How::Saved] {
            let mut other = begin.clone();
            drive(&mut other, end, how, &mut random, &mut Seen::default());
            let name = format!("program {program}, {how:?}");
            // An access that a loop repeats is not made in the rounds that are passed
            let others = |console: &Console| -> Vec<_> {
                let is_mask = |call: &Call| {
                    matches!(call, Call::Read(MASK, Size::Word) | Call::Write(MASK, Size::Word, _))
                };
                console.bus.calls.iter().filter(|(_, call)| !is_mask(call)).copied().collect()
            };
            assert_eq!(others(&other.1), others(&exact.1), "{name}");
            assert_eq!(other.0.registers, exact.0.registers, "{name}");
            assert_eq!(other.0.pipe, exact.0.pipe, "{name}");
            assert_eq!(other.0.buffer, exact.0.buffer, "{name}");
            assert_eq!(other.0.cop0, exact.0.cop0, "{name}");
            assert_eq!(other.0.now(), exact.0.now(), "{name}");
            assert!(other.0 == exact.0, "{name}: something else differs");
            other.1.bus.calls.clear();
            let mut console = exact.1.clone();
            console.bus.calls.clear();
            (other.1.bus.asked, console.bus.asked) = (0, 0);
            assert!(other.1 == console, "{name}: the console differs");
            let counts = other.0.wait_counts();
            moving += counts.cycles_moving;
            with_bus += counts.cycles_with_bus;
            failed += counts.followed - counts.moving;
        }
    }
    println!(
        "{moving} cycles passed while something moved, {with_bus} with the mask, {failed} rounds were no wait"
    );
    assert!(moving > 300_000 && with_bus > 100_000 && failed > 200, "{moving} {with_bus} {failed}");
}

#[test]
fn an_idle_loop_that_goes_through_exceptions_and_the_mask_is_passed_exactly() {
    let mut random = Random(0x5EED_0FA1_2025);
    let mut passed = 0;
    for program in 0..500 {
        let counts = random.below(2) == 0;
        let mut words = vec![
            lw(8, 0x1000, 4),
            sw(0, 0x1000, 4),
            mfc0(9, register::STATUS),
            sw(8, 0x1000, 4),
            SYSCALL,
            if counts { addiu(10, 10, 3) } else { NOP },
        ];
        words.extend((0..10 + random.below(12)).map(|_| NOP));
        // It ends with an interrupt, or without interrupts when Cause has the mask's pin
        let polls = random.below(2) == 0;
        let ends = [mfc0(12, register::CAUSE), NOP, imm(0x0C, 12, 12, 0x800)];
        words.extend(if polls { ends } else { [ori(12, 0, 0), NOP, NOP] });
        words.extend([beq(12, 0, -1 - words.len() as i32), NOP]);
        words.extend([beq(0, 0, -1), addiu(11, 11, 1)]);
        let mut begin = start_with(&mut random, words);
        // It goes on after the instruction
        let handler = [
            mfc0(26, register::EPC),
            NOP,
            addiu(26, 26, 4),
            mtc0(26, register::EPC),
            NOP,
            NOP,
            NOP,
            ERET,
        ];
        begin.1.bus.set_words(0x180, &handler);
        begin.1.mask = 0x0F;
        if polls {
            begin.0.set_system(register::STATUS, begin.0.system(register::STATUS) & !1);
        }
        // Something that the mask lets through, and something that it does not, come and go
        begin.1.events = (0..6)
            .map(|_| {
                let raised = random.one(&[0, 0x10, 0x20, 0x41]);
                (1500 + random.below(9000), Event::Raised(raised))
            })
            .chain([(10_500, Event::Raised(0))])
            .collect();
        begin.1.update();
        let mut exact = begin.clone();
        exact.0.pass_waits(false);
        drive(&mut exact, 14_000, How::Whole, &mut random, &mut Seen::default());
        for how in [How::Whole, How::Random, How::Saved] {
            let mut other = begin.clone();
            drive(&mut other, 14_000, how, &mut random, &mut Seen::default());
            assert!(other.0 == exact.0, "program {program}, {how:?}: the processor differs");
            assert_eq!(other.1.mask, exact.1.mask, "program {program}, {how:?}");
            passed += other.0.wait_counts().cycles_with_bus;
        }
    }
    println!("{passed} cycles passed");
    assert!(passed > 100_000, "{passed}");
}

/// A loop that waits while it draws random numbers, or does other calculations whose results are no steps.
fn drawing_loop(random: &mut Random) -> Vec<u32> {
    let offset = random.below(16) as i32 * 4;
    let in_memory = random.below(2) == 0;
    let mut words = Vec::new();
    if in_memory {
        words.push(lw(5, offset, 1));
    }
    for _ in 0..1 + random.below(6) {
        let mut one = || 5 + random.below(4) as u32;
        let (a, b, to) = (one(), one(), one());
        let number = random.one(&[1, 5, -3, 0x41C6, 0x7FFF, 0xFF]);
        let bits = 1 + random.below(31) as i32;
        words.extend(match random.below(9) {
            0..=2 => {
                let product = special(random.below(8) as u32 + 0x18, a, b, 0, 0);
                vec![product, special(random.one(&[0x10, 0x12]), 0, 0, to, 0), NOP, NOP]
            }
            3 => vec![imm(random.one(&[0x09, 0x19]), a, to, number)],
            4 => vec![imm(random.below(5) as u32 + 0x0A, a, to, number)],
            5 => {
                let function = random.one(&[0, 2, 3, 0x38, 0x3A, 0x3B, 0x3C, 0x3E, 0x3F]);
                vec![special(function, 0, b, to, bits as u32)]
            }
            6 => vec![special(random.one(&[4, 6, 7, 0x14, 0x16, 0x17]), a, b, to, 0)],
            7 => vec![mfc0(to, register::COUNT), NOP],
            _ => {
                let all = [0x21, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2A, 0x2B, 0x2D, 0x2F];
                vec![special(random.one(&all), a, b, to, 0)]
            }
        });
    }
    if in_memory {
        words.push(random.one(&[sw(5, offset, 1), sw(6, offset, 1), sd(5, offset & !7, 1)]));
    }
    // Until an interrupt, or until something that it draws or that moves has a value
    let end = random.one(&[0, 0, 0, 6, 9]);
    words.extend([addiu(9, 9, -1), beq(end, 0, -2 - words.len() as i32), NOP]);
    words
}

/// A loop that waits for a time in seconds, or in another unit, and what it compares with. It can begin at each of its instructions.
fn floating_loop(random: &mut Random, count: u64, constants: &mut [f64; 3]) -> Vec<u32> {
    let wide = random.below(2) == 0;
    let format = if wide { 17 } else { 16 };
    let from_long = random.below(2) == 0;
    // f2 has the scale, f4 the end, and f8 a time that is taken away first
    let scale = random.one(&[1.0 / 46_875.0, 3.7, 46.875, -0.3, 1000.0, 2.0, 0.0, 1e30]);
    let function = random.below(4) as u32;
    let time = (count + random.below(4000)) as f64;
    let end = match function {
        0 => time + scale,
        1 => time - scale,
        2 => time * scale,
        _ => time / scale,
    };
    // How far it is from a time in the wait goes through 0
    let is_apart = random.below(3) == 0;
    let far = random.one(&[30.0, 700.0, 1e9]);
    *constants = if is_apart {
        [scale, [far + scale, far - scale, far * scale, far / scale][function as usize], time]
    } else {
        [scale, end, 0.0]
    };
    let compare = random.one(&[0x3C, 0x3E, 0x34, 0x32]);
    let first = random.below(2) == 0;
    let (a, b) = if first { (0, 4) } else { (4, 0) };
    let mut words = vec![
        mfc0(5, register::COUNT),
        random.one(&[NOP, addiu(6, 6, 1)]),
        cop(1, if from_long { 5 } else { 4 }, 5, 0),
        NOP,
        float(if from_long { 21 } else { 20 }, if wide { 33 } else { 32 }, 0, 0, 0),
        if is_apart { float(format, 1, 0, 8, 0) } else { NOP },
        float(format, function, 0, 2, 0),
        random.one(&[NOP, float(format, 6, 0, 0, 6), float(format, 7, 0, 0, 6)]),
        float(format, compare, a, b, 0),
        NOP,
    ];
    let turn = random.below(words.len() as u64) as usize;
    words.rotate_left(turn);
    // On the condition: BC1F or BC1T
    let on = random.below(2) as u32;
    words.push(0x11 << 26 | 8 << 21 | on << 16 | (-1i32 - words.len() as i32) as u32 & 0xFFFF);
    words.push(NOP);
    words
}

/// Runs a program with waits that are passed, in one go, in pieces and with states, and compares all of it with each step. Gives the cycles passed while something moved.
fn passed_as_each_step(
    name: &str,
    begin: &(Vr4300, Console),
    end: u64,
    random: &mut Random,
) -> u64 {
    let mut exact = begin.clone();
    exact.0.pass_waits(false);
    drive(&mut exact, end, How::Whole, random, &mut Seen::default());
    let mut passed = 0;
    for how in [How::Whole, How::Random, How::Saved] {
        let mut other = begin.clone();
        drive(&mut other, end, how, random, &mut Seen::default());
        assert_eq!(other.0.registers, exact.0.registers, "{name}, {how:?}");
        assert_eq!(other.0.cop1, exact.0.cop1, "{name}, {how:?}");
        assert!(other.0 == exact.0, "{name}, {how:?}: something else differs");
        assert!(other.1 == exact.1, "{name}, {how:?}: the console differs");
        passed += other.0.wait_counts().cycles_moving;
    }
    passed
}

#[test]
fn a_loop_that_draws_random_numbers_is_passed_as_each_step_would() {
    let mut random = Random(0x5EED_0FA1_2026);
    let (mut passed, mut programs) = (0, 0);
    for program in 0..1500 {
        let mut words = drawing_loop(&mut random);
        words.extend(drawing_loop(&mut random));
        let begin = start_with(&mut random, words);
        let cycles = passed_as_each_step(&format!("program {program}"), &begin, 6000, &mut random);
        (passed, programs) = (passed + cycles, programs + u64::from(cycles != 0));
    }
    println!("{passed} cycles passed in {programs} programs");
    assert!(passed > 300_000 && programs > 500, "{passed} {programs}");
}

#[test]
fn a_loop_that_compares_times_in_floating_point_is_passed_as_each_step_would() {
    let mut random = Random(0x5EED_0FA1_2027);
    let (mut passed, mut programs) = (0, 0);
    for program in 0..1500 {
        let count = random.one(&[
            1,
            900,
            0xFFF0,
            0x12_3456,
            0x7F_FF00,
            0x3FFF_0000,
            0x3FFF_0000,
            0x7FFF_F000,
        ]);
        let mut constants = [0.0; 3];
        let words = floating_loop(&mut random, count, &mut constants);
        let is_wide = words.iter().any(|word| word >> 21 == 0x11 << 5 | 17);
        let mut begin = start_with(&mut random, words);
        begin.0.set_system(register::COUNT, count);
        for (number, value) in [(2, constants[0]), (4, constants[1]), (8, constants[2])] {
            let single = u64::from((value as f32).to_bits());
            begin.0.set_float(number, if is_wide { value.to_bits() } else { single });
        }
        // Mostly, a result was inexact before
        begin.0.cop1.control = random.one(&[4, 4, 4, 0]) | random.below(4) as u32;
        let cycles = passed_as_each_step(&format!("program {program}"), &begin, 9000, &mut random);
        (passed, programs) = (passed + cycles, programs + u64::from(cycles != 0));
    }
    println!("{passed} cycles passed in {programs} programs");
    assert!(passed > 300_000 && programs > 500, "{passed} {programs}");
}

#[test]
fn compiled_code_that_takes_over_in_any_round_of_a_loop_can_go_on() {
    // It counts, so that a round of it is followed
    let rig = Rig::new(&[addiu(8, 8, 1), beq(0, 0, -2), NOP]);
    let mut followed = 0;
    for steps in 0..60 {
        let Rig { mut cpu, mut bus } = rig.clone();
        for _ in 0..steps {
            // Once it is known as a wait, it is passed up to this time
            let _ = cpu.hle_step_interp(&mut bus, 10_000);
        }
        followed += u32::from(cpu.scratch.watch.steps.is_some());
        let (pc, now, memory) = (cpu.pc(), cpu.now(), bus.memory.clone());
        assert!(cpu.hle_attend(&mut bus, 100_000, pc, now, &memory));
        assert!(cpu.limit() > cpu.now(), "{steps}: no compiled instruction can run");
        // And the interpreter finds the loop again, as a wait that it is
        let mut exact = Rig { cpu: cpu.clone(), bus: bus.clone() };
        exact.cpu.pass_waits(false);
        exact.cpu.run(&mut exact.bus, 100_000);
        cpu.run(&mut bus, 100_000);
        assert_eq!((cpu.now(), cpu.get(8)), (exact.cpu.now(), exact.cpu.get(8)), "{steps}");
    }
    assert!(followed > 0);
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

#[test]
fn a_wait_loop_with_helper_calls_stack_writes_and_status_toggles_is_passed_exactly() {
    // A loop that toggles Status with MTC0, takes an inner backward branch, and overwrites a cached stack slot with two
    // different values before restoring the same end-of-round value.
    let words = vec![
        ori(4, 0, 0x0000),
        ori(5, 0, 0x0001),
        ori(6, 0, 0x1111),
        ori(7, 0, 0x2222),
        // Word 4 (loop start): toggle Status off and back on, write 0x1111 then 0x2222 to the same cached word.
        mtc0(4, register::STATUS),
        sw(6, 0, 1),
        mtc0(5, register::STATUS),
        sw(7, 0, 1),
        // Word 8: branch forward to word 12 (8 + 1 + 3).
        beq(0, 0, 3),
        NOP,
        // Word 10: outer branch back to word 4 (10 + 1 - 7).
        beq(0, 0, -7),
        NOP,
        // Word 12: inner branch back to word 10 (12 + 1 - 3).
        beq(0, 0, -3),
        NOP,
    ];
    let mut random = Random(0xA11C_E001);
    let begin = start_with(&mut random, words);
    let end = 5000;
    let mut exact = begin.clone();
    exact.0.pass_waits(false);
    drive(&mut exact, end, How::Whole, &mut random, &mut Seen::default());
    assert_eq!(exact.0.wait_counts().rounds_passed, 0);
    for how in [How::Whole, How::Random, How::Saved] {
        let mut other = begin.clone();
        drive(&mut other, end, how, &mut random, &mut Seen::default());
        assert_eq!(other.1.bus.calls, exact.1.bus.calls, "{how:?}");
        assert!(other.1 == exact.1, "{how:?}: the console differs");
        assert!(other.0 == exact.0, "{how:?}: the processor differs");
        if how != How::Saved {
            assert!(
                other.0.wait_counts().rounds_passed > 100,
                "{how:?}: expected rounds passed, got {:?}",
                other.0.wait_counts()
            );
        }
    }
}
