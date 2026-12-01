//! The caches: what is in them, what they hide, and all of CACHE.

use super::asm::*;
use super::rig::*;
use crate::cache::{DIRTY, DataCache, InstructionCache, VALID};
use crate::register;

/// CACHE's operations, for the data cache, and for the instruction cache with 1 less.
const INDEX_WRITE_BACK_INVALIDATE: u32 = 1;
const INDEX_LOAD_TAG: u32 = 5;
const INDEX_STORE_TAG: u32 = 9;
const CREATE_DIRTY_EXCLUSIVE: u32 = 13;
const HIT_INVALIDATE: u32 = 17;
const HIT_WRITE_BACK_INVALIDATE: u32 = 21;
const HIT_WRITE_BACK: u32 = 25;
const FILL: u32 = 20;

fn line() -> usize {
    DataCache::line(DATA)
}

#[test]
fn a_stored_value_stays_in_the_cache_until_its_line_is_replaced() {
    let words =
        [sw(2, 4, 1), lw(3, 4, 1), lw(4, 4, 5), NOP, lw(6, 0x2004, 1), NOP, NOP, lw(7, 4, 5)];
    let mut rig = Rig::new(&words).with(&[(1, DATA), (2, 0x1234), (5, UNCACHED)]);
    rig.bus.set_words(0x4000, &[1, 2, 3, 4]);
    rig.run_words(3);
    // The cache has it, and memory does not.
    assert_eq!((rig.cpu.register(3), rig.cpu.register(4)), (0x1234, 2));
    assert_eq!(rig.cpu.data.tags[line()], 0x4000 | VALID | DIRTY);
    rig.run_words(8);
    // The line at 0x6000 took its place. What was there went out after the read, as a whole line.
    assert_eq!(rig.cpu.register(7), 0x1234);
    let calls = rig.calls();
    assert_eq!(calls[0], Call::ReadLine(0x4000, 4));
    let replaced = calls.iter().position(|call| *call == Call::ReadLine(0x6000, 4)).unwrap();
    assert_eq!(calls[replaced + 1], Call::WriteLine(0x4000, [1, 0x1234, 3, 4]));
    assert_eq!(rig.cpu.data.tags[line()], 0x6000 | VALID);
}

#[test]
fn a_clean_line_is_replaced_without_writing_it() {
    let words = [lw(2, 0, 1), lw(3, 0x2000, 1), NOP, NOP, NOP, NOP];
    let mut rig = Rig::new(&words).with(&[(1, DATA)]);
    rig.run_words(6);
    assert_eq!(rig.calls(), [Call::ReadLine(0x4000, 4), Call::ReadLine(0x6000, 4)]);
}

#[test]
fn the_data_cache_does_not_see_what_changes_in_memory() {
    let words =
        [lw(2, 0, 1), NOP, NOP, lw(3, 0, 1), cache(HIT_INVALIDATE, 0, 1), NOP, NOP, lw(4, 0, 1)];
    let mut rig = Rig::new(&words).with(&[(1, DATA)]);
    rig.bus.set_word(0x4000, 1);
    rig.run_words(2);
    rig.bus.set_word(0x4000, 2);
    rig.run_words(8);
    assert_eq!([2, 3, 4].map(|at| rig.cpu.register(at)), [1, 1, 2]);
}

#[test]
fn one_piece_of_memory_can_be_in_two_lines() {
    // Both pages are the same memory, but bit 12 of the addresses differs. It is part of the line's number.
    let words = [sw(2, 0, 1), lw(3, 0, 4), sw(5, 0, 4), lw(6, 0, 1)];
    let mut rig = Rig::new(&words).with(&[(1, 0x4000), (4, 0x5000), (2, 7), (5, 8)]);
    rig.cpu.tlb.write(0, 0, 0x4000, [0x8000 >> 6 | 0x1F; 2]);
    rig.bus.set_word(0x8000, 1);
    rig.run_words(4);
    assert_eq!((rig.cpu.register(3), rig.cpu.register(6)), (1, 7));
    // Each is written back to the same address, from its tag and the bits below 12.
    assert_eq!(rig.cpu.data.physical(DataCache::line(0x4000)), 0x8000);
    assert_eq!(rig.cpu.data.physical(DataCache::line(0x5000)), 0x8000);
    assert_eq!(rig.cpu.data.physical(DataCache::line(0x1FF0)), 0xFF0);
}

#[test]
fn the_instruction_cache_keeps_old_instructions_until_it_is_told() {
    // A function is run, changed in memory, run again, and then run after Hit_Invalidate.
    let at = START + 0x200;
    let call = |rig: &mut Rig| {
        rig.cpu.set_register(31, START);
        rig.cpu.set_pc(at);
        rig.run_words(0);
        rig.cpu.register(2)
    };
    let invalidate = |operation: u32, address: u64| {
        let mut rig = Rig::new(&[cache(operation, 0, 1)]).with(&[(1, address)]);
        rig.bus.set_words(PROGRAM + 0x200, &[jr(31), addiu(2, 0, 1)]);
        assert_eq!(call(&mut rig), 1);
        rig.bus.set_words(PROGRAM + 0x200, &[jr(31), addiu(2, 0, 2)]);
        assert_eq!(call(&mut rig), 1);
        rig.cpu.set_pc(START);
        rig.run_words(1);
        call(&mut rig)
    };
    // Hit_Invalidate, Index_Invalidate, and Fill.
    assert_eq!(invalidate(16, at), 2);
    assert_eq!(invalidate(0, at), 2);
    assert_eq!(invalidate(FILL, at), 2);
    // An index operation finds the same line by another address. A hit operation does not.
    assert_eq!(invalidate(16, at + 0x4000), 1);
    assert_eq!(invalidate(0, at + 0x4000), 2);
    // The data cache's operations do not matter.
    assert_eq!(invalidate(17, at), 1);
}

#[test]
fn the_next_instruction_is_fetched_before_a_store_could_change_it() {
    // This runs without the cache, and changes the instruction after the next one, and then the next one.
    for (target, expected) in [(8, 1), (12, 2)] {
        let words = [NOP, sw(3, target, 1), addiu(2, 0, 1), addiu(2, 0, 1), NOP, NOP];
        let mut rig = Rig::new(&words);
        let base = START + 0x2000_0000;
        rig = rig.with(&[(1, base), (3, u64::from(addiu(2, 0, 2)))]);
        rig.cpu.set_pc(base);
        let last = if target == 8 { base + 12 } else { base + 16 };
        rig.run_to(last);
        assert_eq!(rig.cpu.register(2), expected, "{target}");
    }
}

/// Runs one CACHE on a line of the data cache with a tag, and gives the line's tag and the calls.
fn on_line(operation: u32, address: u64, tag: u32) -> (u32, Vec<Call>) {
    let mut rig = Rig::new(&[cache(operation, 0, 1), NOP]).with(&[(1, address)]);
    rig.cpu.data.tags[line()] = tag;
    *rig.cpu.data.line_mut(line()) = [1, 2, 3, 4];
    rig.run_words(20);
    (rig.cpu.data.tags[line()], rig.calls())
}

#[test]
fn operations_on_the_data_cache_write_back_and_change_states() {
    let dirty = 0x8000 | VALID | DIRTY;
    let clean = 0x8000 | VALID;
    let write = vec![Call::WriteLine(0x8000, [1, 2, 3, 4])];
    let hit = 0xFFFF_FFFF_8000_8000;
    // An index operation uses the tag's address, and any address for the index.
    for address in [hit, DATA] {
        let operation = INDEX_WRITE_BACK_INVALIDATE;
        assert_eq!(on_line(operation, address, dirty), (0x8000, write.clone()));
        assert_eq!(on_line(operation, address, clean), (0x8000, vec![]));
        assert_eq!(on_line(operation, address, 0x8000 | DIRTY), (0x8000, vec![]));
    }
    for (operation, after_dirty, after_clean, calls) in [
        (HIT_INVALIDATE, 0x8000, 0x8000, vec![]),
        (HIT_WRITE_BACK_INVALIDATE, 0x8000, 0x8000, write.clone()),
        (HIT_WRITE_BACK, clean, clean, write.clone()),
    ] {
        assert_eq!(on_line(operation, hit, dirty), (after_dirty, calls));
        assert_eq!(on_line(operation, hit, clean), (after_clean, vec![]));
        // Nothing happens to a line with another address, and to one that is not valid.
        assert_eq!(on_line(operation, DATA, dirty), (dirty, vec![]));
        assert_eq!(on_line(operation, hit, 0x8000), (0x8000, vec![]));
    }
    // The line gets this address without reading it, and is dirty.
    let operation = CREATE_DIRTY_EXCLUSIVE;
    assert_eq!(on_line(operation, DATA, dirty), (0x4000 | VALID | DIRTY, write));
    assert_eq!(on_line(operation, DATA, clean), (0x4000 | VALID | DIRTY, vec![]));
    assert_eq!(on_line(operation, hit, dirty), (dirty, vec![]));
    assert_eq!(on_line(operation, hit, clean), (dirty, vec![]));
}

#[test]
fn tags_are_stored_and_loaded_with_their_states() {
    for (cache_number, state, tag, loaded) in [
        (1, 0b11, VALID | DIRTY, 0b11),
        (1, 0b10, VALID, 0b11),
        (1, 0b00, 0, 0b00),
        (0, 0b10, VALID, 0b10),
        (0, 0b00, 0, 0b00),
    ] {
        let (store, load) = (INDEX_STORE_TAG - 1 + cache_number, INDEX_LOAD_TAG - 1 + cache_number);
        let mut rig = Rig::new(&[cache(store, 0, 1), NOP, cache(load, 0, 1), NOP]);
        rig = rig.with(&[(1, DATA)]).with_system(register::TAG_LO, 0x1_2345 << 8 | state << 6);
        rig.run_words(1);
        let tags = if cache_number == 1 {
            rig.cpu.data.tags[line()]
        } else {
            rig.cpu.code.tags[InstructionCache::line(DATA)]
        };
        assert_eq!(tags, 0x1234_5000 | tag);
        rig.cpu.set_system(register::TAG_LO, 0);
        rig.run_words(3);
        assert_eq!(rig.cpu.system(register::TAG_LO), 0x1_2345 << 8 | loaded << 6);
    }
}

#[test]
fn a_line_of_instructions_can_be_written_back() {
    let address = START + 0x200;
    let mut rig = Rig::new(&[cache(24, 0, 1), NOP]).with(&[(1, address)]);
    let line = InstructionCache::line(address);
    *rig.cpu.code.line_mut(line) = [1, 2, 3, 4, 5, 6, 7, 8];
    let mut miss = rig.clone();
    miss.run_words(20);
    assert_eq!(miss.calls(), []);
    rig.cpu.code.tags[line] = PROGRAM | VALID;
    rig.run_words(30);
    let to = PROGRAM + 0x200;
    let calls = [Call::WriteLine(to, [1, 2, 3, 4]), Call::WriteLine(to + 16, [5, 6, 7, 8])];
    assert_eq!(rig.calls(), calls);
}

#[test]
fn operations_that_do_not_exist_do_nothing() {
    for operation in (0..32).filter(|at| at & 2 != 0 || [12, 28, 29].contains(at)) {
        let mut rig = Rig::new(&[cache(operation, 0, 1), NOP]).with(&[(1, DATA)]);
        rig.run_words(0);
        let before = rig.cpu.clone();
        rig.run_words(2);
        assert_eq!((&rig.cpu.data, &rig.cpu.code), (&before.data, &before.code));
        assert_eq!(rig.calls(), []);
    }
}

#[test]
fn k0_turns_the_caches_off_for_kseg0() {
    let mut rig = Rig::new(&[lw(2, 0, 1), NOP]).with(&[(1, DATA)]);
    rig = rig.with_system(register::CONFIG, 2);
    rig.run_words(1);
    assert!(rig.calls().iter().all(|call| matches!(call, Call::Read(_, _))));
    assert!(rig.calls().contains(&Call::Read(0x4000, crate::Size::Word)));
}

#[test]
fn with_its_set_a_jump_always_reads_its_line_again() {
    for (its, reads) in [(0, 0), (1 << 24, 2)] {
        let words = [beq(0, 0, 10), NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP, NOP];
        let mut rig = Rig::new(&words).with_system(register::STATUS, STATUS | its);
        rig.run_words(12);
        // The start of the program, and the branch. Lines that follow each other are not read again.
        assert_eq!(rig.calls().len(), reads);
    }
}
