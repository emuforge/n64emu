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
