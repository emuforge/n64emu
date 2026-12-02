//! Random programs. The result is the same in any pieces, and nothing happens before the times that
//! `next_event` and `far_event` give.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use n64_rsp::decode::{BRANCH, decode};
use n64_rsp::{Counts, Rsp};

/// A program of any instructions, with more of those that can be seen from outside, and of
/// short jumps. Few of them halt. `quiet` is 0 for that, 1 for only a few that can be seen, and 2 for none.
/// With 2, no jump is in a delay slot either, as that counts as seen.
fn program(random: &mut Random, quiet: u32) -> Vec<u32> {
    let mut program: Vec<u32> = (0..1024)
        .map(|n| {
            let any = random.next();
            let kind = match quiet {
                0 => random.below(40),
                1 => random.below(400),
                _ => 40,
            };
            let near = random.below(24) as i32 - 12;
            match kind {
                0 => [BREAK, NOP, NOP][random.below(3) as usize],
                1 => mtc0(any & 31, 4),
                2 | 3 => mtc0(any & 31, [0, 1, 2, 3, 7][random.below(5) as usize]),
                4 => mtc0(any & 31, 8 + any % 8),
                5 => mfc0(any & 31, any >> 8 & 15),
                6 if random.below(4) == 0 => jr(any & 31),
                _ => match random.below(16) {
                    0 => bne(any & 31, any >> 8 & 31, near),
                    1 => beq(any & 31, any >> 8 & 31, near),
                    2 => j((4 * n + 4 * near) as u32 & 0xfff),
                    3 => addiu(any & 31, any >> 8 & 31, near),
                    4 => ori(any & 31, 0, any as i32 >> 8 & 0x1fff),
                    5 => lw(any & 31, any as i32 >> 8 & 0xfff, 0),
                    6 => sw(any & 31, any as i32 >> 8 & 0xfff, 0),
                    7 => lwc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                    8 => swc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                    9 => move2(any >> 8 & 6, any & 31, any >> 13 & 31, any >> 18 & 15),
                    _ => vector(any & 63, any >> 6 & 31, any >> 11 & 31, any >> 16 & 31, any >> 28),
                },
            }
        })
        .collect();
    if quiet == 2 {
        let jumps = |word: u32| decode(word).has(BRANCH);
        for n in 0..1024 {
            if jumps(program[n]) && jumps(program[(n + 1) % 1024]) {
                program[(n + 1) % 1024] = NOP;
            }
        }
    }
    program
}

/// An RSP with a random program and registers that has just started, at time 10.
fn start(random: &mut Random, quiet: u32) -> (Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &program(random, quiet));
    for byte in rsp.dmem.iter_mut() {
        *byte = random.next() as u8;
    }
    for register in &mut rsp.scalar.r[1..] {
        *register = random.next() >> random.below(24);
    }
    for register in &mut rsp.vector.r {
        register.0 = random.lanes();
    }
    console.time = [None, Some(0), Some(70)][random.below(3) as usize];
    rsp.write(0, PC, random.next(), &mut console);
    let on_break = [0, 1 << 8][random.below(2) as usize];
    rsp.write(10, STATUS, 1 | on_break, &mut console);
    (rsp, console)
}

/// Something that the processor does. The same for each RSP that gets the same numbers.
fn access(rsp: &mut Rsp, console: &mut Console, at: u64, kind: u32, value: u32) -> u32 {
    match kind % 16 {
        0 => rsp.write(at, STATUS, value & 0x1ff_fffc | 1, console),
        1 => rsp.write(at, STATUS, 2, console),
        2 => rsp.write(at, PC, value, console),
        3 => rsp.write(at, IMEM + (value & 0xffc), value.rotate_left(9), console),
        4 => rsp.write(at, DMEM + (value & 0xffc), value.rotate_left(9), console),
        5 => rsp.write(at, DMA_ADDRESS, value, console),
        6 => rsp.write(at, DMA_RAM, value & 0xffff, console),
        7 => rsp.write(at, DMA_READ, value & 0xff00_70ff, console),
        8 => rsp.write(at, DMA_WRITE, value & 0xff00_70ff, console),
        9 => rsp.write(at, SEMAPHORE, 0, console),
        10 => return rsp.read(at, SEMAPHORE, console),
        11 => return rsp.read(at, STATUS, console),
        12 => return rsp.read(at, DMA_RAM, console),
        13 => return rsp.read(at, DMEM + (value & 0xffc), console),
        14 => return rsp.read(at, PC, console),
        // It goes on after it was halted.
        _ => rsp.write(at, STATUS, 1, console),
    }
    0
}

#[test]
fn the_result_is_the_same_in_any_pieces_with_accesses_and_loaded_states() {
    let mut random = Random::new(1);
    let (mut steps, mut calls) = (0, 0);
    for round in 0..300 {
        let (mut whole, mut console) = start(&mut random, round % 3);
        let (mut pieces, mut other) = (whole.clone(), console.clone());
        // One cycle at a time.
        let (mut single, mut third) = (whole.clone(), console.clone());
        let mut at = 10;
        for _ in 0..random.below(20) {
            let end = at + u64::from(random.below(200));
            while at < end {
                at += 1;
                single.run_to(at, &mut third);
                if random.below(10) == 0 {
                    pieces.run_to(at, &mut other);
                    // Again, or too early, does nothing.
                    let before = (pieces.clone(), other.clone());
                    pieces.run_to(at, &mut other);
                    pieces.run_to(at - 5, &mut other);
                    assert!(before == (pieces.clone(), other.clone()));
                }
                if random.below(60) == 0 {
                    let mut io = StateIo::save();
                    single.state(&mut io);
                    let mut io = StateIo::load(io.into_bytes());
                    single = Rsp::new();
                    single.state(&mut io);
                    assert_eq!(io.failed(), None);
                    assert!(single.fits(at));
                }
            }
            let (kind, value) = (random.next(), random.next());
            let read = access(&mut whole, &mut console, at, kind, value);
            for (rsp, console) in [(&mut pieces, &mut other), (&mut single, &mut third)] {
                assert_eq!(access(rsp, console, at, kind, value), read);
                // After an access at the same time too.
                rsp.run_to(at, console);
            }
            assert!(whole == pieces && console == other, "round {round} at {at}");
            assert!(whole == single && console == third, "round {round} at {at}");
        }
        steps += whole.clock;
        calls += console.calls.len();
    }
    // It has to be a test of something.
    assert!(steps > 100_000 && calls > 1000, "{steps} {calls}");
}

/// What something outside could see without an access that the RSP runs up to: the calls, and what
/// the registers of the DMA and SP_STATUS read as. What was written for the next transfer cannot be
/// read, so it is not here. The semaphore and the memories are left out too, as `next_event` says.
fn seen(rsp: &Rsp, console: &Console) -> (u32, n64_rsp::Transfer, usize) {
    (rsp.status(), rsp.dma.current, console.calls.len())
}

/// Steps one cycle at a time up to the time that a bound gives, and checks that nothing can be seen before. It gives the
/// cycles that were waited for, the bounds, how many of them were exact, and how often there was none.
fn check(quiet: u32, bound: fn(&mut Rsp) -> Option<u64>) -> [u64; 4] {
    let mut random = Random::new(2);
    let mut counts = [0; 4];
    for round in 0..400 {
        let (mut rsp, mut console) = start(&mut random, quiet);
        let mut at = 10;
        while at < 1500 {
            let next = bound(&mut rsp);
            assert!(next.is_none_or(|next| next > at), "round {round}: {next:?} at {at}");
            let before = seen(&rsp, &console);
            let end = next.unwrap_or(u64::MAX).min(at + 100);
            counts[0] += end - 1 - at;
            counts[3] += u64::from(next.is_none() && !rsp.status.halted);
            while at + 1 < end {
                at += 1;
                rsp.run_to(at, &mut console);
                assert_eq!(seen(&rsp, &console), before, "round {round}: {next:?}, seen at {at}");
                // Running ahead never makes the time earlier than what was known.
                assert!(bound(&mut rsp).is_none_or(|now| next.is_some_and(|next| now >= next)));
            }
            at += 1;
            rsp.run_to(at, &mut console);
            if next == Some(at) {
                counts[1] += 1;
                counts[2] += u64::from(seen(&rsp, &console) != before);
            }
            if random.below(8) == 0 {
                access(&mut rsp, &mut console, at, random.next(), random.next());
            }
        }
    }
    counts
}

#[test]
fn nothing_can_be_seen_before_the_next_event() {
    for quiet in 0..3 {
        let [waited, bounds, exact, _] = check(quiet, |rsp| rsp.next_event());
        assert!(waited > 10_000 && bounds > 10_000 && exact > 1000, "{waited} {bounds} {exact}");
    }
}

#[test]
fn nothing_can_be_seen_before_the_far_event() {
    for quiet in 0..3 {
        let [waited, bounds, exact, none] = check(quiet, Rsp::far_event);
        println!("far, {quiet}: {waited} {bounds} {exact} {none}");
        assert!(waited > 50_000);
        // Programs in which nothing is seen have a bound only with a DMA, or after their IMEM was changed.
        let least = if quiet == 2 { [100, 100, 100] } else { [1000, 400, 0] };
        assert!(bounds > least[0] && exact > least[1] && none >= least[2]);
    }
}

/// The words in the documentation of `next_event`, for each function by itself, from random states. The bounds
/// are asked for once, and not again.
#[test]
fn next_event_is_never_later_than_the_first_call_to_any_function_of_bus() {
    let mut random = Random::new(6);
    let mut first_calls = [0; 6];
    let mut exact = [0; 2];
    for round in 0..3000 {
        let (mut rsp, mut console) = start(&mut random, round % 2);
        // A state in the middle of a program, with a DMA or after an access in some.
        let mut at = 10 + u64::from(random.below(200));
        rsp.run_to(at, &mut console);
        for _ in 0..random.below(5) {
            access(&mut rsp, &mut console, at, random.next(), random.next());
        }
        let bounds = [rsp.next_event(), rsp.far_event()];
        console.calls.clear();
        let end = at + 300;
        while at < end {
            at += 1;
            rsp.run_to(at, &mut console);
        }
        let mut seen = [false; 6];
        for (time, call) in &console.calls {
            let function = match call {
                Call::Time(..) => 0,
                Call::Read(..) => 1,
                Call::Write(..) => 2,
                Call::ReadDpc(..) => 3,
                Call::WriteDpc(..) => 4,
                Call::Interrupt(..) => 5,
            };
            if !core::mem::replace(&mut seen[function], true) {
                first_calls[function] += 1;
                for bound in bounds {
                    let bound = bound.expect("there is a call, so there has to be an event");
                    assert!(bound <= *time, "round {round}: {call:?} at {time} before {bound}");
                }
            }
        }
        if let Some((time, _)) = console.calls.first() {
            for (exact, bound) in exact.iter_mut().zip(bounds) {
                *exact += u64::from(bound == Some(*time));
            }
        }
    }
    println!("first calls of each function: {first_calls:?}; exact bounds: {exact:?}");
    assert!(first_calls.iter().all(|&count| count > 100), "{first_calls:?}");
    assert!(exact.iter().all(|&count| count > 100), "{exact:?}");
}

/// The words in the documentation of `next_signal`. The RSP gets behind with random states and accesses, and is then stepped one cycle at a time.
/// The bounds are asked for once, and not again.
#[test]
fn next_signal_is_never_later_than_the_first_call_to_set_interrupt_or_write_dpc() {
    let mut random = Random::new(8);
    let (mut first_calls, mut exact, mut further, mut none) = ([0; 2], 0, 0, 0);
    for round in 0..12_000 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let mut at = 10 + u64::from(random.below(200));
        rsp.run_to(at, &mut console);
        for _ in 0..random.below(5) {
            access(&mut rsp, &mut console, at, random.next(), random.next());
        }
        let signal = rsp.next_signal();
        assert!(signal.is_none_or(|signal| signal > at), "round {round}");
        further += u64::from(
            signal.is_none_or(|signal| rsp.next_event().is_some_and(|next| signal > next)),
        );
        none += u64::from(signal.is_none() && !rsp.status.halted);
        console.calls.clear();
        let end = at + 500;
        while at < end {
            at += 1;
            rsp.run_to(at, &mut console);
        }
        let mut seen = [false; 2];
        for (time, call) in &console.calls {
            let function = match call {
                Call::Interrupt(..) => 0,
                Call::WriteDpc(..) => 1,
                _ => continue,
            };
            if !core::mem::replace(&mut seen[function], true) {
                first_calls[function] += 1;
                let signal = signal.expect("there is a call, so there has to be a time");
                assert!(signal <= *time, "round {round}: {call:?} at {time} before {signal}");
            }
        }
        let first = console
            .calls
            .iter()
            .find(|(_, call)| matches!(call, Call::Interrupt(..) | Call::WriteDpc(..)));
        exact += u64::from(first.is_some_and(|&(time, _)| signal == Some(time)));
    }
    println!(
        "first calls: {first_calls:?}; exact {exact}, later than next_event {further}, none while running {none}"
    );
    assert!(
        first_calls.iter().all(|&count| count > 300) && exact > 100 && further > 1000 && none > 100
    );
}

#[test]
fn next_signal_is_later_than_any_call_and_the_same_after_loading() {
    let mut random = Random::new(9);
    for round in 0..300 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let mut at = 10;
        for _ in 0..40 {
            at += u64::from(random.below(40));
            rsp.run_to(at, &mut console);
            assert!(rsp.next_signal().is_none_or(|signal| signal > at));
            access(&mut rsp, &mut console, at, random.below(16), random.next());
            assert!(rsp.next_signal().is_none_or(|signal| signal > at));
            let mut io = StateIo::save();
            rsp.state(&mut io);
            let mut loaded = Rsp::new();
            loaded.state(&mut StateIo::load(io.into_bytes()));
            assert_eq!(loaded.next_signal(), rsp.next_signal());
        }
        rsp.reset(at);
        assert_eq!(rsp.next_signal(), None);
    }
}

#[test]
fn only_signals_end_the_bound_and_a_dma_into_imem() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    // Work, a wait for the DMA, more work, and then a write to DPC_END.
    let mut program = vec![NOP; 6];
    program.extend([mfc0(1, 6), bne(1, 0, -2), NOP, mtc0(0, 0), mtc0(0, 1), mtc0(0, 3)]);
    program.extend(vec![NOP; 80]);
    program.extend([mtc0(2, 9), BREAK]);
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(0, STATUS, 1, &mut console);
    // 92 instructions before it, two in each cycle at most: 46 cycles after the first step at 1.
    assert_eq!((rsp.next_event(), rsp.next_signal()), (Some(1), Some(47)));
    // A DMA into DMEM does not change that, and one into IMEM does.
    rsp.write(0, DMA_READ, 0xff, &mut console);
    assert_eq!(rsp.next_signal(), Some(47));
    rsp.run_to(40, &mut console);
    assert!(rsp.next_signal().is_some_and(|signal| signal > 56));
    // A row of 128 bytes ends at 56.
    rsp.write(40, DMA_ADDRESS, 0x1800, &mut console);
    rsp.write(40, DMA_READ, 0x7f, &mut console);
    assert_eq!((rsp.next_event(), rsp.next_signal()), (Some(41), Some(56)));
    rsp.run_to(1000, &mut console);
    assert_eq!(
        console.copies().iter().filter(|(_, call)| matches!(call, Call::WriteDpc(..))).count(),
        1
    );
}

#[test]
fn counting_changes_nothing() {
    let mut random = Random::new(7);
    for quiet in 0..3 {
        let mut counts = Counts::default();
        for _ in 0..100 {
            let (mut rsp, mut console) = start(&mut random, quiet);
            let (mut other, mut its_console) = (rsp.clone(), console.clone());
            let mut at = 10;
            for _ in 0..20 {
                at += u64::from(random.below(200));
                rsp.run_to(at, &mut console);
                other.run_to_counted(at, &mut its_console, &mut counts);
                assert!(rsp == other && console == its_console);
                let (kind, value) = (random.next(), random.next());
                access(&mut rsp, &mut console, at, kind, value);
                access(&mut other, &mut its_console, at, kind, value);
            }
        }
        let Counts { cycles, near_stops, far_stops, found, .. } = counts;
        println!("{quiet}: {counts:?}");
        assert!(far_stops > 0 && far_stops < near_stops && near_stops < cycles && found > 100);
        assert!(counts.signal_stops <= far_stops, "{counts:?}");
    }
}

#[test]
fn the_counts_are_the_stops_of_each_bound() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    // Eight plain instructions, one in each step, and then one that is seen. Then the same again.
    let mut part = vec![NOP; 8];
    part.push(mfc0(1, 11));
    load(&mut rsp, &mut console, 0, &[part.clone(), part, vec![BREAK]].concat());
    rsp.write(0, STATUS, 1, &mut console);
    let mut counts = Counts::default();
    for at in [3, 3, 7, 1000] {
        rsp.run_to_counted(at, &mut console, &mut counts);
    }
    // What is found ahead was found when the program was started, before the counting.
    assert_eq!((counts.cycles, counts.near_stops, counts.found), (19, 19, 0));
    // The bound is half of the way, again and again, as it expects two instructions in each step.
    assert!(counts.far_stops >= 3 && counts.far_stops < 19, "{counts:?}");
    assert_eq!(console.calls, [(9, Call::ReadDpc(3)), (18, Call::ReadDpc(3))]);
}

#[test]
fn the_next_event_is_later_than_any_call() {
    let mut random = Random::new(4);
    let mut kinds = [0; 16];
    for round in 0..300 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let mut at = 10;
        for _ in 0..40 {
            assert!(rsp.next_event().is_none_or(|next| next > at));
            // Often the time of the event itself.
            let next = rsp.next_event().filter(|&next| next < at + 100);
            at = next.filter(|_| random.below(2) == 0).unwrap_or(at + u64::from(random.below(9)));
            rsp.run_to(at, &mut console);
            assert!(rsp.next_event().is_none_or(|next| next > at), "run_to {at}");
            let kind = random.below(16);
            access(&mut rsp, &mut console, at, kind, random.next());
            assert!(rsp.next_event().is_none_or(|next| next > at), "access {kind} at {at}");
            kinds[kind as usize] += usize::from(rsp.next_event().is_some());
            let mut io = StateIo::save();
            rsp.state(&mut io);
            let mut loaded = Rsp::new();
            loaded.state(&mut StateIo::load(io.into_bytes()));
            assert_eq!((loaded.next_event(), loaded.fits(at)), (rsp.next_event(), true));
        }
        rsp.reset(at);
        assert!(rsp.next_event().is_none());
        // It starts later than the write that starts it, also right after a reset.
        rsp.write(at, STATUS, 1, &mut console);
        rsp.write(at, DMA_READ, 0, &mut console);
        assert_eq!((rsp.clock, rsp.dma.due > at), (at + 1, true));
        assert!(rsp.next_event().is_some_and(|next| next > at));
    }
    assert!(kinds.iter().all(|&count| count > 100), "{kinds:?}");
}

#[test]
fn loops_that_wait_for_the_dma_or_the_semaphore_have_no_far_event_of_their_own() {
    for register in [4, 5, 6, 7] {
        let (mut rsp, mut console) = (Rsp::new(), Console::default());
        load(&mut rsp, &mut console, 0, &[mfc0(1, register), bne(1, 0, -2), NOP, j(0), NOP]);
        rsp.write(0, STATUS, 1, &mut console);
        assert_eq!(rsp.far_event(), None);
        rsp.write(100, DMA_READ, 0x7f, &mut console);
        assert_eq!(rsp.far_event(), Some(116));
    }
    // But one that waits for the RDP has.
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &[NOP, NOP, NOP, NOP, mfc0(1, 11), BREAK]);
    rsp.write(0, STATUS, 1, &mut console);
    // Two instructions in each cycle is the most, so it can be too early.
    assert_eq!(rsp.far_event(), Some(3));
    rsp.run_to(100, &mut console);
    assert_eq!(console.calls, [(5, Call::ReadDpc(3))]);
}

#[test]
fn a_jump_to_a_register_can_lead_to_anything() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &[NOP, NOP, NOP, NOP, jr(1), NOP, j(0x18), NOP, BREAK]);
    rsp.write(0, STATUS, 1, &mut console);
    // Six instructions before the one that it jumps to.
    assert_eq!(rsp.far_event(), Some(4));
}

#[test]
fn no_input_makes_it_panic() {
    let mut random = Random::new(3);
    for _ in 0..200 {
        let (mut rsp, mut console) = (Rsp::new(), Console::default());
        for n in 0..1024 {
            rsp.write(0, IMEM + 4 * n, random.next(), &mut console);
        }
        for n in 0..100 {
            rsp.write(n, random.next(), random.next(), &mut console);
            rsp.read(n, random.next(), &mut console);
            rsp.write(n, STATUS, 1, &mut console);
        }
        rsp.run_to(2000, &mut console);
        assert!(rsp.next_event().is_none_or(|next| next > 2000));
        assert!(rsp.far_event().is_none_or(|next| next > 2000));
    }
}
