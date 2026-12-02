//! Loops that wait are passed. Random programs that wait in many ways give the same as running each round, in
//! any pieces, with accesses and loaded states, and nothing is seen before the times that are given.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use n64_rsp::Rsp;

/// ANDI.
fn andi(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x0c, rt, rs, value)
}

/// Starts a DMA of a few rows, into DMEM or out of it.
fn dma(program: &mut Vec<u32>, random: &mut Random) {
    program.push(ori(21, 0, (random.below(0x100) * 8) as i32));
    program.push(mtc0(21, 0));
    program.push(ori(22, 0, (random.below(0x1000) * 8) as i32));
    program.push(mtc0(22, 1));
    program.push(lui(23, (random.below(4) << 4) as i32));
    program.push(ori(23, 23, ((random.below(4) << 12) | (random.below(16) * 8)) as i32));
    program.push(mtc0(23, 2 + random.below(2)));
}

/// A program of blocks, many of which wait: for the DMA, the semaphore, a signal in SP_STATUS, the RDP, or a count. Some
/// loops store, or use the vector unit. It goes back to its start at the end, or halts.
fn program(random: &mut Random) -> Vec<u32> {
    let mut program = Vec::new();
    while program.len() < 900 {
        let r = 1 + random.below(20);
        if random.below(3) == 0 {
            dma(&mut program, random);
        }
        // A branch back to n instructions before it has the offset -(n + 1).
        match random.below(12) {
            0 | 1 => {
                // A DMA, and a wait for it.
                dma(&mut program, random);
                program.push(mfc0(r, 6));
                program.push(bne(r, 0, -2));
                program.push(NOP);
            }
            2 => {
                // For the DMA again, with other instructions in the loop.
                program.push(mfc0(r, 6));
                program.push(addiu(24, 0, 5));
                program.push(bne(r, 0, -3));
                program.push(special(0x25, 25, 24, 0)); // or, in the delay slot
            }
            3 => {
                // The semaphore.
                program.push(mfc0(r, 7));
                program.push(bne(r, 0, -2));
                program.push(NOP);
                program.push(mtc0(0, 7));
            }
            4 => {
                // A signal that the processor sets.
                program.push(mfc0(r, 4));
                program.push(andi(r, r, 0x80 << random.below(8)));
                program.push(beq(r, 0, -3));
                program.push(NOP);
            }
            5 => {
                // A count, which is no wait.
                program.push(addiu(26, 0, random.below(60) as i32));
                program.push(addiu(26, 26, -1));
                program.push(bne(26, 0, -2));
                program.push(NOP);
            }
            6 => {
                // The RDP's status, which can change with time.
                program.push(mfc0(r, 11));
                program.push(andi(r, r, 1 << random.below(4)));
                program.push(bne(r, 0, -3));
                program.push(NOP);
            }
            7 => {
                // A wait that stores the same each time.
                program.push(sw(27, (random.below(0x400) * 4) as i32, 0));
                program.push(mfc0(r, 6));
                program.push(bne(r, 0, -3));
                program.push(NOP);
            }
            11 if random.below(2) == 0 => {
                // A wait whose store changes what the next round reads, and so its time, while the registers stay the
                // same at its end. DMEM is mostly 0 at first, and register 27 is not.
                let address = (random.below(0x400) * 4) as i32;
                program.push(lw(30, address, 0));
                program.push(sw(27, address, 0));
                program.push(beq(30, 0, 2));
                program.push(NOP);
                program.push(NOP);
                program.push(addiu(30, 0, 0));
                program.push(mfc0(r, 6));
                program.push(bne(r, 0, -8));
                program.push(NOP);
            }
            11 if random.below(2) == 0 => {
                // A wait that counts in DMEM, with the same registers at its end.
                let address = (random.below(0x400) * 4) as i32;
                program.push(lw(30, address, 0));
                program.push(addiu(30, 30, 1));
                program.push(sw(30, address, 0));
                program.push(addiu(30, 0, 0));
                program.push(mfc0(r, 6));
                program.push(bne(r, 0, -6));
                program.push(NOP);
            }
            8 => {
                // A wait with the vector unit beside it, or alone.
                program.push(mfc0(r, 6));
                program.push(vector(
                    random.below(64),
                    random.below(32),
                    random.below(32),
                    random.below(32),
                    0,
                ));
                program.push(bne(r, 0, -3));
                program.push(move2(random.below(2) * 2, 28, random.below(32), random.below(16)));
            }
            9 => {
                // A loop that waits, with a load from DMEM that the DMA or the processor can change.
                program.push(lw(r, (random.below(0x400) * 4) as i32, 0));
                program.push(beq(r, 0, -2));
                program.push(NOP);
            }
            10 => {
                // An interrupt, the RDP, or a halt.
                program.push(match random.below(4) {
                    0 => BREAK,
                    1 => mtc0(0, 8 + random.below(8)),
                    _ => mtc0(29, 4),
                });
            }
            _ => {
                // Anything else, but jumps.
                for _ in 0..random.below(6) {
                    let any = random.next();
                    program.push(match random.below(4) {
                        0 => addiu(any & 31, any >> 8 & 31, any as i32 >> 16),
                        1 => lw(any & 31, any as i32 >> 8 & 0xfff, 0),
                        2 => vector(
                            any & 63,
                            any >> 6 & 31,
                            any >> 11 & 31,
                            any >> 16 & 31,
                            any >> 28,
                        ),
                        _ => NOP,
                    });
                }
            }
        }
    }
    program.push(j(0));
    program.push(NOP);
    program
}

/// An RSP with such a program that has just started at time 10, and one that runs each round.
fn start(random: &mut Random) -> (Rsp, Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &program(random));
    for byte in rsp.dmem.iter_mut() {
        *byte = if random.below(4) == 0 { random.next() as u8 } else { 0 };
    }
    for register in &mut rsp.scalar.r[1..] {
        *register = random.next() >> random.below(24);
    }
    // A signal that the processor sets ends such a wait, and an interrupt on BREAK.
    rsp.scalar.r[29] = 0xaaaa_aa00;
    rsp.scalar.r[27] |= 1;
    console.time = [None, Some(0), Some(70), Some(400)][random.below(4) as usize];
    let on_break = [0, 1 << 8][random.below(2) as usize];
    rsp.write(10, STATUS, 1 | on_break, &mut console);
    let mut exact = rsp.clone();
    exact.set_exact_waits(true);
    (rsp, exact, console)
}

/// Something that the processor does.
fn access(rsp: &mut Rsp, console: &mut Console, at: u64, kind: u32, value: u32) -> u32 {
    match kind % 12 {
        0 => rsp.write(at, STATUS, 2 << (9 + 2 * (value % 8)), console),
        1 => rsp.write(at, STATUS, 1 << (9 + 2 * (value % 8)), console),
        2 => rsp.write(at, SEMAPHORE, 0, console),
        3 => return rsp.read(at, SEMAPHORE, console),
        4 => rsp.write(at, DMEM + (value & 0xffc), value >> 8 & 1, console),
        5 => return rsp.read(at, STATUS, console),
        6 => rsp.write(at, DMA_READ, value & 0x0030_30f8, console),
        7 => return rsp.read(at, DMEM + (value & 0xffc), console),
        8 => rsp.write(at, IMEM + 4 * (900 + value % 100), NOP, console),
        // It goes on after a BREAK.
        _ => rsp.write(at, STATUS, 1, console),
    }
    0
}

#[test]
fn passing_waits_gives_the_same_as_running_each_round_in_any_pieces() {
    let mut random = Random::new(11);
    let (mut rounds, mut cycles, mut steps) = (0, 0, 0);
    for round in 0..400 {
        let (mut rsp, mut exact, mut console) = start(&mut random);
        let mut its_console = console.clone();
        let mut at = 10;
        for _ in 0..30 {
            // In pieces of any size, the same.
            for _ in 0..random.below(4) {
                let size = 1 << random.below(12);
                at += u64::from(random.below(size));
                rsp.run_to(at, &mut console);
            }
            at += 1;
            rsp.run_to(at, &mut console);
            exact.run_to(at, &mut its_console);
            assert!(rsp == exact && console == its_console, "round {round} at {at}");
            if random.below(10) == 0 {
                let mut io = StateIo::save();
                rsp.state(&mut io);
                rsp = Rsp::new();
                rsp.state(&mut StateIo::load(io.into_bytes()));
                assert!(rsp.fits(at));
            }
            let (kind, value) = (random.next(), random.next());
            let read = access(&mut rsp, &mut console, at, kind, value);
            assert_eq!(access(&mut exact, &mut its_console, at, kind, value), read);
        }
        let (passed, passed_cycles) = rsp.passed_waits();
        rounds += passed;
        cycles += passed_cycles;
        steps += exact.clock;
        assert_eq!(exact.passed_waits(), (0, 0));
    }
    println!("{rounds} rounds and {cycles} cycles passed, of {steps}");
    assert!(rounds > 100_000 && cycles > steps / 10, "{rounds} {cycles} {steps}");
}

/// The bounds are asked for once, from a state in the middle of a program, and the exact RSP is then stepped one cycle at a
/// time. Neither is later than the first call that it is for.
#[test]
fn nothing_is_seen_before_the_bounds_of_a_loop_that_waits() {
    let mut random = Random::new(12);
    let (mut waits, mut longer) = (0, 0);
    for round in 0..3000 {
        let (mut rsp, _, mut console) = start(&mut random);
        let mut at = 10 + u64::from(random.below(3000));
        rsp.run_to(at, &mut console);
        if random.below(4) == 0 {
            access(&mut rsp, &mut console, at, random.next(), random.next());
            at += u64::from(random.below(50));
            rsp.run_to(at, &mut console);
        }
        let (signal, event) = (rsp.next_signal(), rsp.next_event());
        assert!(signal.is_none_or(|signal| signal > at) && event.is_none_or(|event| event > at));
        let mut exact = rsp.clone();
        exact.set_exact_waits(true);
        let plain = {
            let mut plain = rsp.clone();
            plain.forget_code();
            plain.next_signal()
        };
        waits += u64::from(signal != plain);
        longer += u64::from(plain.is_some_and(|plain| signal.is_none_or(|signal| signal > plain)));
        console.calls.clear();
        for _ in 0..2000 {
            at += 1;
            exact.run_to(at, &mut console);
        }
        for (time, call) in &console.calls {
            let bound = event.expect("there is a call, so there has to be an event");
            assert!(bound <= *time, "round {round}: {call:?} at {time} before {bound}");
            if matches!(call, Call::Interrupt(..) | Call::WriteDpc(..)) {
                let bound = signal.expect("there is a signal, so there has to be a time");
                assert!(bound <= *time, "round {round}: {call:?} at {time} before {bound}");
            }
        }
    }
    println!("{waits} bounds of loops that wait, {longer} later than without");
    assert!(longer > 300, "{waits} {longer}");
}

#[test]
fn a_wait_that_changes_dmem_is_not_passed() {
    let (mut rsp, mut console) = (Rsp::new(), Console { time: Some(400), ..Console::default() });
    // A DMA of two rows into DMEM's upper half, and then a loop that counts in DMEM's lower half until it ends. Its
    // registers are the same each time at its branch.
    let program = [
        ori(1, 0, 0x800),
        mtc0(1, 0),
        mtc0(0, 1),
        ori(1, 0, 0x13f8),
        mtc0(1, 2),
        lw(2, 0x10, 0),
        addiu(2, 2, 1),
        sw(2, 0x10, 0),
        addiu(2, 0, 0),
        mfc0(3, 6),
        bne(3, 0, -6),
        NOP,
        BREAK,
    ];
    load(&mut rsp, &mut console, 0, &program);
    rsp.dmem.fill(0);
    rsp.write(0, STATUS, 1, &mut console);
    let mut exact = (rsp.clone(), console.clone());
    exact.0.set_exact_waits(true);
    rsp.run_to(5000, &mut console);
    exact.0.run_to(5000, &mut exact.1);
    let count = rsp.read(5000, DMEM + 0x10, &mut console);
    assert!(rsp.status.halted && count > 50, "{count} {}", rsp.status.halted);
    assert!(rsp == exact.0 && console == exact.1);
}
