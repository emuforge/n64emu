//! **The recompiler against the interpreter,** on random programs: in lockstep (every node compared with the interpreter from the same
//! state), and in whole runs (the same state and the same calls of the console after each piece, with the console's accesses, leads that
//! are taken back, and runs up to a signal).

#[path = "../../n64-rsp/tests/common/mod.rs"]
mod common;

use common::*;
use n64_jit::Check;
use n64_rsp::Rsp;
use n64_rsp::decode::{BRANCH, decode};
use n64_rsp_jit::{Options, RspJit};

/// A program of any instructions, mostly those that compiled code runs, with short jumps and loops. `seen` is how many in 1,000 call the
/// console or halt.
fn program(random: &mut Random, seen: u32) -> Vec<u32> {
    let mut program: Vec<u32> = (0..1024)
        .map(|n| {
            let any = random.next();
            let near = random.below(24) as i32 - 12;
            if random.below(1000) < seen {
                return match random.below(5) {
                    0 => BREAK,
                    1 => mtc0(any & 31, 4),
                    2 => mtc0(any & 31, [2, 3][random.below(2) as usize]),
                    3 => mtc0(any & 31, 8 + any % 8),
                    _ => mfc0(any & 31, 8 + (any >> 8 & 7)),
                };
            }
            match random.below(24) {
                0 => bne(any & 31, any >> 8 & 31, near),
                1 => beq(any & 31, any >> 8 & 31, near),
                2 => j((4 * n + 4 * near) as u32 & 0xfff),
                3 if random.below(4) == 0 => jr(any & 31),
                4 => jal((4 * n + 4 * near) as u32 & 0xffc),
                5 => addiu(any & 31, any >> 8 & 31, near),
                6 => ori(any & 31, 0, any as i32 >> 8 & 0x1fff),
                7 => lw(any & 31, any as i32 >> 8 & 0xfff, 0),
                8 => sw(any & 31, any as i32 >> 8 & 0xfff, 0),
                9 => immediate(
                    [0x20, 0x21, 0x24, 0x25, 0x28, 0x29][random.below(6) as usize],
                    any & 31,
                    any >> 8 & 31,
                    any as i32 >> 16,
                ),
                10 => special(
                    [
                        0x00, 0x02, 0x03, 0x04, 0x06, 0x07, 0x21, 0x23, 0x24, 0x25, 0x26, 0x27,
                        0x2a, 0x2b, 0x05,
                    ][random.below(15) as usize]
                        | (any >> 20 & 31) << 6,
                    any & 31,
                    any >> 8 & 31,
                    any >> 13 & 31,
                ),
                11 => immediate(
                    [0x0a, 0x0b, 0x0c, 0x0e, 0x0f, 0x06, 0x07][random.below(7) as usize],
                    any & 31,
                    any >> 8 & 31,
                    any as i32 >> 16,
                ),
                12 => immediate(
                    0x01,
                    [0, 1, 0x10, 0x11][random.below(4) as usize],
                    any >> 8 & 31,
                    near,
                ),
                13 => lwc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                14 => swc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                15 => move2(any >> 8 & 6, any & 31, any >> 13 & 31, any >> 18 & 15),
                16 => mfc0(any & 31, any >> 8 & 7),
                17 => mtc0(any & 31, [0, 1, 5, 6, 7][random.below(5) as usize]),
                _ => vector(any & 63, any >> 6 & 31, any >> 11 & 31, any >> 16 & 31, any >> 28),
            }
        })
        .collect();
    // Some loops that wait: a branch back to itself with a NOP, around a load.
    for _ in 0..random.below(4) {
        let at = random.below(1000) as usize;
        program[at] = lw(1, 0x100, 0);
        program[at + 1] = beq(1, 1, -2);
        program[at + 2] = NOP;
    }
    let jumps = |word: u32| decode(word).has(BRANCH);
    for n in 0..1024 {
        if jumps(program[n]) && jumps(program[(n + 1) % 1024]) && random.below(4) != 0 {
            program[(n + 1) % 1024] = NOP;
        }
    }
    program
}

/// An RSP with a random program and registers that has just started, at time 10.
fn start(random: &mut Random, seen: u32) -> (Rsp, Console) {
    let program = program(random, seen);
    start_with(random, &program)
}

/// The same, with this program.
fn start_with(random: &mut Random, program: &[u32]) -> (Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, program);
    for byte in rsp.dmem.iter_mut() {
        *byte = random.next() as u8;
    }
    for register in &mut rsp.scalar.r[1..] {
        *register = random.next() >> random.below(24);
    }
    for register in &mut rsp.vector.r {
        register.0 = random.lanes();
    }
    for flags in [&mut rsp.vector.carry, &mut rsp.vector.unequal, &mut rsp.vector.compare] {
        flags.0 = core::array::from_fn(|_| if random.below(2) == 0 { 0 } else { 0xffff });
    }
    rsp.forget_code();
    console.time = [None, Some(0), Some(70)][random.below(3) as usize];
    rsp.write(0, PC, random.next() & 0xffc, &mut console);
    rsp.write(10, STATUS, 1 | [0, 1 << 8][random.below(2) as usize], &mut console);
    (rsp, console)
}

/// Something that the processor does.
fn access(rsp: &mut Rsp, console: &mut Console, at: u64, kind: u32, value: u32) -> u32 {
    match kind % 10 {
        0 => rsp.write(at, STATUS, value & 0x1ff_fffc | 1, console),
        1 => rsp.write(at, PC, value & 0xffc, console),
        2 => rsp.write(at, IMEM + (value & 0xffc), value.rotate_left(9), console),
        3 => rsp.write(at, DMEM + (value & 0xffc), value.rotate_left(9), console),
        4 => rsp.write(at, DMA_READ, value & 0xff00_70ff, console),
        5 => return rsp.read(at, SEMAPHORE, console),
        6 => return rsp.read(at, DMEM + (value & 0xffc), console),
        _ => rsp.write(at, STATUS, 1, console),
    }
    0
}

/// The recompiler, with these checks. It waits for each unit, so that the same ones run on every host.
fn recompiler(check: Check) -> Box<RspJit> {
    let mut jit =
        RspJit::new(Options { check, verify: true }).expect("a host that Cranelift supports");
    jit.set_compile_in_background(false);
    Box::new(jit)
}

/// The numbers of the report's line that starts with `rsp_jit WORD`, after it.
fn reported(rsp: &Rsp, word: &str) -> u64 {
    let report = rsp.recompiler_report().unwrap_or_default();
    assert!(!report.contains("FAILED"), "{report}");
    let words: Vec<&str> = report.split_whitespace().collect();
    words.iter().position(|&w| w == word).and_then(|at| words[at + 1].parse().ok()).unwrap_or(0)
}

#[test]
fn every_node_of_compiled_code_leaves_the_state_as_the_interpreter_does() {
    let mut random = Random::new(11);
    let mut compared = 0;
    for round in 0..60 {
        let (mut rsp, mut console) = start(&mut random, [0, 5, 40][round % 3]);
        rsp.set_recompiler(Some(recompiler(Check::Lockstep)));
        let mut at = 10;
        for _ in 0..random.below(12) + 1 {
            at += u64::from(random.below(400));
            rsp.run_to(at, &mut console);
            let (kind, value) = (random.next(), random.next());
            access(&mut rsp, &mut console, at, kind, value);
        }
        compared += reported(&rsp, "compared");
    }
    assert!(compared > 10_000, "only {compared} nodes were compared");
}

#[test]
fn runs_with_the_recompiler_give_the_interpreters_state_and_calls_in_any_pieces() {
    let (compiled, followed) = whole_runs(false);
    assert!(compiled > 50_000, "only {compiled} cycles ran in compiled code");
    assert!(followed > 1_000, "only {followed} units were followed by another at once");
}

#[test]
fn runs_give_the_same_while_another_thread_compiles() {
    let (compiled, _) = whole_runs(true);
    assert!(compiled > 0, "no unit was made in time");
}

/// Both from the same start, the second with a recompiler that waits for each unit.
fn beside_the_interpreter(random: &mut Random) -> [(Rsp, Console); 2] {
    let (plain, console) = start(random, 0);
    let (mut fast, other) = (plain.clone(), console.clone());
    fast.set_recompiler(Some(recompiler(Check::Off)));
    [(plain, console), (fast, other)]
}

#[test]
fn a_limit_at_any_cycle_of_units_that_follow_each_other_stops_where_the_interpreter_does() {
    let mut random = Random::new(17);
    let mut followed = 0;
    for round in 0..30 {
        let [(mut plain, mut console), (mut fast, mut other)] = beside_the_interpreter(&mut random);
        // The same 400 cycles twelve times over, so that their units are made, and then once for each limit in them
        for limit in (0..12).map(|_| 410).chain(10..410) {
            plain.mark();
            fast.mark();
            let ends = plain.run_to_call(limit, &mut console);
            assert_eq!(ends, fast.run_to_call(limit, &mut other), "round {round} to {limit}");
            assert!(
                plain == fast,
                "round {round} to {limit}: {:?}",
                n64_rsp_jit::difference(&plain, &fast)
            );
            assert_eq!(plain.rewind(), fast.rewind());
            assert!(plain == fast, "round {round}, back from {limit}");
        }
        followed += reported(&fast, "followed");
    }
    assert!(followed > 1_000, "only {followed} units were followed by another at once");
}

#[test]
fn code_that_changes_where_the_next_unit_starts_is_not_run_from_the_old_unit() {
    let mut random = Random::new(18);
    let (mut followed, mut changes) = (0, 0);
    for round in 0..60 {
        let [(mut plain, mut console), (mut fast, mut other)] = beside_the_interpreter(&mut random);
        let words: Vec<u32> =
            plain.imem.as_chunks::<4>().0.iter().map(|word| u32::from_be_bytes(*word)).collect();
        let mut places = Vec::new();
        let mut at = 10;
        for piece in 0..400 {
            at += u64::from(random.below(120)) + 1;
            plain.run_to(at, &mut console);
            fast.run_to(at, &mut other);
            assert!(
                plain == fast,
                "round {round}, piece {piece} to {at}: {:?}",
                n64_rsp_jit::difference(&plain, &fast)
            );
            assert_eq!(console, other, "round {round}, piece {piece} to {at}");
            // Three places that the program was about to run get another instruction and their first one again and again, so that there are
            // units of both
            if random.below(4) == 0 {
                if places.len() < 3 {
                    places.push((u32::from(plain.scalar.pc) + 4 * random.below(4)) & 0xffc);
                }
                let place = places[random.below(places.len() as u32) as usize];
                let first = words[place as usize / 4];
                let now = u32::from_be_bytes(
                    plain.imem[place as usize..place as usize + 4].try_into().unwrap(),
                );
                let word = if now == first { addiu(1 + random.below(8), 0, 7) } else { first };
                plain.write(at, IMEM + place, word, &mut console);
                fast.write(at, IMEM + place, word, &mut other);
                changes += 1;
            }
        }
        followed += reported(&fast, "followed");
    }
    assert!(changes > 1_000 && followed > 1_000, "{changes} changes, {followed} followed");
}

/// Code of so many instructions that add to registers 1 to 20, and a return to register 31.
fn adds(random: &mut Random, length: usize) -> Vec<u32> {
    let mut code: Vec<u32> = (0..length)
        .map(|n| addiu(1 + random.below(20), 1 + random.below(20), n as i32 + 1))
        .collect();
    code.extend([jr(31), NOP]);
    code
}

#[test]
fn code_in_two_places_that_two_microcodes_know_half_of_each_gets_one_that_has_both() {
    const FIRST: u32 = 0x400;
    const SECOND: u32 = 0x800;
    /// Only a return, for a place that is not run.
    const NOTHING: u32 = 0x200;
    let mut random = Random::new(19);
    // A loop that jumps to two places by registers, so that a unit does not have what is there
    let mut program = vec![NOP; 1024];
    program[..6].copy_from_slice(&[ori(31, 0, 12), jr(21), NOP, ori(31, 0, 0), jr(22), NOP]);
    program[NOTHING as usize / 4] = jr(31);
    let first = [adds(&mut random, 100), adds(&mut random, 100)];
    let second = [adds(&mut random, 30), adds(&mut random, 30)];
    let (mut plain, mut console) = start_with(&mut random, &program);
    plain.write(10, STATUS, 1 << 1, &mut console);
    plain.write(10, PC, 0, &mut console);
    let (mut fast, mut other) = (plain.clone(), console.clone());
    fast.set_recompiler(Some(recompiler(Check::Off)));
    let mut at = 20;
    // Loads both places, and runs the loop with these two targets
    let mut run = |code: [&Vec<u32>; 2], targets: [u32; 2]| {
        for (rsp, console) in [(&mut plain, &mut console), (&mut fast, &mut other)] {
            rsp.write(at, STATUS, 1 << 1, console);
            rsp.write(at, PC, 0, console);
            for (place, code) in [FIRST, SECOND].into_iter().zip(code) {
                for (n, &word) in code.iter().enumerate() {
                    rsp.write(at, IMEM + place + 4 * n as u32, word, console);
                }
            }
            (rsp.scalar.r[21], rsp.scalar.r[22]) = (targets[0], targets[1]);
            rsp.write(at, STATUS, 1, console);
            rsp.run_to(at + 400, console);
        }
        at += 400;
        assert!(plain == fast, "at {at}: {:?}", n64_rsp_jit::difference(&plain, &fast));
        reported(&fast, "not_compiled_steps")
    };
    // One microcode that knows the first place, and one that knows the second. What each has in the other place was never run.
    for _ in 0..100 {
        run([&first[0], &second[1]], [FIRST, NOTHING]);
    }
    for _ in 0..100 {
        run([&first[1], &second[0]], [NOTHING, SECOND]);
    }
    // What both know is loaded, in turn with other code
    let mut stepped = [0; 2];
    for half in &mut stepped {
        for _ in 0..500 {
            run([&first[0], &second[0]], [FIRST, SECOND]);
            *half = run([&first[1], &second[1]], [FIRST, SECOND]);
        }
    }
    assert!(stepped[1] - stepped[0] < 1_000, "{stepped:?} steps were left to the interpreter");
}

/// Whole runs against the interpreter; gives the cycles in compiled code, and how many units were followed by another at once.
fn whole_runs(in_background: bool) -> (u64, u64) {
    let mut random = Random::new(12);
    let (mut compiled, mut followed) = (0, 0);
    for round in 0..120 {
        let (mut plain, mut console) = start(&mut random, [0, 5, 40][round % 3]);
        let (mut fast, mut other) = (plain.clone(), console.clone());
        let mut jit = recompiler(Check::Off);
        jit.set_compile_in_background(in_background);
        fast.set_recompiler(Some(jit));
        let mut at = 10;
        for _ in 0..random.below(20) + 1 {
            if in_background {
                std::thread::sleep(std::time::Duration::from_micros(300));
            }
            match random.below(4) {
                // A lead that is taken back, as the console's.
                0 => {
                    for rsp in [&mut plain, &mut fast] {
                        rsp.mark();
                    }
                    let to = at + u64::from(random.below(500));
                    assert_eq!(
                        plain.run_to_call(to, &mut console),
                        fast.run_to_call(to, &mut other)
                    );
                    assert!(plain == fast, "after a lead in round {round}");
                    if random.below(2) == 0 {
                        assert_eq!(plain.rewind(), fast.rewind());
                        assert!(plain == fast, "after a rewind in round {round}");
                    } else {
                        at = at.max(plain.clock.saturating_sub(1));
                    }
                }
                1 => {
                    let to = at + u64::from(random.below(800));
                    let reached = plain.run_to_signal(to, &mut console);
                    assert_eq!(reached, fast.run_to_signal(to, &mut other));
                    at = at.max(reached);
                }
                _ => {
                    at += u64::from(random.below(300));
                    plain.run_to(at, &mut console);
                    fast.run_to(at, &mut other);
                }
            }
            assert!(
                plain == fast,
                "round {round} at {at}: {:?} {:?} {:?} at {:03x}: {:08x?}",
                plain.status,
                fast.status,
                n64_rsp_jit::difference(&plain, &fast),
                plain.scalar.pc,
                (0..6)
                    .map(|n| {
                        let a = usize::from(plain.scalar.pc & 0xffc) + 4 * n - 8;
                        u32::from_be_bytes(plain.imem[a..a + 4].try_into().unwrap())
                    })
                    .collect::<Vec<_>>()
            );
            assert_eq!(console, other, "round {round} at {at}");
            // Reads can differ: the rounds of a loop that waits are counted only when they are run.
            assert_eq!(plain.accesses().writes, fast.accesses().writes, "round {round} at {at}");
            assert_eq!(plain.next_event(), fast.next_event());
            if random.below(3) == 0 {
                let (kind, value) = (random.next(), random.next());
                let read = access(&mut plain, &mut console, at, kind, value);
                assert_eq!(read, access(&mut fast, &mut other, at, kind, value));
            }
        }
        compiled += reported(&fast, "compiled_cycles");
        followed += reported(&fast, "followed");
    }
    (compiled, followed)
}

/// A program of mostly loads and stores of the vector unit, with any base register, offset and element, between moves of a lane, a few
/// calculations, changes of the base registers and short loops.
fn transfers(random: &mut Random) -> Vec<u32> {
    (0..1024)
        .map(|n| {
            let any = random.next();
            let (rs, vt, element) = (any & 31, any >> 5 & 31, any >> 10 & 15);
            let offset = (any >> 14 & 0x7f) as i32 - 64;
            match random.below(16) {
                0..=5 => lwc2(any >> 21 & 15, vt, element, offset, rs),
                6..=9 => swc2(any >> 21 & 15, vt, element, offset, rs),
                10 => addiu(rs, rs, offset),
                11 => move2(any >> 21 & 6, rs, vt, element),
                12 => vector(
                    [0x33, 0x32, 0x36, 0x10][random.below(4) as usize],
                    rs,
                    vt,
                    any >> 21 & 31,
                    element,
                ),
                13 if random.below(4) == 0 => bne(rs, 0, -(random.below(8) as i32)),
                14 => j((4 * n as u32 + 4 * random.below(6)) & 0xffc),
                _ => NOP,
            }
        })
        .collect()
}

#[test]
fn loads_and_stores_of_the_vector_unit_at_any_address_leave_the_state_as_the_interpreter_does() {
    let mut random = Random::new(13);
    let mut compared = 0;
    for _ in 0..40 {
        let program = transfers(&mut random);
        let (mut rsp, mut console) = start_with(&mut random, &program);
        rsp.set_recompiler(Some(recompiler(Check::Lockstep)));
        let mut at = 10;
        for _ in 0..random.below(8) + 1 {
            at += u64::from(random.below(400));
            rsp.run_to(at, &mut console);
        }
        compared += reported(&rsp, "compared");
    }
    assert!(compared > 5_000, "only {compared} nodes were compared");
}

/// A program of the vector unit's instructions and moves on only four vector and four scalar registers, so that each instruction uses what
/// the ones just before it wrote, with additions and short loops.
fn few_registers(random: &mut Random) -> Vec<u32> {
    (0..1024)
        .map(|n| {
            let any = random.next();
            let (a, b, c) = (any & 3, any >> 2 & 3, any >> 4 & 3);
            let element = any >> 6 & 15;
            match random.below(12) {
                0..=5 => vector(any >> 10 & 63, a, b, c, element),
                6 => move2([0, 2, 4, 6][random.below(4) as usize], a + 1, b, element),
                7 => addiu(a + 1, b + 1, (any >> 16 & 0xff) as i32 - 128),
                8 => lwc2(any >> 16 & 15, a, element, (any >> 20 & 7) as i32, 0),
                9 => swc2(any >> 16 & 15, a, element, (any >> 20 & 7) as i32, 0),
                10 if random.below(4) == 0 => bne(a + 1, 0, -(random.below(8) as i32)),
                10 => j((4 * n as u32 + 4 * random.below(6)) & 0xffc),
                // A register of zeros (VXOR with itself), for the cases of lanes that are 0.
                _ if random.below(2) == 0 => vector(0x2c, a, b, b, 0),
                _ => NOP,
            }
        })
        .collect()
}

#[test]
fn instructions_that_use_what_the_ones_before_them_wrote_leave_the_state_as_the_interpreter_does() {
    let mut random = Random::new(14);
    let mut compared = 0;
    for _ in 0..40 {
        let program = few_registers(&mut random);
        let (mut rsp, mut console) = start_with(&mut random, &program);
        rsp.set_recompiler(Some(recompiler(Check::Lockstep)));
        let mut at = 10;
        for _ in 0..random.below(8) + 1 {
            at += u64::from(random.below(400));
            rsp.run_to(at, &mut console);
        }
        compared += reported(&rsp, "compared");
    }
    assert!(compared > 5_000, "only {compared} nodes were compared");
}

#[test]
fn a_microcode_that_comes_back_finds_its_unit_again() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.set_recompiler(Some(recompiler(Check::Off)));
    // A loop, and other code, and the loop again, each from a reset.
    let looping = [addiu(1, 1, 1), j(0), NOP];
    let other = [addiu(2, 2, 1), addiu(2, 2, 1), BREAK];
    for (n, program) in [&looping[..], &other[..], &looping[..]].into_iter().enumerate() {
        let at = 1000 * n as u64 + 1;
        rsp.reset(at);
        load(&mut rsp, &mut console, at, program);
        rsp.write(at, STATUS, 1, &mut console);
        rsp.run_to(at + 900, &mut console);
    }
    assert_eq!(reported(&rsp, "found_again"), 1, "{}", rsp.recompiler_report().unwrap_or_default());
    assert!(reported(&rsp, "compiled_cycles") > 1000);
}

#[test]
fn a_word_of_imem_that_is_no_code_does_not_make_another_microcode() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.set_recompiler(Some(recompiler(Check::Off)));
    // The same loop each time, with a count after it in IMEM that differs, as games have.
    for n in 0..4u32 {
        let at = 1000 * u64::from(n) + 1;
        rsp.reset(at);
        let mut program = vec![addiu(1, 1, 1), j(0), NOP];
        program.resize(0x40, NOP);
        program.push(n);
        load(&mut rsp, &mut console, at, &program);
        rsp.write(at, STATUS, 1, &mut console);
        rsp.run_to(at + 900, &mut console);
    }
    let report = rsp.recompiler_report().unwrap_or_default();
    assert!(report.contains("rsp_jit microcodes 1 "), "{report}");
    assert_eq!(reported(&rsp, "units_compiled_in_play"), 1, "{report}");
    assert_eq!(reported(&rsp, "code_changes"), 0, "{report}");
    assert!(reported(&rsp, "compiled_cycles") > 3000, "{report}");
}

#[test]
fn a_contact_first_key_does_not_create_an_empty_family_that_shadows_later_microcodes() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.set_recompiler(Some(recompiler(Check::Off)));
    // First microcode starts on a contact instruction (MFC0 from DPC), which cannot produce a node.
    let contact_first = [mfc0(1, 11), BREAK];
    let loop_a = [addiu(1, 1, 1), j(0), NOP];
    let loop_b = [addiu(2, 2, 1), j(0), NOP];
    let sequence: [&[u32]; 5] = [&contact_first, &loop_a, &loop_b, &loop_a, &loop_b];
    for (n, program) in sequence.into_iter().enumerate() {
        let at = 1000 * n as u64 + 1;
        rsp.reset(at);
        load(&mut rsp, &mut console, at, program);
        rsp.write(at, STATUS, 1, &mut console);
        rsp.run_to(at + 900, &mut console);
    }
    let report = rsp.recompiler_report().unwrap_or_default();
    assert!(report.contains("rsp_jit microcodes 2 "), "{report}");
    assert_eq!(reported(&rsp, "units_compiled_in_play"), 2, "{report}");
    assert_eq!(reported(&rsp, "found_again"), 2, "{report}");
}

#[test]
fn a_shared_prefix_does_not_shadow_an_overlay_microcode() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.set_recompiler(Some(recompiler(Check::Off)));
    // Shared dispatcher at 0x000..0x010 that jumps via JR r2 to an overlay at 0x040.
    let mut base = vec![addiu(1, 1, 1), jr(2), NOP];
    base.resize(0x10, NOP);
    let mut overlay_a = base.clone();
    overlay_a.extend([addiu(3, 3, 1), j(0x40), NOP]);
    let mut overlay_b = base.clone();
    overlay_b.extend([addiu(4, 4, 1), j(0x40), NOP]);
    // First run only the shared prefix looping on itself, so Family 0 only tracks 0x000..0x010.
    let mut stub_only = base;
    stub_only.extend([BREAK]);
    let runs: [(&[u32], u32); 5] = [
        (&stub_only, 0),
        (&overlay_a, 0x40),
        (&overlay_b, 0x40),
        (&overlay_a, 0x40),
        (&overlay_b, 0x40),
    ];
    for (n, (program, target)) in runs.into_iter().enumerate() {
        let at = 1000 * n as u64 + 1;
        rsp.reset(at);
        load(&mut rsp, &mut console, at, program);
        rsp.scalar.r[2] = target;
        rsp.write(at, STATUS, 1, &mut console);
        rsp.run_to(at + 900, &mut console);
    }
    let report = rsp.recompiler_report().unwrap_or_default();
    assert!(
        reported(&rsp, "microcodes") <= 3,
        "shared prefix shadowed overlay microcodes:\n{report}"
    );
    assert!(reported(&rsp, "found_again") >= 2, "{report}");
}

#[test]
fn a_non_wait_backward_branch_after_an_rdp_read_does_not_exit_with_contact() {
    let (mut plain, mut console) = (Rsp::new(), Console::default());
    // Reads DPC_STATUS (bus contact), then runs a backward branch that writes DMEM (unseen changes each round),
    // so it is NOT a wait loop and must clear dpc_read inline without a Stop::Contact exit.
    let program = [
        mfc0(1, 11),     // 0x00: read DPC_STATUS -> sets dpc_read
        addiu(2, 2, 1),  // 0x04
        sw(2, 0, 0),     // 0x08: unseen += 1
        bne(2, 3, -2),   // 0x0c: backward branch to 0x08 (inner loop, unseen changes -> !same)
        NOP,             // 0x10: delay slot
        addiu(4, 4, -1), // 0x14
        bne(4, 0, -7),   // 0x18: outer loop back to 0x00 (mfc0)
        NOP,             // 0x1c: delay slot
        BREAK,           // 0x20
    ];
    load(&mut plain, &mut console, 0, &program);
    plain.scalar.r[3] = 5;
    plain.scalar.r[4] = 80;
    plain.write(0, STATUS, 1, &mut console);
    let (mut fast, mut other) = (plain.clone(), console.clone());
    fast.set_recompiler(Some(recompiler(Check::Off)));
    plain.run_to(50_000, &mut console);
    fast.run_to(50_000, &mut other);
    assert!(plain == fast, "{:?}", n64_rsp_jit::difference(&plain, &fast));
    assert_eq!(console, other);
    let report = fast.recompiler_report().unwrap_or_default();
    assert_eq!(reported(&fast, "contact"), 0, "unexpected contact exits:\n{report}");
    assert!(reported(&fast, "compiled_cycles") > 500, "{report}");
}

#[test]
fn steps_after_a_bus_contact_return_to_compiled_code_instead_of_overshooting() {
    let (mut plain, mut console) = (Rsp::new(), Console::default());
    // Bus-contact write to DPC_END followed by a long straight run of scalar instructions and a loop.
    // Without returning to the JIT right after the contact step, the block interpreter would interpret all
    // 20 ADDIU steps after each MTC0 instead of running them in compiled code.
    let mut program = vec![mtc0(1, 9)];
    for _ in 0..20 {
        program.push(addiu(2, 2, 1));
    }
    program.push(addiu(3, 3, -1));
    program.push(bne(3, 0, -22));
    program.push(NOP);
    program.push(BREAK);
    load(&mut plain, &mut console, 0, &program);
    plain.scalar.r[3] = 80;
    plain.write(0, STATUS, 1, &mut console);
    let (mut fast, mut other) = (plain.clone(), console.clone());
    fast.set_recompiler(Some(recompiler(Check::Off)));
    plain.run_to(50_000, &mut console);
    fast.run_to(50_000, &mut other);
    assert!(plain == fast, "{:?}", n64_rsp_jit::difference(&plain, &fast));
    assert_eq!(console, other);
    let report = fast.recompiler_report().unwrap_or_default();
    assert!(reported(&fast, "compiled_cycles") > 1000, "{report}");
    assert!(reported(&fast, "interpreted_outside") < 300, "{report}");
}

#[test]
fn hot_code_excludes_once_asked_and_interior_keys() {
    use n64_jit::HotList;
    use n64_rsp::pipeline::Pipeline;
    use n64_rsp_jit::key;

    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.set_recompiler(Some(recompiler(Check::Off)));
    // 0x00..0x0c: cold once-run stub that jumps to a hot loop at 0x20.
    // 0x20..0x30: multi-step hot loop where 0x24 is an interior step of the node starting at 0x20.
    let mut program = vec![addiu(1, 1, 1), j(0x20), NOP];
    program.resize(8, NOP);
    program.extend([addiu(2, 2, 1), addiu(2, 2, 1), addiu(2, 2, 1), j(0x20), NOP]);
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(0, STATUS, 1, &mut console);
    // Start at 0x00 (runs once -> asked once, never compiled), then loops at 0x20 (compiled).
    rsp.run_to(1000, &mut console);
    // Also start directly at interior PC 0x24 once after a PC write so it would be seen if not filtered.
    rsp.write(1001, PC, 0x24, &mut console);
    rsp.run_to(1100, &mut console);

    let bytes = rsp.recompiler_hot_code().expect("hot code bytes");
    let hot = HotList::from_bytes(&bytes).expect("valid hot list");
    assert_eq!(hot.units.len(), 1);
    let keys = &hot.units[0].1;
    let cold_key = key::encode(0x00, &Pipeline::default()).unwrap();
    let hot_key = key::encode(0x20, &Pipeline::default()).unwrap();
    assert!(!keys.contains(&cold_key), "once-asked cold key should be excluded: {keys:?}");
    // Any key at interior PC 0x24 should be excluded as well.
    assert!(
        keys.iter().all(|&k| (k & key::PC_MASK) != 0x24),
        "interior key at 0x24 should be excluded: {keys:?}"
    );
    assert!(
        keys.iter().any(|&k| (k & key::PC_MASK) == (hot_key & key::PC_MASK)),
        "compiled hot loop key should be present: {keys:?}"
    );
}

#[test]
fn a_branch_with_a_contact_delay_slot_exits_with_contact_and_matches_the_interpreter() {
    let (mut plain, mut console) = (Rsp::new(), Console::default());
    // Loop whose backward branch has a bus-contact delay slot (MTC0 DPC_END), plus a taken/not-taken forward branch
    // whose delay slot is also a bus-contact instruction.
    let program = [
        addiu(2, 2, 1),  // 0x00
        bne(2, 3, 2),    // 0x04: taken forward to 0x10 until r2 == r3, delay slot is MTC0 DPC_END
        mtc0(1, 9),      // 0x08: contact delay slot
        addiu(4, 4, 10), // 0x0c: reached only when r2 == r3
        addiu(5, 5, 1),  // 0x10
        bne(5, 6, -6),   // 0x14: backward branch to 0x00 with contact delay slot
        mtc0(1, 9),      // 0x18: contact delay slot
        BREAK,           // 0x1c
    ];
    load(&mut plain, &mut console, 0, &program);
    plain.scalar.r[3] = 5;
    plain.scalar.r[6] = 60;
    plain.write(0, STATUS, 1, &mut console);
    for check in [Check::Lockstep, Check::Off] {
        let (mut fast, mut other) = (plain.clone(), console.clone());
        let mut ref_rsp = plain.clone();
        let mut ref_console = console.clone();
        fast.set_recompiler(Some(recompiler(check)));
        ref_rsp.run_to(50_000, &mut ref_console);
        fast.run_to(50_000, &mut other);
        assert!(ref_rsp == fast, "{check:?}: {:?}", n64_rsp_jit::difference(&ref_rsp, &fast));
        assert_eq!(ref_console, other, "{check:?}");
        if check == Check::Off {
            let report = fast.recompiler_report().unwrap_or_default();
            assert!(reported(&fast, "contact") >= 60, "{report}");
            assert_eq!(reported(&fast, "leave"), 0, "{report}");
        }
    }
}
