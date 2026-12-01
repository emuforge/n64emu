//! Integer instructions, jumps and branches.

use super::asm::*;
use super::rig::*;
use crate::register;

const MIN: u64 = 0xFFFF_FFFF_8000_0000;
const MAX: u64 = 0x7FFF_FFFF;
const ONES: u64 = u64::MAX;

/// Runs one instruction with registers 1 and 2 set, and gives register 3.
fn result(word: u32, rs: u64, rt: u64) -> u64 {
    let mut rig = Rig::new(&[word]).with(&[(1, rs), (2, rt), (3, 0x5555)]);
    rig.run_words(1);
    rig.cpu.register(3)
}

#[test]
fn instructions_with_three_registers_give_what_their_descriptions_say() {
    let cases: &[(u32, u64, u64, u64)] = &[
        // ADD, ADDU, SUB and SUBU: 32 bits, with their sign.
        (0x20, 5, 7, 12),
        (0x20, 1, ONES, 0),
        (0x21, MAX, 1, MIN),
        (0x21, 0x1_0000_0001, 2, 3),
        (0x22, 5, 7, -2i64 as u64),
        (0x23, MIN, 1, MAX),
        // AND, OR, XOR and NOR: 64 bits.
        (0x24, 0xFF00_FF00_FF00_FF00, 0x0FF0_0FF0_0FF0_0FF0, 0x0F00_0F00_0F00_0F00),
        (0x25, 0xFF00_FF00_FF00_FF00, 0x0FF0_0FF0_0FF0_0FF0, 0xFFF0_FFF0_FFF0_FFF0),
        (0x26, 0xFF00_FF00_FF00_FF00, 0x0FF0_0FF0_0FF0_0FF0, 0xF0F0_F0F0_F0F0_F0F0),
        (0x27, 0xFF00_FF00_FF00_FF00, 0x0FF0_0FF0_0FF0_0FF0, 0x000F_000F_000F_000F),
        // SLT and SLTU.
        (0x2A, ONES, 1, 1),
        (0x2A, 1, ONES, 0),
        (0x2B, ONES, 1, 0),
        (0x2B, 1, ONES, 1),
        (0x2B, 1, 1, 0),
        // DADD, DADDU, DSUB and DSUBU.
        (0x2C, MAX, 1, 0x8000_0000),
        (0x2D, ONES >> 1, 1, 1 << 63),
        (0x2E, 0x1_0000_0000, 1, 0xFFFF_FFFF),
        (0x2F, 1 << 63, 1, ONES >> 1),
        // SLLV, SRLV and SRAV use 5 bits, and DSLLV, DSRLV and DSRAV use 6.
        (0x04, 33, 0x4000_0001, 0xFFFF_FFFF_8000_0002),
        (0x06, 4, MIN, 0x0800_0000),
        (0x06, 32, MIN, MIN),
        (0x07, 4, MIN, 0xFFFF_FFFF_F800_0000),
        (0x14, 65, 0x4000_0000_0000_0001, 0x8000_0000_0000_0002),
        (0x16, 36, 1 << 63, 1 << 27),
        (0x17, 36, 1 << 63, 0xFFFF_FFFF_F800_0000),
    ];
    for &(function, rs, rt, expected) in cases {
        let got = result(special(function, 1, 2, 3, 0), rs, rt);
        assert_eq!(got, expected, "function {function:X} of {rs:X} and {rt:X}");
    }
}

#[test]
fn shifts_by_a_fixed_number_give_what_their_descriptions_say() {
    let value = 0x8765_4321_8765_4321;
    let cases: &[(u32, u32, u64)] = &[
        // SLL by 0 extends the sign of the low 32 bits. So do SRL and SRA.
        (0x00, 0, 0xFFFF_FFFF_8765_4321),
        (0x00, 4, 0x7654_3210),
        (0x02, 0, 0xFFFF_FFFF_8765_4321),
        (0x02, 4, 0x0876_5432),
        (0x03, 4, 0xFFFF_FFFF_F876_5432),
        (0x03, 31, ONES),
        // DSLL, DSRL, DSRA, and with 32 more.
        (0x38, 4, 0x7654_3218_7654_3210),
        (0x3A, 4, 0x0876_5432_1876_5432),
        (0x3B, 4, 0xF876_5432_1876_5432),
        (0x3C, 4, 0x7654_3210_0000_0000),
        (0x3E, 4, 0x0000_0000_0876_5432),
        (0x3F, 4, 0xFFFF_FFFF_F876_5432),
    ];
    for &(function, by, expected) in cases {
        assert_eq!(result(special(function, 0, 2, 3, by), 0, value), expected, "{function:X} {by}");
    }
}

#[test]
fn instructions_with_an_immediate_give_what_their_descriptions_say() {
    let cases: &[(u32, u64, i32, u64)] = &[
        // ADDI, ADDIU, SLTI and SLTIU extend the sign.
        (0x08, 5, -6, ONES),
        (0x09, MAX, 1, MIN),
        (0x09, 5, -6, ONES),
        (0x0A, ONES, 0, 1),
        (0x0A, 5, -6, 0),
        (0x0B, 5, -6, 1),
        (0x0B, ONES, -1, 0),
        // ANDI, ORI and XORI do not.
        (0x0C, ONES, -1, 0xFFFF),
        (0x0D, 0x1_0000_0000, -1, 0x1_0000_FFFF),
        (0x0E, ONES, 0xFF, !0xFF),
        // LUI extends the sign of its 32 bits. DADDI and DADDIU have 64 bits.
        (0x0F, 0, 0x8000, MIN),
        (0x0F, 0, 0x1234, 0x1234_0000),
        (0x18, MAX, 1, 0x8000_0000),
        (0x19, ONES >> 1, 1, 1 << 63),
    ];
    for &(opcode, rs, immediate, expected) in cases {
        let base = if opcode == 0x0F { 0 } else { 1 };
        let got = result(imm(opcode, base, 3, immediate), rs, 0);
        assert_eq!(got, expected, "opcode {opcode:X} of {rs:X} and {immediate}");
    }
}

#[test]
fn register_0_stays_0() {
    let mut rig = Rig::new(&[addiu(0, 0, 5), lw(0, 0, 1), addu(3, 0, 0)]);
    rig.bus.set_word(0x4000, 0x1234_5678);
    let mut rig = rig.with(&[(1, DATA), (3, 9)]);
    rig.run_words(3);
    assert_eq!(rig.cpu.register(0), 0);
    assert_eq!(rig.cpu.register(3), 0);
}

#[test]
fn multiplications_and_divisions_give_both_halves_of_their_results() {
    // The function, its operands, HI and LO.
    let cases: &[(u32, u64, u64, u64, u64)] = &[
        (0x18, ONES, 5, ONES, -5i64 as u64),
        (0x18, MIN, MIN, 0x4000_0000, 0),
        (0x19, ONES, ONES, 0xFFFF_FFFF_FFFF_FFFE, 1),
        (0x19, MIN, 2, 1, 0),
        (0x1A, -7i64 as u64, 2, ONES, -3i64 as u64),
        (0x1A, 7, -2i64 as u64, 1, -3i64 as u64),
        (0x1B, ONES, 2, 1, 0x7FFF_FFFF),
        (0x1B, MIN, 1, 0, MIN),
        (0x1C, ONES, 5, ONES, -5i64 as u64),
        (0x1C, 1 << 63, 1 << 63, 1 << 62, 0),
        (0x1D, ONES, ONES, ONES - 1, 1),
        (0x1E, -7i64 as u64, 2, ONES, -3i64 as u64),
        (0x1F, ONES, 2, 1, ONES >> 1),
        // DIV by zero (B.1.6).
        (0x1A, 7, 0, 7, 0x7FFF_FFFF),
        (0x1A, -7i64 as u64, 0, -7i64 as u64, 0xFFFF_FFFF_8000_0001),
    ];
    for &(function, rs, rt, hi, lo) in cases {
        let mut rig = Rig::new(&[
            special(function, 1, 2, 0, 0),
            special(0x10, 0, 0, 3, 0),
            special(0x12, 0, 0, 4, 0),
        ])
        .with(&[(1, rs), (2, rt)]);
        rig.run_words(3);
        let got = (rig.cpu.register(3), rig.cpu.register(4));
        assert_eq!(got, (hi, lo), "function {function:X} of {rs:X} and {rt:X}");
        assert_eq!(got, rig.cpu.hi_lo());
    }
    let mut rig = Rig::new(&[special(0x11, 1, 0, 0, 0), special(0x13, 2, 0, 0, 0)]);
    rig = rig.with(&[(1, 0x1234), (2, 0x5678)]);
    rig.run_words(2);
    assert_eq!(rig.cpu.hi_lo(), (0x1234, 0x5678));
}

#[test]
fn no_operands_of_a_division_stop_the_program() {
    for function in 0x1A..0x20 {
        for (rs, rt) in [(MIN, ONES), (1 << 63, ONES), (0, 0), (ONES, 0)] {
            let mut rig = Rig::new(&[special(function, 1, 2, 0, 0)]).with(&[(1, rs), (2, rt)]);
            rig.run_words(1);
        }
    }
}

#[test]
fn branches_are_taken_when_their_conditions_are_true() {
    let cases: &[(u32, [u64; 2], bool)] = &[
        (beq(1, 2, 3), [5, 5], true),
        (beq(1, 2, 3), [5, 1 << 32 | 5], false),
        (bne(1, 2, 3), [5, 5], false),
        (bne(1, 2, 3), [5, 1 << 32 | 5], true),
        // BLEZ and BGTZ, and then BLTZ and BGEZ.
        (imm(6, 1, 0, 3), [0, 0], true),
        (imm(6, 1, 0, 3), [1, 0], false),
        (imm(6, 1, 0, 3), [ONES, 0], true),
        (imm(7, 1, 0, 3), [0, 0], false),
        (imm(7, 1, 0, 3), [1, 0], true),
        (imm(7, 1, 0, 3), [ONES, 0], false),
        (regimm(0, 1, 3), [0, 0], false),
        (regimm(0, 1, 3), [ONES, 0], true),
        (regimm(1, 1, 3), [0, 0], true),
        (regimm(1, 1, 3), [ONES, 0], false),
    ];
    for &(word, [rs, rt], taken) in cases {
        // The delay slot is run either way.
        let mut rig = Rig::new(&[word, addiu(3, 0, 1), addiu(4, 0, 1), NOP, addiu(5, 0, 1), NOP]);
        rig = rig.with(&[(1, rs), (2, rt)]);
        rig.run_words(5);
        let expected = (1, u64::from(!taken), 1);
        let got = (rig.cpu.register(3), rig.cpu.register(4), rig.cpu.register(5));
        assert_eq!(got, expected, "{word:X} with {rs:X} and {rt:X}");
        // With "likely", the slot does nothing if the branch is not taken. Its cycle is the same.
        let likely = if word >> 26 == 1 { word | 2 << 16 } else { word | 0x10 << 26 };
        let mut other =
            Rig::new(&[likely, addiu(3, 0, 1), addiu(4, 0, 1), NOP, addiu(5, 0, 1), NOP]);
        other = other.with(&[(1, rs), (2, rt)]);
        other.run_words(5);
        assert_eq!(other.cpu.register(3), u64::from(taken), "{likely:X}");
        assert_eq!(other.cpu.register(4), u64::from(!taken), "{likely:X}");
        assert_eq!(other.cpu.now(), rig.cpu.now());
    }
}

#[test]
fn branches_can_go_back() {
    let mut rig = Rig::new(&[addiu(1, 0, 3), addiu(1, 1, -1), bne(1, 0, -2), addiu(2, 2, 1), NOP]);
    rig.run_words(4);
    assert_eq!(rig.cpu.register(2), 3);
}

#[test]
fn jumps_and_branches_that_link_do_so_also_when_not_taken() {
    let link = START + 8;
    for (word, taken) in [
        (regimm(0x10, 1, 3), false),
        (regimm(0x11, 1, 3), true),
        (regimm(0x12, 1, 3), false),
        (regimm(0x13, 1, 3), true),
        // JAL to the fourth word.
        (3 << 26 | (PROGRAM + 16) >> 2, true),
    ] {
        let mut rig = Rig::new(&[word, NOP, addiu(4, 0, 1), NOP, NOP, NOP]).with(&[(1, 0)]);
        rig.run_words(4);
        assert_eq!(rig.cpu.register(31), link, "{word:X}");
        assert_eq!(rig.cpu.register(4), u64::from(!taken), "{word:X}");
    }
    // The register is read before it is written: 31 is 0 before, and so "greater or equal".
    let mut rig = Rig::new(&[regimm(0x11, 31, 3), NOP, addiu(4, 0, 1), NOP, NOP]);
    rig.run_words(4);
    assert_eq!((rig.cpu.register(31), rig.cpu.register(4)), (link, 0));
}

#[test]
fn jumps_go_to_an_address_after_their_delay_slot() {
    // J, then JR, and then JALR with register 5.
    let words = [2 << 26 | (PROGRAM + 16) >> 2, addiu(3, 0, 1), addiu(4, 0, 1), NOP];
    let mut rig = Rig::new(&words);
    rig.run_words(4);
    assert_eq!((rig.cpu.register(3), rig.cpu.register(4)), (1, 0));
    for word in [jr(1), special(9, 1, 0, 5, 0)] {
        let mut rig = Rig::new(&[word, addiu(3, 0, 1), addiu(4, 0, 1), NOP, NOP]);
        rig = rig.with(&[(1, START + 16)]);
        rig.run_words(4);
        assert_eq!((rig.cpu.register(3), rig.cpu.register(4)), (1, 0));
        assert_eq!(rig.cpu.register(5), if word == jr(1) { 0 } else { START + 8 });
    }
}

#[test]
fn j_stays_in_the_256_megabytes_of_its_delay_slot() {
    let mut rig = Rig::new(&[]);
    let from = 0xFFFF_FFFF_8FFF_FFFC;
    rig.bus.set_word(0x0FFF_FFFC, 2 << 26 | PROGRAM >> 2);
    rig.cpu.set_pc(from);
    rig.warm(0xFFFF_FFFF_9000_1000, 1);
    rig.run_to(0xFFFF_FFFF_9000_1000);
}

#[test]
fn traps_are_raised_when_their_conditions_are_true() {
    // TGE, TGEU, TLT, TLTU, TEQ and TNE, with the same conditions for an immediate.
    type Condition = fn(i64, i64) -> bool;
    let conditions: [(u32, Condition); 6] = [
        (0, |a, b| a >= b),
        (1, |a, b| a as u64 >= b as u64),
        (2, |a, b| a < b),
        (3, |a, b| (a as u64) < b as u64),
        (4, |a, b| a == b),
        (6, |a, b| a != b),
    ];
    for (number, condition) in conditions {
        for (a, b) in [(5, 5), (5, 6), (6, 5), (-5, 5), (5, -5), (-5, -5)] {
            let words = [special(0x30 + number, 1, 2, 0, 0), regimm(8 + number, 1, b as i32)];
            for word in words {
                let mut rig = Rig::new(&[word]).with(&[(1, a as u64), (2, b as u64)]);
                let end = if condition(a, b) { 0xFFFF_FFFF_8000_0180 } else { START + 4 };
                rig.run_to(end);
                if condition(a, b) {
                    assert_eq!(rig.code(), 13);
                    assert_eq!(rig.cpu.system(register::EPC), START);
                }
            }
        }
    }
}

#[test]
fn an_overflow_is_an_exception_and_changes_no_register() {
    let wide = ONES >> 1;
    for (word, rs, rt) in [
        (special(0x20, 1, 2, 3, 0), MAX, 1),
        (special(0x20, 1, 2, 3, 0), MIN, ONES),
        (special(0x22, 1, 2, 3, 0), MIN, 1),
        (imm(8, 1, 3, 1), MAX, 0),
        (special(0x2C, 1, 2, 3, 0), wide, 1),
        (special(0x2E, 1, 2, 3, 0), 1 << 63, 1),
        (imm(0x18, 1, 3, 1), wide, 0),
    ] {
        let mut rig = Rig::new(&[word]).with(&[(1, rs), (2, rt), (3, 77)]);
        rig.run_to(0xFFFF_FFFF_8000_0180);
        assert_eq!((rig.code(), rig.cpu.register(3)), (12, 77), "{word:X}");
    }
}
