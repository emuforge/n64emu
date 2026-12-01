//! How long things take. What the manual gives is named with its section. Where it has no number, the test says what the
//! processor does here, so that a change of a guess is seen.

use super::asm::*;
use super::rig::*;
use crate::cache::{DataCache, VALID};
use crate::timing::{self, to_sclock};
use crate::{AFTER_ANSWER, BEHIND, Size, register};

const GENERAL: u64 = 0xFFFF_FFFF_8000_0180;
const S: u32 = 16;
const D: u32 = 17;

/// Registers for what follows: 1 has cached data that is in the cache, and 2 uncached data.
fn ready(mut rig: Rig) -> Rig {
    rig.cpu.data.tags[DataCache::line(DATA)] = 0x4000 | VALID;
    rig.with(&[(1, DATA), (2, UNCACHED), (3, 5), (4, 7)])
}

/// How many cycles more than one each some instructions need that are in the cache, with their data.
#[track_caller]
fn more(program: &[u32]) -> u64 {
    extra(program, ready)
}

#[test]
fn instructions_that_are_in_the_cache_need_one_cycle() {
    let program = [addiu(5, 3, 1), lw(6, 0, 1), NOP, sw(6, 4, 1), addu(7, 5, 6), NOP];
    assert_eq!(more(&program), 0);
    // A branch and its delay slot too (3.2.3).
    assert_eq!(more(&[beq(0, 0, 1), NOP, NOP]), 0);
}

#[test]
fn multiplications_and_divisions_need_the_cycles_of_table_3_12() {
    for (function, cycles) in
        [(0x18, 5), (0x19, 5), (0x1A, 37), (0x1B, 37), (0x1C, 8), (0x1D, 8), (0x1E, 69), (0x1F, 69)]
    {
        assert_eq!(more(&[special(function, 3, 4, 0, 0)]), cycles - 1, "{function:X}");
        // The result can be read at once (figure 4-15).
        let read = [special(function, 3, 4, 0, 0), special(0x12, 0, 0, 5, 0)];
        assert_eq!(more(&read), cycles - 1, "{function:X}");
    }
}

#[test]
fn using_what_a_load_gives_in_the_next_instruction_needs_one_cycle_more() {
    // 4.6.5. First those that use it, and then those that do not.
    for user in [
        addu(6, 5, 3),
        addu(6, 3, 5),
        addiu(6, 5, 1),
        special(0, 0, 5, 6, 3),
        bne(5, 5, 1),
        imm(6, 5, 0, 1),
        regimm(0, 5, 1),
        special(0x11, 5, 0, 0, 0),
        special(0x18, 5, 3, 0, 0),
        mtc0(5, register::EPC),
        cop(1, 4, 5, 0),
    ] {
        let alone = more(&[user]);
        assert_eq!(more(&[lw(5, 0, 1), user]), alone + 1, "{user:X}");
        assert_eq!(more(&[lw(5, 0, 1), NOP, user]), alone, "{user:X}");
    }
    // Stores have it in EX too, as data and as an address (4.4).
    assert_eq!(more(&[lw(5, 0, 1), sw(5, 4, 1)]), 1);
    for user in [addiu(5, 3, 1), addu(5, 3, 4), lui(5, 1), NOP, mfc0(5, register::EPC)] {
        assert_eq!(more(&[lw(5, 0, 1), user]), 0, "{user:X}");
    }
    // Register 0 is never waited for.
    assert_eq!(more(&[lw(0, 0, 1), addu(6, 0, 0)]), 0);
    // It is the same for what is read from CP0. This is a guess.
    assert_eq!(more(&[mfc0(5, register::EPC), addu(6, 5, 3)]), 1);
}

#[test]
fn a_load_that_is_not_aligned_needs_one_cycle_more_than_one_that_is() {
    // 1.4.4: LWL and LWR of the same register do not wait for each other.
    assert_eq!(more(&[imm(0x22, 1, 5, 1), imm(0x26, 1, 5, 4)]), 0);
    assert_eq!(more(&[imm(0x1A, 1, 5, 1), imm(0x1B, 1, 5, 8)]), 0);
    // The next instruction waits as ever.
    assert_eq!(more(&[imm(0x22, 1, 5, 1), imm(0x26, 1, 5, 4), addu(6, 5, 5)]), 1);
}

#[test]
fn the_data_cache_is_busy_for_one_cycle_after_a_store() {
    // 3.2.1 and 4.6.7.
    for store in [sw(3, 0, 1), sd(3, 0, 1), imm(0x2A, 1, 3, 1)] {
        assert_eq!(more(&[store, lw(5, 4, 1)]), 1);
        assert_eq!(more(&[store, NOP, lw(5, 4, 1)]), 0);
        assert_eq!(more(&[store, store, store]), 2);
    }
    // Each load is right after a store, and no store is.
    assert_eq!(more(&[sw(3, 0, 1), lw(0, 0, 1), sw(3, 0, 1), lw(0, 0, 1)]), 2);
}

/// Runs some instructions after up to 5 that do nothing, so that they start at all times to SClock. `check` gets the time at
/// which the first one is in DC, how many cycles more than usual all needed, and what the bus got.
fn at_all_times(
    program: &[u32],
    setup: impl Fn(Rig) -> Rig,
    check: impl Fn(u64, u64, &[(u64, Call)]),
) {
    for before in 0..6 {
        let words = [&vec![NOP; before], program, &[NOP, NOP]].concat();
        let mut rig = setup(Rig::new(&words));
        let first = rig.run_words(before as u64);
        let all = rig.run_words(words.len() as u64) - first;
        check(first, all - (words.len() - before) as u64, &rig.bus.calls);
    }
}

#[test]
fn a_miss_waits_for_the_rows_of_tables_11_1_and_11_2() {
    // With the bus's waits: 20 for a word, 30 for a line of data, and 40 for one of instructions.
    let turn = |from: u64| from + 2 + to_sclock(from + 2) + 2;
    let cold = |rig: Rig| rig.with(&[(1, DATA), (2, UNCACHED)]);
    at_all_times(&[lw(5, 8, 1)], cold, |first, more, calls| {
        assert_eq!(calls, [(turn(first), Call::ReadLine(0x4000, 4))]);
        assert_eq!(more, turn(first) + 30 + 1 - first);
    });
    // One more to use it (figure 4-17).
    at_all_times(&[lw(5, 8, 1), addu(6, 5, 5)], cold, |first, more, _| {
        assert_eq!(more, turn(first) + 30 + 1 - first + 1);
    });
    // A store waits for the whole line (4.6.7). The other two words need 3 cycles, which is a guess.
    at_all_times(&[sw(5, 8, 1)], cold, |first, more, _| {
        assert_eq!(more, turn(first) + 30 + 3 + 1 - first);
    });
    // Without the cache, it is the same (a guess).
    at_all_times(&[lw(5, 8, 2)], cold, |first, more, calls| {
        assert_eq!(calls, [(turn(first), Call::Read(0x4008, Size::Word))]);
        assert_eq!(more, turn(first) + 20 + 1 - first);
    });
    // An instruction's wait begins when the one before it is in EX, a cycle after the one before that was in DC.
    for later in 0..6 {
        let mut rig = Rig::new(&[NOP; 24]);
        rig.cpu.code.tags[crate::cache::InstructionCache::line(START + 32)] = 0;
        rig.cpu.now += later;
        let before = rig.run_words(6);
        let end = rig.run_words(7);
        let at = turn(before + 1);
        assert_eq!(rig.bus.calls, [(at, Call::ReadLine(PROGRAM + 32, 8))]);
        assert_eq!(end, at + 40 + 1);
    }
}

#[test]
fn the_stall_of_tables_11_1_and_11_2_is_5_cycles_and_1_or_2_for_sclock() {
    // Without the bus's own time. All 3 places in the pattern come up, and only the first needs 2 cycles.
    let mut stalls = Vec::new();
    for later in 0..6 {
        let mut rig = ready(Rig::new(&[NOP, lw(5, 0, 1), NOP]));
        rig.cpu.data.tags = [0; 512];
        rig.bus.waits = [0; 5];
        rig.cpu.now += later;
        let start = rig.run_words(1);
        stalls.push((start % 3, rig.run_words(2) - start - 1));
    }
    stalls.sort_unstable();
    stalls.dedup();
    assert_eq!(stalls, [(0, 6), (1, 7), (2, 6)]);
    assert_eq!([0, 1, 2, 3].map(to_sclock), [2, 1, 1, 2]);
}

#[test]
fn the_pipeline_goes_on_before_the_second_half_of_a_line_has_come() {
    // 11.3.2. The first doubleword comes, and 3 cycles later the second one, which is a guess.
    let cold = |rig: Rig| rig.with(&[(1, DATA), (2, UNCACHED)]);
    let alone = extra(&[lw(5, 0, 1)], cold);
    // Another access to the line waits until it is complete. It is in DC 1, 2 or 3 cycles after the first.
    assert_eq!(extra(&[lw(5, 0, 1), lw(6, 8, 1)], cold), alone + 2);
    assert_eq!(extra(&[lw(5, 0, 1), NOP, lw(6, 8, 1)], cold), alone + 1);
    assert_eq!(extra(&[lw(5, 0, 1), NOP, NOP, lw(6, 8, 1)], cold), alone);
    // Another line does not.
    let both = |rig: Rig| ready(rig).with(&[(1, DATA + 0x100), (4, DATA)]);
    assert_eq!(extra(&[lw(5, 0, 1), lw(6, 8, 4)], both), extra(&[lw(5, 0, 1)], both));
    // And the bus is only free after it.
    let mut rig = cold(Rig::new(&[lw(5, 0, 1), lw(6, 16, 1), NOP]));
    rig.bus.waits[2] = 1;
    rig.run_words(3);
    let [(first, _), (second, _)] = rig.bus.calls[..] else { panic!() };
    assert!(second >= first + 1 + 3);
}

#[test]
fn ex_goes_on_while_dc_and_rf_wait() {
    // 4.6.1 and 4.7.3: the longer of two waits counts, and not both.
    let ddiv = special(0x1E, 3, 4, 0, 0);
    let mult = special(0x18, 3, 4, 0, 0);
    let cold = |rig: Rig| rig.with(&[(1, DATA), (3, 9), (4, 2)]);
    let miss = extra(&[lw(5, 0, 1)], cold);
    assert!((30..60).contains(&miss));
    assert_eq!(extra(&[lw(5, 0, 1), mult], cold), miss);
    assert_eq!(extra(&[lw(5, 0, 1), ddiv], cold), 68);
    // But not if EX needs what is loaded: then it begins after the interlock (figure 4-17).
    assert_eq!(extra(&[lw(3, 0, 1), mult], cold), miss + 1 + 4);

    // RF waits for the next line while the last instruction of this one is in EX.
    let next_line = |last: &[u32]| {
        let words = [&vec![NOP; 8 - last.len()], last, &[NOP; 4]].concat();
        let mut rig = ready(Rig::new(&words));
        rig.cpu.code.tags[crate::cache::InstructionCache::line(START + 32)] = 0;
        rig.run_words(0);
        let start = rig.cpu.now();
        rig.run_words(12) - start - 12
    };
    let fetch = next_line(&[NOP]);
    assert!((45..48).contains(&fetch));
    assert_eq!(next_line(&[mult]), fetch);
    assert_eq!(next_line(&[ddiv]), 68);
    // The interlock does too, and what is left of it is nothing.
    assert_eq!(next_line(&[lw(5, 0, 1), addu(6, 5, 5)]), fetch);
    // After the interlock, EX has one cycle less to go on in.
    assert_eq!(next_line(&[lw(5, 0, 1), special(0x1E, 5, 4, 0, 0)]), 69);
    // RF begins to wait when DC is done, so both of these count.
    let words = [NOP, NOP, NOP, NOP, NOP, NOP, lw(5, 0, 1), NOP, NOP, NOP];
    let mut rig = cold(Rig::new(&words));
    rig.cpu.code.tags[crate::cache::InstructionCache::line(START + 32)] = 0;
    let start = rig.run_words(0);
    let both = rig.run_words(10) - start - 10;
    // The fetch comes first here, as it is the next instruction's, and the load's miss comes after it.
    assert!(both >= miss + fetch - 2);
}

#[test]
fn the_micro_tlb_has_two_pages_and_needs_3_cycles_for_another() {
    // 4.6.2 and 1.5.1. Three pages of 4 KB, each with one jump to the next one.
    let mut rig = Rig::new(&[]);
    for page in 0..3u32 {
        rig.bus.set_words(0x2_0000 + page * 0x1000, &[special(8, 10 + page, 0, 0, 0), NOP]);
    }
    rig.cpu.tlb.write(0, 0, 0x2_0000, [0x2_0000 >> 6 | 0x1F, 0x2_1000 >> 6 | 0x1F]);
    rig.cpu.tlb.write(1, 0, 0x2_2000, [0x2_2000 >> 6 | 0x1F; 2]);
    let time = |rig: &mut Rig, pages: [u64; 4]| {
        let mut rig = rig.clone();
        for page in 0..3 {
            rig.warm(0x2_0000 + 0x1000 * page, 8);
        }
        // Once to fill it, and then again, from the first page to the second.
        for at in 0..3 {
            rig.cpu.set_register(10 + pages[at] as usize, 0x2_0000 + pages[at + 1] * 0x1000);
        }
        rig.cpu.set_pc(0x2_0000);
        rig.run_to(0x2_0000 + pages[1] * 0x1000);
        let start = rig.cpu.now();
        rig.run_to(0x2_0000 + pages[2] * 0x1000);
        rig.cpu.now() - start
    };
    // From page 1 back to page 0, which is still there. Then to page 2, which is not.
    assert_eq!(time(&mut rig, [0, 1, 0, 1]), 2);
    assert_eq!(time(&mut rig, [0, 1, 2, 0]), 5);
}

#[test]
fn an_exception_needs_5_cycles_and_eret_2() {
    // 2 for the exception (4.7), and 3 to fill the pipeline again, as DC is the fourth stage (4.1).
    for (word, value) in [(SYSCALL, 0), (special(0x20, 3, 3, 5, 0), 0x7FFF_FFFF)] {
        let mut rig = Rig::new(&[NOP, word]).with(&[(3, value)]);
        rig.warm(GENERAL, 8);
        let start = rig.run_words(1);
        assert_eq!(rig.run_to(GENERAL) - start, 1 + 5);
    }
    let mut rig = Rig::new(&[NOP, ERET, NOP, NOP, NOP, NOP, NOP]);
    rig = rig.with_system(register::EPC, START + 16).with_system(register::STATUS, STATUS | 2);
    let start = rig.run_words(1);
    assert_eq!(rig.run_words(4) - start, 1 + 2);
}

#[test]
fn an_interrupt_is_taken_after_the_cycles_in_ex() {
    for (word, cycles) in [(NOP, 1), (special(0x1E, 3, 4, 0, 0), 69)] {
        let mut rig = Rig::new(&[NOP, word, NOP]).with_system(register::STATUS, STATUS | 0xFF01);
        rig.warm(GENERAL, 8);
        let start = rig.run_words(1);
        rig.bus.pins = 1;
        assert_eq!(rig.run_to(GENERAL) - start, cycles + 5);
        assert_eq!(rig.cpu.system(register::EPC), START + 4);
    }
}

#[test]
fn cache_needs_one_cycle_more_but_for_reading_a_data_tag() {
    // All of this is a guess (4.6.8 has no numbers).
    for (operation, cycles) in [(0, 1), (4, 1), (8, 1), (16, 1), (5, 0), (9, 1), (17, 1), (13, 1)] {
        assert_eq!(more(&[NOP, cache(operation, 0x100, 1), NOP]), cycles, "{operation}");
    }
    // Writing back a line does not wait for memory.
    let dirty = |rig: Rig| {
        let mut rig = ready(rig);
        rig.cpu.data.tags[DataCache::line(DATA)] |= crate::cache::DIRTY;
        rig
    };
    assert_eq!(extra(&[cache(21, 0, 1)], dirty), 1);
}

#[test]
fn stores_without_the_cache_only_wait_when_the_write_buffer_is_full() {
    // 4.9: it has 4 doublewords. The bus needs 10 cycles for each.
    let store = |offset| sw(3, offset, 2);
    for count in 1..5 {
        assert_eq!(more(&(0..count).map(|at| store(4 * at)).collect::<Vec<_>>()), 0);
    }
    let five: Vec<u32> = (0..6).map(|at| store(4 * at)).collect();
    for before in 0..3 {
        let words = [&vec![NOP; before], &five[..], &[NOP; 80]].concat();
        let mut rig = ready(Rig::new(&words));
        let start = rig.run_words(before as u64);
        let first = timing::write(start);
        let end = rig.run_words(before as u64 + 5);
        // The fifth one gets the first one's place when the bus is done with it, and is in DC until then.
        assert_eq!(end, first + 10 + 1);
        rig.run_words(words.len() as u64);
        let times: Vec<u64> = rig.bus.calls.iter().map(|&(at, _)| at).collect();
        assert_eq!(times, (0..6).map(|at| first + 10 * at).collect::<Vec<_>>());
    }
}

#[test]
fn a_read_waits_for_the_writes_before_it_but_not_for_its_own_line() {
    let mut rig = ready(Rig::new(&[sw(3, 0, 2), sw(3, 4, 2), lw(5, 8, 2), NOP]));
    let start = rig.run_words(0);
    let end = rig.run_words(3);
    let write = timing::write(start);
    assert_eq!(
        rig.bus.calls.iter().map(|call| call.0).collect::<Vec<_>>(),
        [write, write + 10, write + 20]
    );
    assert_eq!(end, write + 20 + 20 + 1 + 1);
    // 12.4.1 and 12.5.2: a dirty line goes out after the whole new line has come.
    let mut rig = ready(Rig::new(&[lw(5, 0x2000, 1), NOP, NOP, NOP, NOP, NOP, NOP]));
    rig.cpu.data.tags[DataCache::line(DATA)] |= crate::cache::DIRTY;
    rig.run_words(6);
    let [(read, Call::ReadLine(0x6000, 4)), (write, Call::WriteLine(0x4000, _))] =
        rig.bus.calls[..]
    else {
        panic!("{:?}", rig.bus.calls)
    };
    assert_eq!(write, read + 30 + 3);
}

#[test]
fn a_write_can_be_as_far_behind_as_lib_rs_says_and_the_time_as_far_past_the_stop() {
    let ddiv = special(0x1E, 3, 4, 0, 0);
    let (mut behind, mut past) = (0, 0);
    for nops in 0..8 {
        let words = [&[sw(3, 0, 2)][..], &vec![NOP; nops], &[ddiv, NOP, NOP]].concat();
        let mut rig = ready(Rig::new(&words));
        rig.run_words(0);
        while rig.bus.calls.is_empty() {
            let now = rig.cpu.now();
            rig.step();
            // The write is made when the processor has come to the time before this step.
            if let Some(&(at, _)) = rig.bus.calls.first() {
                behind = behind.max(now - at);
            }
            past = past.max(rig.cpu.now() - (now + 1));
        }
    }
    assert_eq!((behind, past), (BEHIND, BEHIND));
}

#[test]
fn the_time_can_be_as_far_past_the_stop_after_an_answer_as_lib_rs_says() {
    // A store misses, and then the instruction after the next one is in a page that is not in the micro-TLB, and not in the cache.
    let mut past = 0;
    for before in 0..6 {
        let mut rig = Rig::new(&[]);
        rig.bus.set_words(0x5FF8, &[sw(3, 0, 1), NOP, NOP, NOP]);
        rig.cpu.tlb.write(0, 0, 0x6000, [0x4000 >> 6 | 0x1F, 0x5000 >> 6 | 0x1F]);
        rig.cpu.tlb.write(1, 0, 0x8000, [0x8000 >> 6 | 0x1F; 2]);
        rig.warm(START, 1);
        let mut rig = rig.with(&[(1, DATA)]);
        rig.cpu.set_pc(0x7FF8 - 4 * before);
        rig.run_to(0x7FF8);
        // Where the store's turn is, and from there, a stop right after it.
        let mut first = rig.clone();
        first.run_to(0x7FFC);
        let at = first.bus.calls.iter().find(|call| call.1 == Call::ReadLine(0x4000, 4)).unwrap().0;
        rig.cpu.run(&mut rig.bus, at + 1);
        past = past.max(rig.cpu.now() - (at + 1));
    }
    assert_eq!(past, 30 + AFTER_ANSWER);
}

#[test]
fn floating_point_instructions_need_the_cycles_of_7_5_6() {
    let single = |value: f32| u64::from(value.to_bits());
    let double = f64::to_bits;
    let float_more = |word: u32, fs: u64, ft: u64| {
        extra(&[word], |mut rig| {
            rig.cpu.set_float(2, fs);
            rig.cpu.set_float(4, ft);
            rig
        }) + 1
    };
    let (a, b) = (single(1.5), single(2.5));
    for (word, cycles) in [
        (float(S, 0, 2, 4, 6), 3),
        (float(S, 1, 2, 4, 6), 3),
        (float(S, 2, 2, 4, 6), 5),
        (float(S, 3, 2, 4, 6), 29),
        (float(S, 4, 2, 0, 6), 29),
        (float(S, 5, 2, 0, 6), 1),
        (float(S, 6, 2, 0, 6), 1),
        (float(S, 7, 2, 0, 6), 1),
        (float(S, 33, 2, 0, 6), 1),
        (float(S, 12, 2, 0, 6), 5),
        (float(S, 36, 2, 0, 6), 5),
        (float(S, 37, 2, 0, 6), 5),
        (float(20, 32, 2, 0, 6), 5),
        (float(20, 33, 2, 0, 6), 5),
        (float(S, 50, 2, 4, 0), 1),
    ] {
        assert_eq!(float_more(word, a, b), cycles, "{word:X}");
    }
    let (a, b) = (double(1.5), double(2.5));
    for (word, cycles) in [
        (float(D, 0, 2, 4, 6), 3),
        (float(D, 2, 2, 4, 6), 8),
        (float(D, 3, 2, 4, 6), 58),
        (float(D, 4, 2, 0, 6), 58),
        (float(D, 7, 2, 0, 6), 1),
        (float(D, 32, 2, 0, 6), 2),
        (float(D, 8, 2, 0, 6), 5),
        (float(D, 60, 2, 4, 0), 1),
    ] {
        assert_eq!(float_more(word, a, b), cycles, "{word:X}");
    }
    // Those that end early need 2. A power of two only matters to MUL.
    let infinite = single(f32::INFINITY);
    for (word, fs, ft, cycles) in [
        (float(S, 0, 2, 4, 6), 0, single(1.5), 2),
        (float(S, 1, 2, 4, 6), single(1.5), infinite, 2),
        (float(S, 0, 2, 4, 6), single(2.0), single(1.5), 3),
        (float(S, 2, 2, 4, 6), single(1.5), single(-0.5), 2),
        (float(S, 2, 2, 4, 6), single(1.5), 0, 2),
        (float(S, 3, 2, 4, 6), 0, single(1.5), 2),
        (float(S, 3, 2, 4, 6), single(1.5), single(2.0), 29),
        (float(S, 3, 2, 4, 6), single(1.5), infinite, 2),
        (float(S, 4, 2, 0, 6), 0, 0, 2),
        (float(D, 4, 2, 0, 6), double(f64::INFINITY), 0, 2),
        (float(S, 36, 2, 0, 6), 0, 0, 2),
        (float(20, 32, 2, 0, 6), 0, 0, 2),
        (float(21, 33, 2, 0, 6), 5, 0, 5),
    ] {
        assert_eq!(float_more(word, fs, ft), cycles, "{word:X} of {fs:X} and {ft:X}");
    }
    assert!(timing::is_trivial_long(1 << 55) && timing::is_trivial_long(1 << 63));
    assert!(!timing::is_trivial_long((1 << 55) - 1) && !timing::is_trivial_long(u64::MAX << 55));
}

#[test]
fn using_a_floating_point_result_in_the_next_instruction_needs_one_cycle_more() {
    // 7.5.6: it is not bypassed from EX. LWC1 and LDC1 are like it, and moves from the general registers are not.
    let neg = float(S, 7, 2, 0, 6);
    for (first, user) in [
        (neg, float(S, 7, 6, 0, 8)),
        (neg, float(S, 50, 4, 6, 0)),
        (neg, imm(0x39, 1, 6, 0)),
        (neg, cop(1, 0, 5, 6)),
        // With FR = 0, this is the upper half of it.
        (neg, cop(1, 0, 5, 7)),
        (imm(0x31, 1, 6, 0), float(S, 7, 6, 0, 8)),
        (imm(0x35, 1, 6, 0), float(D, 7, 6, 0, 8)),
        (float(S, 50, 2, 4, 0), cop(1, 8, 1, 0) | 1),
    ] {
        assert_eq!(more(&[first, user]), 1, "{first:X} and {user:X}");
        assert_eq!(more(&[first, NOP, user]), 0, "{first:X} and {user:X}");
    }
    assert_eq!(more(&[neg, float(S, 7, 2, 0, 8)]), 0);
    assert_eq!(more(&[neg, cop(1, 8, 1, 0) | 1]), 0);
    assert_eq!(more(&[cop(1, 4, 0, 6), float(S, 7, 6, 0, 8)]), 0);
    assert_eq!(more(&[cop(1, 0, 5, 2), addu(6, 5, 5)]), 0);
}

#[test]
fn count_goes_up_with_every_second_cycle() {
    let words = [NOP; 20];
    let mut rig = Rig::new(&words);
    let start = rig.run_words(0);
    let count = rig.cpu.system(register::COUNT);
    for word in 0..20 {
        let now = rig.run_words(word);
        assert_eq!(rig.cpu.system(register::COUNT), count + now / 2 - start / 2);
    }
}
