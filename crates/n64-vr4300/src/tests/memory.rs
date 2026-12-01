//! Loads and stores, in all sizes, with and without the cache, and in both orders of bytes.

use super::asm::*;
use super::rig::*;
use crate::{Size, register};

const BYTES: [u32; 2] = [0x8182_8384, 0x8586_8788];

/// Runs one load from some offset, with and without the cache, and gives register 3 for both.
fn load(word: u32, base: u64) -> u64 {
    let mut rig = Rig::new(&[word]);
    rig.bus.set_words(0x4000, &BYTES);
    let mut rig = rig.with(&[(1, base), (3, 0xA0A1_A2A3_A4A5_A6A7)]);
    rig.run_words(1);
    rig.cpu.register(3)
}

#[test]
fn loads_give_what_their_descriptions_say_with_and_without_the_cache() {
    let cases: &[(u32, i32, u64)] = &[
        // LB, LBU, LH, LHU, LW, LWU and LD.
        (0x20, 0, 0xFFFF_FFFF_FFFF_FF81),
        (0x20, 7, 0xFFFF_FFFF_FFFF_FF88),
        (0x24, 3, 0x84),
        (0x24, 4, 0x85),
        (0x21, 0, 0xFFFF_FFFF_FFFF_8182),
        (0x21, 6, 0xFFFF_FFFF_FFFF_8788),
        (0x25, 2, 0x8384),
        (0x25, 4, 0x8586),
        (0x23, 0, 0xFFFF_FFFF_8182_8384),
        (0x23, 4, 0xFFFF_FFFF_8586_8788),
        (0x27, 4, 0x8586_8788),
        (0x37, 0, 0x8182_8384_8586_8788),
        // LL and LLD.
        (0x30, 4, 0xFFFF_FFFF_8586_8788),
        (0x34, 0, 0x8182_8384_8586_8788),
    ];
    for base in [DATA, UNCACHED] {
        for &(opcode, offset, expected) in cases {
            assert_eq!(load(imm(opcode, 1, 3, offset), base), expected, "{opcode:X} at {offset}");
        }
    }
}

/// The tables of LWL, LWR, LDL and LDR for a big-endian processor: register A to H has bytes A0 to A7, and
/// memory I to P has bytes 81 to 88. LWR's upper half is as in 32-bit mode.
const PARTS: [(u32, [u64; 8]); 4] = [
    (
        0x22,
        [
            0xFFFF_FFFF_8182_8384,
            0xFFFF_FFFF_8283_84A7,
            0xFFFF_FFFF_8384_A6A7,
            0xFFFF_FFFF_84A5_A6A7,
            0xFFFF_FFFF_8586_8788,
            0xFFFF_FFFF_8687_88A7,
            0xFFFF_FFFF_8788_A6A7,
            0xFFFF_FFFF_88A5_A6A7,
        ],
    ),
    (
        0x26,
        [
            0xA0A1_A2A3_A4A5_A681,
            0xA0A1_A2A3_A4A5_8182,
            0xA0A1_A2A3_A481_8283,
            0xFFFF_FFFF_8182_8384,
            0xA0A1_A2A3_A4A5_A685,
            0xA0A1_A2A3_A4A5_8586,
            0xA0A1_A2A3_A485_8687,
            0xFFFF_FFFF_8586_8788,
        ],
    ),
    (
        0x1A,
        [
            0x8182_8384_8586_8788,
            0x8283_8485_8687_88A7,
            0x8384_8586_8788_A6A7,
            0x8485_8687_88A5_A6A7,
            0x8586_8788_A4A5_A6A7,
            0x8687_88A3_A4A5_A6A7,
            0x8788_A2A3_A4A5_A6A7,
            0x88A1_A2A3_A4A5_A6A7,
        ],
    ),
    (
        0x1B,
        [
            0xA0A1_A2A3_A4A5_A681,
            0xA0A1_A2A3_A4A5_8182,
            0xA0A1_A2A3_A481_8283,
            0xA0A1_A2A3_8182_8384,
            0xA0A1_A281_8283_8485,
            0xA0A1_8182_8384_8586,
            0xA081_8283_8485_8687,
            0x8182_8384_8586_8788,
        ],
    ),
];

#[test]
fn loads_of_parts_follow_their_tables() {
    for base in [DATA, UNCACHED] {
        for (opcode, expected) in PARTS {
            for (offset, expected) in expected.into_iter().enumerate() {
                let got = load(imm(opcode, 1, 3, offset as i32), base);
                assert_eq!(got, expected, "{opcode:X} at {offset}");
            }
        }
    }
}

#[test]
fn lwr_extends_the_sign_with_64_bit_addresses() {
    let mut rig = Rig::new(&[imm(0x26, 1, 3, 1)]);
    rig.bus.set_words(0x4000, &BYTES);
    let mut rig = rig
        .with(&[(1, DATA), (3, 0xA0A1_A2A3_A4A5_A6A7)])
        .with_system(register::STATUS, STATUS | 0x80);
    rig.run_words(1);
    assert_eq!(rig.cpu.register(3), 0xFFFF_FFFF_A4A5_8182);
}

/// Runs one store of A0 to A7 over bytes 81 to 88, and gives what is there then.
fn store(word: u32, base: u64) -> u64 {
    // The last instruction writes the line back (Hit_Write_Back_Invalidate).
    let mut rig = Rig::new(&[word, NOP, NOP, cache(0x15, 0, 1)]);
    rig.bus.set_words(0x4000, &BYTES);
    let mut rig = rig.with(&[(1, base), (3, 0xA0A1_A2A3_A4A5_A6A7)]);
    rig.run_words(4);
    // Until all writes are made.
    rig.run_words(20);
    u64::from(rig.bus.word(0x4000)) << 32 | u64::from(rig.bus.word(0x4004))
}

#[test]
fn stores_write_what_their_descriptions_say_with_and_without_the_cache() {
    let cases: &[(u32, i32, u64)] = &[
        // SB, SH, SW and SD.
        (0x28, 0, 0xA782_8384_8586_8788),
        (0x28, 5, 0x8182_8384_85A7_8788),
        (0x29, 2, 0x8182_A6A7_8586_8788),
        (0x29, 4, 0x8182_8384_A6A7_8788),
        (0x2B, 0, 0xA4A5_A6A7_8586_8788),
        (0x2B, 4, 0x8182_8384_A4A5_A6A7),
        (0x3F, 0, 0xA0A1_A2A3_A4A5_A6A7),
        // The tables of SWL, SWR, SDL and SDR for a big-endian processor.
        (0x2A, 0, 0xA4A5_A6A7_8586_8788),
        (0x2A, 1, 0x81A4_A5A6_8586_8788),
        (0x2A, 3, 0x8182_83A4_8586_8788),
        (0x2A, 6, 0x8182_8384_8586_A4A5),
        (0x2E, 0, 0xA782_8384_8586_8788),
        (0x2E, 2, 0xA5A6_A784_8586_8788),
        (0x2E, 5, 0x8182_8384_A6A7_8788),
        (0x2E, 7, 0x8182_8384_A4A5_A6A7),
        (0x2C, 0, 0xA0A1_A2A3_A4A5_A6A7),
        (0x2C, 3, 0x8182_83A0_A1A2_A3A4),
        (0x2C, 7, 0x8182_8384_8586_87A0),
        (0x2D, 0, 0xA782_8384_8586_8788),
        (0x2D, 4, 0xA3A4_A5A6_A786_8788),
        (0x2D, 7, 0xA0A1_A2A3_A4A5_A6A7),
    ];
    for base in [DATA, UNCACHED] {
        for &(opcode, offset, expected) in cases {
            let got = store(imm(opcode, 1, 3, offset), base);
            assert_eq!(got, expected, "{opcode:X} at {offset}, {got:X}");
        }
    }
}

#[test]
fn a_store_without_the_cache_gives_the_bus_the_whole_register() {
    let mut rig = Rig::new(&[imm(0x28, 1, 3, 1), imm(0x2A, 1, 3, 2)]);
    rig = rig.with(&[(1, UNCACHED), (3, 0xA0A1_A2A3_A4A5_A6A7)]);
    rig.run_words(20);
    let calls = [
        Call::Write(0x4001, Size::Byte, 0xA0A1_A2A3_A4A5_A6A7),
        Call::Masked(0x4000, 0x0000_A4A5_0000_0000, 0b0011_0000),
    ];
    assert_eq!(rig.calls(), calls);
}

#[test]
fn addresses_that_are_no_multiple_of_the_size_are_errors() {
    for base in [DATA, UNCACHED] {
        for (opcode, offset, code) in [
            (0x21, 1, 4),
            (0x25, 1, 4),
            (0x23, 2, 4),
            (0x27, 1, 4),
            (0x37, 4, 4),
            (0x30, 2, 4),
            (0x34, 4, 4),
            (0x31, 2, 4),
            (0x35, 4, 4),
            (0x29, 1, 5),
            (0x2B, 2, 5),
            (0x3F, 4, 5),
            (0x39, 1, 5),
            (0x3D, 4, 5),
            // SC and SCD, also when they would not store.
            (0x38, 2, 5),
            (0x3C, 4, 5),
        ] {
            let mut rig = Rig::new(&[imm(opcode, 1, 2, offset)]).with(&[(1, base), (2, 99)]);
            rig.run_to(0xFFFF_FFFF_8000_0180);
            assert_eq!(rig.code(), code, "{opcode:X}");
            assert_eq!(rig.cpu.system(register::BAD_VADDR), base + offset as u64);
            assert_eq!(rig.cpu.register(2), 99);
            assert!(rig.bus.calls.iter().all(|(_, call)| matches!(call, Call::ReadLine(_, 8))));
        }
    }
}

#[test]
fn sc_only_stores_with_llbit_and_says_so() {
    for base in [DATA, UNCACHED] {
        for (ll, sc) in [(0x30, 0x38), (0x34, 0x3C)] {
            let words =
                [imm(sc, 1, 5, 0), imm(ll, 1, 4, 0), imm(sc, 1, 3, 0), imm(ll, 1, 6, 0), NOP];
            let mut rig = Rig::new(&words).with(&[(1, base), (3, 7), (5, 9)]);
            rig.run_words(4);
            let [first, second, read] = [5, 3, 6].map(|number| rig.cpu.register(number));
            assert_eq!((first, second), (0, 1));
            assert_eq!(read, 7);
            assert_eq!(rig.cpu.system(register::LL_ADDR), 0x400);
        }
    }
}

#[test]
fn eret_and_the_loss_of_the_linked_line_clear_llbit() {
    let program =
        |between: &[u32]| [&[imm(0x30, 1, 4, 0)], between, &[imm(0x38, 1, 3, 0)]].concat();
    for (between, kept) in [
        (vec![NOP], 1),
        // Another address with the same line, and one with another line.
        (vec![lw(6, 0x2000, 1)], 0),
        (vec![lw(6, 0x1FF0, 1)], 1),
        // Hit_Invalidate for this line, and for another one.
        (vec![cache(0x11, 0, 1)], 0),
        (vec![cache(0x11, 16, 1)], 1),
        (vec![ERET], 0),
    ] {
        let words = program(&between);
        let mut rig = Rig::new(&words).with(&[(1, DATA), (3, 7)]);
        rig = rig.with_system(register::EPC, START + 8).with_system(register::STATUS, STATUS | 2);
        rig.run_words(words.len() as u64);
        assert_eq!(rig.cpu.register(3), kept, "{between:X?}");
    }
}

/// A program in User mode at address 0, with its order of bytes reversed, and all of memory's first megabyte in one entry of the TLB.
fn reversed(word: u32) -> Rig {
    let mut rig = Rig::new(&[]);
    // Instructions are words, so the two of a doubleword change places as well.
    rig.bus.set_words(PROGRAM, &[NOP, word, NOP, NOP]);
    rig.cpu.code.tags = [0; 512];
    rig.bus.set_words(0x4000, &BYTES);
    rig.cpu.tlb.write(0, 0x1F_E000, 0, [0x1F, 0x4000 | 0x1F]);
    let mut rig = rig.with(&[(1, 0x4000), (3, 0xA0A1_A2A3_A4A5_A6A7)]);
    rig.cpu.set_system(register::STATUS, 0x3200_0010);
    rig.cpu.set_pc(u64::from(PROGRAM));
    rig
}

#[test]
fn in_user_mode_the_order_of_bytes_can_be_reversed() {
    // Byte 0 is the lowest one of the doubleword then. The doubleword itself is the same, but needs 64-bit mode.
    for (opcode, offset, expected) in [
        (0x24, 0, 0x88),
        (0x24, 5, 0x83),
        (0x25, 0, 0x8788),
        (0x25, 4, 0x8384),
        (0x23, 0, 0xFFFF_FFFF_8586_8788),
        (0x23, 4, 0xFFFF_FFFF_8182_8384),
        // The tables of LWL and LWR for BigEndianCPU = 0.
        (0x22, 0, 0xFFFF_FFFF_88A5_A6A7),
        (0x22, 1, 0xFFFF_FFFF_8788_A6A7),
        (0x22, 6, 0xFFFF_FFFF_8283_84A7),
        (0x26, 0, 0xFFFF_FFFF_8586_8788),
        (0x26, 1, 0xA0A1_A2A3_A485_8687),
        (0x26, 7, 0xA0A1_A2A3_A4A5_A681),
    ] {
        let mut rig = reversed(imm(opcode, 1, 3, offset));
        rig.run_to(u64::from(PROGRAM) + 4);
        assert_eq!(rig.cpu.register(3), expected, "{opcode:X} at {offset}");
    }
    for (opcode, offset, expected) in [
        (0x28, 0, [0x8182_8384, 0x8586_87A7]),
        (0x29, 2, [0x8182_8384, 0xA6A7_8788]),
        (0x2B, 0, [0x8182_8384, 0xA4A5_A6A7]),
        // The tables of SWL and SWR for BigEndianCPU = 0.
        (0x2A, 1, [0x8182_8384, 0x8586_A4A5]),
        (0x2E, 1, [0x8182_8384, 0xA5A6_A788]),
    ] {
        let mut rig = reversed(imm(opcode, 1, 3, offset));
        rig.run_to(u64::from(PROGRAM) + 4);
        let line = crate::cache::DataCache::line(0x4000);
        assert_eq!(rig.cpu.data.line_mut(line)[..2], expected, "{opcode:X} at {offset}");
    }
}

#[test]
fn with_32_bit_addresses_only_the_low_32_bits_of_an_address_count() {
    let mut rig = Rig::new(&[lw(3, 0, 1), imm(0x23, 2, 4, -4)]);
    rig.bus.set_words(0x4000, &[0x1111, 0x2222]);
    let mut rig = rig.with(&[(1, 0x1234_0000_8000_4000), (2, 0x8000_4008)]);
    rig.run_words(2);
    assert_eq!((rig.cpu.register(3), rig.cpu.register(4)), (0x1111, 0x2222));
}
