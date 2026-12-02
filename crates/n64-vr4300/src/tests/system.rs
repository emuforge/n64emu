//! CP0's registers, the TLB, and the address spaces.

use super::asm::*;
use super::rig::*;
use crate::register;
use crate::space::{Mode, Segment, Space};
use crate::tlb::Found;

const GENERAL: u64 = 0xFFFF_FFFF_8000_0180;

#[test]
fn registers_of_cp0_keep_the_bits_that_can_be_written() {
    // What is read after all bits were set, and after all were cleared.
    let cases: &[(usize, u64, u64)] = &[
        (register::INDEX, 0xFFFF_FFFF_8000_003F, 0),
        (register::ENTRY_LO0, 0x03FF_FFFF, 0),
        (register::ENTRY_LO1, 0x03FF_FFFF, 0),
        (register::CONTEXT, 0xFFFF_FFFF_FF80_0000, 0),
        (register::PAGE_MASK, 0x01FF_E000, 0),
        (register::WIRED, 0x3F, 0),
        (register::BAD_VADDR, 0, 0),
        (register::ENTRY_HI, 0xC000_00FF_FFFF_E0FF, 0),
        (register::COMPARE, u64::MAX, 0),
        (register::STATUS, 0xFFFF_FFFF_FF57_FFFF, 0),
        (register::CAUSE, 0x300, 0),
        (register::EPC, u64::MAX, 0),
        (register::PRID, 0x0B10, 0x0B10),
        (register::CONFIG, 0x7F06_E46F, 0x7006_6460),
        (register::LL_ADDR, u64::MAX, 0),
        (register::WATCH_LO, 0xFFFF_FFFF_FFFF_FFFB, 0),
        (register::WATCH_HI, 0xF, 0),
        (register::XCONTEXT, 0xFFFF_FFFE_0000_0000, 0),
        (register::PARITY_ERROR, 0xFF, 0),
        (register::CACHE_ERROR, 0, 0),
        (register::TAG_LO, 0x0FFF_FFC0, 0),
        (register::TAG_HI, 0, 0),
        (register::ERROR_EPC, u64::MAX, 0),
        (7, 0, 0),
        (21, 0, 0),
        (31, 0, 0),
    ];
    for &(number, set, cleared) in cases {
        let mut rig = Rig::new(&[]);
        rig.cpu.set_system(number, u64::MAX);
        assert_eq!(rig.cpu.system(number), set, "register {number}");
        rig.cpu.set_system(number, 0);
        assert_eq!(rig.cpu.system(number), cleared, "register {number}");
    }
}

#[test]
fn moves_to_and_from_cp0_have_32_or_64_bits() {
    let epc = register::EPC;
    let value = 0x1234_5678_9ABC_DEF0;
    for (write, read, expected) in [
        (cop(0, 5, 1, epc as u32), cop(0, 1, 2, epc as u32), value),
        (cop(0, 5, 1, epc as u32), mfc0(2, epc), 0xFFFF_FFFF_9ABC_DEF0),
        (mtc0(1, epc), cop(0, 1, 2, epc as u32), 0xFFFF_FFFF_9ABC_DEF0),
    ] {
        let mut rig = Rig::new(&[write, NOP, NOP, read]).with(&[(1, value)]);
        rig.run_words(4);
        assert_eq!(rig.cpu.register(2), expected);
    }
}

#[test]
fn what_mtc0_writes_is_there_for_the_next_instruction() {
    // As Count was on the owner's console (n64-bench/console/m2-2026-12-01.txt)
    let wired = register::WIRED;
    let words = [mtc0(1, wired), mfc0(2, wired), mfc0(3, wired), NOP];
    let mut rig = Rig::new(&words).with(&[(1, 9)]);
    rig.run_words(4);
    assert_eq!((rig.cpu.register(2), rig.cpu.register(3)), (9, 9));
    let count = register::COUNT;
    let words = [mtc0(0, count), mfc0(2, count), NOP];
    let mut rig = Rig::new(&words).with_system(count, 0x1234_5678);
    rig.run_words(3);
    assert_eq!(rig.cpu.register(2), 0);
    // One after the other, each in its time.
    let [epc, error] = [register::EPC, register::ERROR_EPC];
    let words =
        [mtc0(1, epc), mtc0(2, epc), mtc0(1, error), mfc0(3, epc), mfc0(4, epc), mfc0(5, error)];
    let mut rig = Rig::new(&words).with(&[(1, 1), (2, 2)]);
    rig.run_words(6);
    assert_eq!([3, 4, 5].map(|at| rig.cpu.register(at)), [2, 2, 1]);
    // An exception comes after it, also that of the next instruction.
    let words = [mtc0(1, epc), SYSCALL];
    let mut rig = Rig::new(&words).with(&[(1, 1)]);
    rig.run_to(GENERAL);
    assert_eq!(rig.cpu.system(epc), START + 4);
    let words = [mtc0(1, register::STATUS), SYSCALL];
    let mut rig = Rig::new(&words).with(&[(1, STATUS | 0x40_0000)]);
    rig.run_to(0xFFFF_FFFF_BFC0_0380);
}

#[test]
fn random_goes_down_with_each_instruction_between_31_and_wired() {
    let read = mfc0(1, register::RANDOM);
    for wired in [0u64, 5, 30, 31, 37] {
        let mut rig = Rig::new(&[read; 70]);
        rig.cpu.set_system(register::WIRED, wired);
        rig.run_words(0);
        let lowest = wired & 31;
        let mut expected = 31;
        for word in 1..70 {
            rig.run_words(word);
            assert_eq!(rig.cpu.register(1), expected, "Wired is {wired}");
            expected = if expected == lowest { 31 } else { expected - 1 };
        }
    }
    // Writing Wired starts again. Only bit 5 of Random itself can be written.
    let mut rig = Rig::new(&[NOP; 8]);
    rig.run_words(7);
    assert_eq!(rig.cpu.system(register::RANDOM), 24);
    rig.cpu.set_system(register::WIRED, 2);
    assert_eq!(rig.cpu.system(register::RANDOM), 31);
    rig.cpu.set_system(register::RANDOM, 0xFF);
    assert_eq!(rig.cpu.system(register::RANDOM), 63);
}

#[test]
fn bc0_branches_on_ch_in_status() {
    for (ch, expected) in [(0, [1, 0]), (1 << 18, [0, 1])] {
        for (kind, skipped) in expected.into_iter().enumerate() {
            let word = cop(0, 8, kind as u32, 0) | 3;
            let mut rig = Rig::new(&[word, NOP, addiu(2, 0, 1), NOP, NOP]);
            rig = rig.with_system(register::STATUS, STATUS | ch);
            rig.run_words(4);
            assert_eq!(rig.cpu.register(2), 1 - skipped);
        }
    }
}

#[test]
fn codes_of_cp0_without_a_function_do_nothing() {
    for function in (0..64).filter(|at| ![1, 2, 6, 8, 0x10, 0x18].contains(at)) {
        let mut rig = Rig::new(&[system(function)]);
        rig.run_words(0);
        let before = rig.cpu.registers.clone();
        rig.run_words(1);
        assert_eq!(rig.cpu.registers, before);
    }
}

/// EntryLo with a frame's number, and that it is cached, valid, can be written to, and is for all address spaces.
const fn lo(physical: u32, flags: u32) -> u64 {
    (physical >> 6 | 3 << 3 | flags) as u64
}
const G: u32 = 1;
const V: u32 = 2;
const D: u32 = 4;

#[test]
fn entries_of_the_tlb_are_written_read_and_found() {
    let mut rig = Rig::new(&[TLBWI, TLBP, TLBR, NOP]);
    for (number, value) in [
        (register::INDEX, 7),
        (register::PAGE_MASK, 0x6000),
        (register::ENTRY_HI, 0x1234_F012),
        (register::ENTRY_LO0, lo(0x10_0000, V | D)),
        (register::ENTRY_LO1, lo(0x20_0000, V | G)),
    ] {
        rig = rig.with_system(number, value);
    }
    rig.run_words(1);
    // What is in the mask is not kept, and G only if both have it.
    let entry = rig.cpu.tlb.entries[7];
    assert_eq!((entry.mask, entry.high, entry.global), (0x6000, 0x1234_8012, false));
    rig.cpu.set_system(register::INDEX, 0x3F);
    rig.run_words(2);
    assert_eq!(rig.cpu.system(register::INDEX), 7);
    for number in
        [register::PAGE_MASK, register::ENTRY_HI, register::ENTRY_LO0, register::ENTRY_LO1]
    {
        rig.cpu.set_system(number, 0);
    }
    rig.run_words(3);
    assert_eq!(rig.cpu.system(register::PAGE_MASK), 0x6000);
    assert_eq!(rig.cpu.system(register::ENTRY_HI), 0x1234_8012);
    assert_eq!(rig.cpu.system(register::ENTRY_LO0), lo(0x10_0000, V | D));
    assert_eq!(rig.cpu.system(register::ENTRY_LO1), lo(0x20_0000, V));

    // Not found: another address space, and another address.
    for high in [0x1234_8013, 0x1235_0012] {
        let mut rig = rig.clone();
        rig.cpu.set_system(register::ENTRY_HI, high);
        rig.bus.set_words(PROGRAM, &[TLBP]);
        rig.warm(START, 1);
        rig.cpu.set_pc(START);
        rig.run_words(1);
        assert_eq!(rig.cpu.system(register::INDEX), 0xFFFF_FFFF_8000_0000);
    }
}

#[test]
fn tlbwr_writes_the_entry_that_random_names() {
    let mut rig = Rig::new(&[NOP, NOP, TLBWR, TLBWR, NOP]).with_system(register::WIRED, 4);
    rig = rig.with_system(register::ENTRY_HI, 0x2000);
    let before = rig.cpu.tlb.entries;
    rig.run_words(4);
    let changed = |&at: &usize| rig.cpu.tlb.entries[at] != before[at];
    assert_eq!((0..32).filter(changed).collect::<Vec<_>>(), [28, 29]);
}

#[test]
fn a_page_of_each_size_has_its_own_offset_and_its_neighbour() {
    for size in [0x1000u32, 0x4000, 0x1_0000, 0x4_0000, 0x10_0000, 0x40_0000, 0x100_0000] {
        let mut rig = Rig::new(&[]);
        let mask = (2 * size - 1) & !0x1FFF;
        let base = 0x4000_0000u64;
        rig.cpu.tlb.write(
            3,
            mask,
            base,
            [lo(0x1000_0000, V | G) as u32, lo(0x2000_0000, V | D | G) as u32],
        );
        let page = |address: u64| match rig.cpu.tlb.find(address, 0, false) {
            Found::One(number) => Some((number, rig.cpu.tlb.page(number, address))),
            _ => None,
        };
        let last = u64::from(size) - 4;
        for (address, physical, dirty) in [
            (base, 0x1000_0000, false),
            (base + last, 0x1000_0000 + size - 4, false),
            (base + u64::from(size), 0x2000_0000, true),
            (base + u64::from(size) + last, 0x2000_0000 + size - 4, true),
        ] {
            let (number, page) = page(address).unwrap();
            assert_eq!((number, page.physical, page.dirty), (3, physical, dirty), "{size:X}");
            assert!(page.valid && page.cached);
        }
        assert_eq!(page(base - 4), None);
        assert_eq!(page(base + 2 * u64::from(size)), None);
    }
}

#[test]
fn an_entry_is_for_its_address_space_or_for_all() {
    let mut rig = Rig::new(&[]);
    let flags = |flags: u32| [lo(0, flags) as u32; 2];
    rig.cpu.tlb.write(1, 0, 0x2000 | 5, flags(V));
    rig.cpu.tlb.write(2, 0, 0x4000 | 5, flags(V | G));
    let tlb = &rig.cpu.tlb;
    assert_eq!(tlb.find(0x2000, 5, false), Found::One(1));
    assert_eq!(tlb.find(0x2000, 6, false), Found::Nothing);
    assert_eq!(tlb.find(0x4000, 6, false), Found::One(2));
    // With 64-bit addresses, the region and bits 39 to 32 count too.
    let far = 0x4000_0012_0000_2000;
    rig.cpu.tlb.write(3, 0, far | 5, flags(V));
    let tlb = &rig.cpu.tlb;
    assert_eq!(tlb.find(far, 5, true), Found::One(3));
    assert_eq!(tlb.find(0x2000, 5, true), Found::One(1));
    assert_eq!(tlb.find(0x2000, 5, false), Found::Several);
}

#[test]
fn table_5_6_says_which_pages_are_cached() {
    for c in 0..8 {
        let mut rig = Rig::new(&[lw(2, 0, 1)]).with(&[(1, 0x4000)]);
        let low = [0x4000 >> 6 | c << 3 | 7, 0x5000 >> 6 | c << 3 | 7];
        rig.cpu.tlb.write(0, 0, 0x4000, low);
        rig.run_words(1);
        let read = match c {
            2 => Call::Read(0x4000, crate::Size::Word),
            _ => Call::ReadLine(0x4000, 4),
        };
        assert_eq!(rig.calls(), [read], "C is {c}");
    }
}

/// Runs a load or store in User mode, and gives where it goes, and its code in Cause.
fn access(word: u32, address: u64, status: u64, entry: Option<[u64; 2]>) -> (u64, u64, Rig) {
    let mut rig = Rig::new(&[word, NOP]).with(&[(1, address)]);
    if let Some([low0, low1]) = entry {
        rig.cpu.tlb.write(9, 0, address & !0x1FFF | 0x33, [low0 as u32, low1 as u32]);
    }
    rig = rig
        .with_system(register::ENTRY_HI, 0x33)
        .with_system(register::CONTEXT, 0xFFFF_FFFF_8080_0000)
        .with_system(register::XCONTEXT, 0xFFFF_FFF6_0000_0000)
        .with_system(register::STATUS, status);
    for _ in 0..50 {
        rig.step();
        if rig.cpu.pc() != START && rig.cpu.pc() != START + 4 {
            break;
        }
    }
    (rig.cpu.pc(), rig.code(), rig)
}

#[test]
fn tlb_exceptions_have_their_own_codes_and_vectors() {
    let address = 0x1234_5678;
    let valid = [lo(0x5000, V), lo(0x6000, V)];
    let invalid = [lo(0x5000, D), lo(0x6000, D)];
    let base = 0xFFFF_FFFF_8000_0000;
    for (word, entry, code, offset) in [
        (lw(2, 0, 1), None, 2, 0),
        (sw(2, 0, 1), None, 3, 0),
        (lw(2, 0, 1), Some(invalid), 2, 0x180),
        (sw(2, 0, 1), Some(invalid), 3, 0x180),
        (sw(2, 0, 1), Some(valid), 1, 0x180),
        // Like a load, and never "modified": Index_Write_Back_Invalidate and Hit_Write_Back.
        (cache(1, 0, 1), None, 2, 0),
        (cache(0x19, 0, 1), Some(invalid), 2, 0x180),
        // LL, and SC without LLbit.
        (imm(0x30, 1, 2, 0), None, 2, 0),
        (imm(0x38, 1, 2, 0), None, 3, 0),
        (imm(0x38, 1, 2, 0), Some(valid), 1, 0x180),
    ] {
        for (status, vector) in [
            (STATUS, base + offset),
            (STATUS | 0x40_0000, 0xFFFF_FFFF_BFC0_0200 + offset),
            // With EXL, it is always the common vector.
            (STATUS | 2, base + 0x180),
        ] {
            let (pc, got, rig) = access(word, address, status, entry);
            assert_eq!((pc, got), (vector, code), "{word:X} with {status:X}");
            assert_eq!(rig.cpu.system(register::BAD_VADDR), address);
            // Bits 31 to 13 of the address, after the base that a program wrote.
            let page = address >> 13;
            assert_eq!(rig.cpu.system(register::CONTEXT), 0xFFFF_FFFF_8080_0000 | page << 4);
            assert_eq!(rig.cpu.system(register::XCONTEXT), 0xFFFF_FFF6_0000_0000 | page << 4);
            assert_eq!(rig.cpu.system(register::ENTRY_HI), address & !0x1FFF | 0x33);
            let expected = if status & 2 == 0 { START } else { 0 };
            assert_eq!(rig.cpu.system(register::EPC), expected);
        }
    }
    // What can be used is.
    assert_eq!(access(lw(2, 0, 1), address, STATUS, Some(valid)).0, START + 8);
    assert_eq!(access(cache(0x19, 0, 1), address, STATUS, Some(valid)).0, START + 8);
}

#[test]
fn a_miss_with_64_bit_addresses_has_its_own_vector_by_the_space_of_the_address() {
    const KX: u64 = 0x80;
    const SX: u64 = 0x40;
    const UX: u64 = 0x20;
    let base = 0xFFFF_FFFF_8000_0000;
    for (address, status, offset) in [
        (0x12_3456_7000, KX | UX, 0x80),
        (0x12_3456_7000, KX, 0),
        (0x4000_0012_3456_7000, KX | SX, 0x80),
        (0x4000_0012_3456_7000, KX, 0),
        (0xC000_0012_3456_7000, KX, 0x80),
        (0xFFFF_FFFF_E000_0000, KX, 0x80),
        (0xFFFF_FFFF_E000_0000, SX | UX, 0),
        (0xFFFF_FFFF_C000_0000, KX | SX, 0x80),
        (0xFFFF_FFFF_C000_0000, KX, 0),
        (0x7000, UX, 0x80),
        (0x7000, 0, 0),
    ] {
        let (pc, code, rig) = access(lw(2, 0, 1), address, STATUS | status, None);
        assert_eq!((pc, code), (base + offset, 2), "{address:X} with {status:X}");
        let xcontext =
            0xFFFF_FFF6_0000_0000 | address >> 62 << 31 | (address >> 13 & 0x7FF_FFFF) << 4;
        assert_eq!(rig.cpu.system(register::XCONTEXT), xcontext);
        assert_eq!(rig.cpu.system(register::ENTRY_HI), address & 0xC000_00FF_FFFF_E000 | 0x33);
        assert_eq!(rig.cpu.system(register::BAD_VADDR), address);
    }
}

#[test]
fn an_address_that_is_not_allowed_changes_only_badvaddr() {
    for (word, code) in [(lw(2, 0, 1), 4), (sw(2, 0, 1), 5), (cache(0x11, 0, 1), 4)] {
        let address = 0x2000_0000_0000_0000;
        let (pc, got, rig) = access(word, address, STATUS | 0x80, None);
        assert_eq!((pc, got), (GENERAL, code));
        assert_eq!(rig.cpu.system(register::BAD_VADDR), address);
        assert_eq!(rig.cpu.system(register::CONTEXT), 0xFFFF_FFFF_8080_0000);
        assert_eq!(rig.cpu.system(register::ENTRY_HI), 0x33);
    }
}

#[test]
fn a_fetch_can_miss_the_tlb_and_find_an_invalid_entry() {
    let base = 0xFFFF_FFFF_8000_0000;
    for (entry, vector) in [(None, base), (Some([lo(0x5000, D); 2]), base + 0x180)] {
        let mut rig = Rig::new(&[jr(1), NOP]).with(&[(1, 0x7000)]);
        if let Some(low) = entry {
            rig.cpu.tlb.write(0, 0, 0x6000, low.map(|low| low as u32));
        }
        rig.run_to(vector);
        assert_eq!((rig.code(), rig.cpu.system(register::EPC)), (2, 0x7000));
        assert_eq!(rig.cpu.system(register::BAD_VADDR), 0x7000);
    }
    // In a delay slot on the next page, EPC and the address are not the same.
    let mut rig = Rig::new(&[]);
    rig.bus.set_word(0x5FFC, beq(0, 0, 4));
    rig.cpu.tlb.write(0, 0, 0x6000, [lo(0, 0) as u32, lo(0x5000, V) as u32]);
    rig.cpu.set_pc(0x7FFC);
    rig.run_to(base);
    assert_eq!(rig.cpu.system(register::EPC), 0x7FFC);
    assert_eq!(rig.cpu.system(register::BAD_VADDR), 0x8000);
    assert_eq!(rig.cpu.system(register::CAUSE) >> 31 & 1, 1);
}

#[test]
fn a_new_entry_or_address_space_is_used_at_once() {
    // The same load again and again, with a change before each.
    let load = lw(2, 0, 1);
    let mut rig = Rig::new(&[load; 8]).with(&[(1, 0x4000)]);
    rig.bus.set_words(0x5000, &[0x5555]);
    rig.bus.set_words(0x6000, &[0x6666]);
    for (frame, expected) in [(0x5000, 0x5555), (0x6000, 0x6666), (0x5000, 0x5555)] {
        rig.cpu.set_system(register::INDEX, 2);
        rig.cpu.set_system(register::ENTRY_HI, 0x4000);
        rig.cpu.set_system(register::ENTRY_LO0, lo(frame, V));
        rig.cpu.set_system(register::ENTRY_LO1, 0);
        rig.bus.set_words(PROGRAM, &[TLBWI, NOP, load]);
        rig.warm(START, 3);
        rig.cpu.set_pc(START);
        rig.run_words(3);
        assert_eq!(rig.cpu.register(2), expected);
    }
    rig.cpu.set_pc(START);
    rig.cpu.set_system(register::ENTRY_HI, 0x4001);
    rig.bus.set_words(PROGRAM, &[load]);
    rig.warm(START, 1);
    rig.run_to(0xFFFF_FFFF_8000_0000);
}

#[test]
fn two_entries_for_one_address_shut_the_tlb_down_until_a_reset() {
    // Also when they are not valid.
    for flags in [V, 0] {
        let mut rig = Rig::new(&[lw(2, 0, 1)]).with(&[(1, 0x4000)]);
        rig.cpu.tlb.write(1, 0, 0x4000, [lo(0x5000, flags) as u32; 2]);
        rig.cpu.tlb.write(2, 0, 0x4000, [lo(0x5000, flags) as u32; 2]);
        rig.cpu.tlb.write(3, 0, 0x8000, [lo(0x5000, V) as u32; 2]);
        rig.run_to(0xFFFF_FFFF_8000_0000);
        assert_eq!(rig.cpu.system(register::STATUS) >> 21 & 1, 1);
        // Other addresses cannot be used now either, and no program can clear TS.
        rig.cpu.set_system(register::STATUS, STATUS);
        rig = rig.with(&[(1, 0x8000)]);
        rig.cpu.set_pc(START);
        rig.run_to(0xFFFF_FFFF_8000_0000);
        rig.cpu.soft_reset();
        rig.cpu.set_system(register::STATUS, STATUS);
        rig.cpu.set_pc(START);
        rig.run_words(1);
    }
}

#[test]
fn each_address_is_for_what_the_tables_of_spaces_say() {
    use Segment::{Direct, Error, Mapped};
    let space = |mode, wide| Space { mode, wide, error_level: false, kseg0_cached: true };
    let kernel = [
        (0, Mapped),
        (0x7FFF_FFFF, Mapped),
        (0xFFFF_FFFF_8000_0000, Direct(0, true)),
        (0xFFFF_FFFF_9FFF_FFFF, Direct(0x1FFF_FFFF, true)),
        (0xFFFF_FFFF_A000_0000, Direct(0, false)),
        (0xFFFF_FFFF_BFC0_0000, Direct(0x1FC0_0000, false)),
        (0xFFFF_FFFF_C000_0000, Mapped),
        (0xFFFF_FFFF_E000_0000, Mapped),
        (u64::MAX, Mapped),
    ];
    for (address, expected) in kernel {
        for wide in [false, true] {
            assert_eq!(space(Mode::Kernel, wide).segment(address), expected, "{address:X}");
        }
    }
    for (address, expected) in [
        (0xFF_FFFF_FFFF, Mapped),
        (0x100_0000_0000, Error),
        (0x3FFF_FFFF_FFFF_FFFF, Error),
        (0x4000_0000_0000_0000, Mapped),
        (0x4000_00FF_FFFF_FFFF, Mapped),
        (0x4000_0100_0000_0000, Error),
        (0x8000_0000_1234_5678, Direct(0x1234_5678, true)),
        (0x8000_0000_FFFF_FFFF, Direct(0xFFFF_FFFF, true)),
        (0x8000_0001_0000_0000, Error),
        (0x8800_0000_0000_0000, Direct(0, true)),
        (0x9000_0000_1234_5678, Direct(0x1234_5678, false)),
        (0x9000_0001_0000_0000, Error),
        (0x9800_0000_0000_0000, Direct(0, true)),
        (0xB800_0000_FFFF_FFFF, Direct(0xFFFF_FFFF, true)),
        (0xBFFF_FFFF_FFFF_FFFF, Error),
        (0xC000_0000_0000_0000, Mapped),
        (0xC000_00FF_7FFF_FFFF, Mapped),
        (0xC000_00FF_8000_0000, Error),
        (0xFFFF_FFFF_7FFF_FFFF, Error),
    ] {
        assert_eq!(space(Mode::Kernel, true).segment(address), expected, "{address:X}");
    }
    for (address, narrow, wide) in [
        (0, Mapped, Mapped),
        (0x7FFF_FFFF, Mapped, Mapped),
        (0xFFFF_FFFF_8000_0000, Error, Error),
        (0xFFFF_FFFF_BFFF_FFFF, Error, Error),
        (0xFFFF_FFFF_C000_0000, Mapped, Mapped),
        (0xFFFF_FFFF_DFFF_FFFF, Mapped, Mapped),
        (0xFFFF_FFFF_E000_0000, Error, Error),
    ] {
        assert_eq!(space(Mode::Supervisor, false).segment(address), narrow, "{address:X}");
        assert_eq!(space(Mode::Supervisor, true).segment(address), wide, "{address:X}");
    }
    for (address, expected) in [
        (0x80_0000_0000, Mapped),
        (0x100_0000_0000, Error),
        (0x4000_0000_0000_0000, Mapped),
        (0x4000_0100_0000_0000, Error),
        (0x9000_0000_0000_0000, Error),
        (0xC000_0000_0000_0000, Error),
    ] {
        assert_eq!(space(Mode::Supervisor, true).segment(address), expected, "{address:X}");
    }
    for (address, narrow, wide) in [
        (0x7FFF_FFFF, Mapped, Mapped),
        (0xFFFF_FFFF_8000_0000, Error, Error),
        (0xFFFF_FFFF_C000_0000, Error, Error),
        (0x4000_0000_0000_0000, Error, Error),
    ] {
        assert_eq!(space(Mode::User, false).segment(address), narrow, "{address:X}");
        assert_eq!(space(Mode::User, true).segment(address), wide, "{address:X}");
    }
    assert_eq!(space(Mode::User, true).segment(0xFF_FFFF_FFFF), Mapped);
    // With ERL, the first 2 GB are not mapped, and K0 says whether kseg0 is cached.
    for wide in [false, true] {
        let space = Space { mode: Mode::Kernel, wide, error_level: true, kseg0_cached: false };
        assert_eq!(space.segment(0x7123_4567), Direct(0x7123_4567, false));
        assert_eq!(space.segment(0xFFFF_FFFF_8000_0000), Direct(0, false));
    }
}

#[test]
fn the_mode_comes_from_ksu_exl_and_erl() {
    let mut rig = Rig::new(&[]);
    for (status, mode) in [
        (0x00, Mode::Kernel),
        (0x08, Mode::Supervisor),
        (0x10, Mode::User),
        (0x0A, Mode::Kernel),
        (0x12, Mode::Kernel),
        (0x14, Mode::Kernel),
    ] {
        rig.cpu.set_system(register::STATUS, status);
        assert_eq!(rig.cpu.cop0.mode(), mode, "{status:X}");
    }
}
