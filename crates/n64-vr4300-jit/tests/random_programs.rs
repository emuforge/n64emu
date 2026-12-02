//! The recompiler with the interpreter's random programs and random console: however a run is cut, with blocks or without, and with
//! each block compared with the interpreter (lockstep), all calls to the bus and the whole state are the same as the interpreter's.

use n64_jit::Check;
use n64_vr4300::testkit::programs::Console;
use n64_vr4300::testkit::programs::{How, LENGTH, Seen, drive, drive_with, start, start_with};
use n64_vr4300::testkit::rig::Random;
use n64_vr4300_jit::Jit;

fn jit(lockstep: bool) -> Jit<Console> {
    Jit::new(if lockstep { Check::Lockstep } else { Check::Off })
        .expect("a host that Cranelift supports")
}

#[test]
fn blocks_leave_everything_as_the_interpreter_does() {
    let mut random = Random(0x0DDB_1A5E_5BAD_5EED);
    let (mut runs, mut steps, mut compiled) = (0, 0, 0);
    // 120 programs (250 until 2026-12-02): units grew when steps of the interpreter stopped ending them, and each takes longer to compile.
    for program in 0..120 {
        let begin = start(&mut random);
        let end = 3000 + random.below(3000);
        let mut whole = begin.clone();
        drive(&mut whole, end, How::Whole, &mut random, &mut Seen::default());
        for how in [How::Whole, How::One, How::Random, How::Saved] {
            for lockstep in [false, true] {
                let mut jit = jit(lockstep);
                let mut other = begin.clone();
                drive_with(
                    &mut other,
                    end,
                    how,
                    &mut random,
                    &mut Seen::default(),
                    |cpu, bus, until| {
                        jit.run(cpu, bus, until);
                    },
                );
                let name = format!("program {program}, {how:?}, lockstep {lockstep}");
                let (calls, expected) = (&other.1.bus.calls, &whole.1.bus.calls);
                if let Some(at) = (0..calls.len().max(expected.len()))
                    .find(|&at| calls.get(at) != expected.get(at))
                {
                    panic!("{name}: {:?}, not {:?} (call {at})", calls.get(at), expected.get(at));
                }
                assert!(other.1 == whole.1, "{name}: the console differs");
                let differences = other.0.differences(&whole.0);
                assert!(differences.is_empty(), "{name}: {differences}");
                let counts = jit.counts().jit;
                (runs, steps, compiled) = (
                    runs + counts.entries,
                    steps + counts.compiled_cycles,
                    compiled + counts.compiled_in_play,
                );
            }
        }
    }
    println!("{runs} units entered, {steps} cycles in them, {compiled} made");
    assert!(runs > 20_000 && steps > 100_000, "{runs} {steps}");
}

/// Programs of loops with few instructions that are not compiled, so that blocks run long.
#[test]
fn long_blocks_and_loops_that_wait_are_the_same() {
    use n64_vr4300::testkit::asm::*;
    let mut random = Random(0x5EED_0FA1_1009);
    let mut steps = 0;
    for program in 0..150 {
        let mut words = Vec::new();
        while words.len() < LENGTH {
            for _ in 0..random.below(16) {
                let (to, from, other) = (
                    5 + random.below(8) as u32,
                    5 + random.below(8) as u32,
                    5 + random.below(8) as u32,
                );
                let offset = random.below(64) as i32;
                words.push(match random.below(10) {
                    0..=3 => special(
                        random.one(&[
                            0x21, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2A, 0x2B, 0x2D, 0x2F, 0, 2, 3, 4,
                            6, 7, 0x3C, 0x3F, 0x20, 0x22, 0x10, 0x12, 0x11, 0x13,
                        ]),
                        from,
                        other,
                        to,
                        offset as u32 & 31,
                    ),
                    4 | 5 => imm(
                        random.one(&[8, 9, 10, 11, 12, 13, 14, 15, 0x18, 0x19]),
                        from,
                        to,
                        random.next() as i32,
                    ),
                    6 => imm(
                        random.one(&[0x20, 0x21, 0x23, 0x24, 0x25, 0x27, 0x37]),
                        1,
                        to,
                        offset & !7,
                    ),
                    7 => imm(random.one(&[0x28, 0x29, 0x2B, 0x3F]), 1, other, offset & !7),
                    8 => beq(from, other, random.below(8) as i32 - 2),
                    _ => bne(from, 0, -(random.below(6) as i32) - 1),
                });
            }
            words.extend([ori(5, 0, 40), addiu(5, 5, -1), bne(5, 0, -2), NOP, beq(0, 0, -1), NOP]);
        }
        let begin = start_with(&mut random, words);
        let end = 4000 + random.below(4000);
        let mut whole = begin.clone();
        drive(&mut whole, end, How::Whole, &mut random, &mut Seen::default());
        for (how, lockstep) in [(How::Whole, true), (How::Random, false), (How::Whole, false)] {
            let mut jit = jit(lockstep);
            let mut other = begin.clone();
            drive_with(
                &mut other,
                end,
                how,
                &mut random,
                &mut Seen::default(),
                |cpu, bus, until| jit.run(cpu, bus, until),
            );
            let name = format!("program {program}, {how:?}, lockstep {lockstep}");
            assert_eq!(other.1.bus.calls, whole.1.bus.calls, "{name}");
            let differences = other.0.differences(&whole.0);
            assert!(differences.is_empty(), "{name}: {differences}");
            steps += jit.counts().jit.compiled_cycles;
        }
    }
    println!("{steps} cycles in compiled code");
    assert!(steps > 100_000, "{steps}");
}
