//! CP1: registers in both modes, the control register, traps and branches. The results come from arithmetic that is
//! simple enough to be the same whatever computes it.

use super::asm::*;
use super::rig::*;
use crate::register;

const GENERAL: u64 = 0xFFFF_FFFF_8000_0180;
/// CU1, CU0 and FR.
const WIDE: u64 = STATUS | 1 << 26;
const S: u32 = 16;
const D: u32 = 17;
const W: u32 = 20;
const L: u32 = 21;

/// Runs instructions with floating point registers set.
fn run(status: u64, words: &[u32], floats: &[(usize, u64)], general: &[(usize, u64)]) -> Rig {
    let mut rig = Rig::new(words).with(general).with_system(register::STATUS, status);
    for &(number, value) in floats {
        rig.cpu.set_float(number, value);
    }
    rig.run_words(words.len() as u64);
    rig
}

#[test]
fn with_fr_0_an_odd_register_is_the_upper_half_of_the_one_before() {
    // MTC1 to 2 and 3, LWC1 to 5, and DMFC1, MFC1 and SDC1.
    let words = [
        cop(1, 4, 1, 2),
        cop(1, 4, 2, 3),
        NOP,
        cop(1, 1, 3, 2),
        cop(1, 0, 4, 3),
        imm(0x31, 5, 5, 0),
        imm(0x3D, 5, 2, 8),
        imm(0x39, 5, 3, 16),
        ld(6, 8, 5),
        lw(7, 16, 5),
    ];
    let general = [(1, 0x1111_1111), (2, 0x8222_2222), (5, DATA)];
    let rig = run(STATUS, &words, &[], &general);
    assert_eq!(rig.cpu.float(2), 0x8222_2222_1111_1111);
    assert_eq!(rig.cpu.float(3), 0);
    assert_eq!(rig.cpu.register(3), 0x8222_2222_1111_1111);
    assert_eq!(rig.cpu.register(4), 0xFFFF_FFFF_8222_2222);
    assert_eq!(rig.cpu.register(6), 0x8222_2222_1111_1111);
    assert_eq!(rig.cpu.register(7), 0xFFFF_FFFF_8222_2222);
    assert_eq!(rig.cpu.float(4), 0);
}

#[test]
fn with_fr_1_all_registers_have_64_bits() {
    // DMTC1, LDC1 and SWC1 of odd registers, and MFC1 of their lower halves.
    let words = [
        cop(1, 5, 1, 3),
        NOP,
        cop(1, 1, 3, 3),
        cop(1, 0, 4, 3),
        imm(0x3D, 5, 3, 0),
        imm(0x35, 5, 7, 0),
        imm(0x39, 5, 7, 8),
        NOP,
        lw(6, 8, 5),
    ];
    let rig = run(WIDE, &words, &[], &[(1, 0x1234_5678_9ABC_DEF0), (5, DATA)]);
    assert_eq!(rig.cpu.register(3), 0x1234_5678_9ABC_DEF0);
    assert_eq!(rig.cpu.register(4), 0xFFFF_FFFF_9ABC_DEF0);
    assert_eq!(rig.cpu.register(6), 0xFFFF_FFFF_9ABC_DEF0);
    assert_eq!((rig.cpu.float(2), rig.cpu.float(7)), (0, 0x1234_5678_9ABC_DEF0));
}

#[test]
fn arithmetic_uses_the_formats_of_its_operands() {
    let single = |value: f32| u64::from(value.to_bits());
    let double = f64::to_bits;
    for (word, fs, ft, expected) in [
        // ADD, SUB, MUL and DIV, and SQRT, ABS and NEG.
        (float(S, 0, 2, 4, 6), single(1.5), single(2.25), single(3.75)),
        (float(S, 1, 2, 4, 6), single(1.5), single(2.25), single(-0.75)),
        (float(S, 2, 2, 4, 6), single(1.5), single(2.5), single(3.75)),
        (float(S, 3, 2, 4, 6), single(1.5), single(-0.5), single(-3.0)),
        (float(S, 4, 2, 0, 6), single(6.25), 0, single(2.5)),
        (float(S, 5, 2, 0, 6), single(-1.5), 0, single(1.5)),
        (float(S, 7, 2, 0, 6), single(1.5), 0, single(-1.5)),
        (float(D, 0, 2, 4, 6), double(1.5), double(2.25), double(3.75)),
        (float(D, 1, 2, 4, 6), double(1.5), double(2.25), double(-0.75)),
        (float(D, 2, 2, 4, 6), double(1.5), double(2.5), double(3.75)),
        (float(D, 3, 2, 4, 6), double(1.5), double(-0.5), double(-3.0)),
        (float(D, 4, 2, 0, 6), double(6.25), 0, double(2.5)),
        (float(D, 5, 2, 0, 6), double(-1.5), 0, double(1.5)),
        (float(D, 7, 2, 0, 6), double(1.5), 0, double(-1.5)),
        // MOV. Then CVT.S, CVT.D, CVT.W and CVT.L from all that they can be from.
        (float(S, 6, 2, 0, 6), 0x1234_5678, 0, 0x1234_5678),
        (float(D, 6, 2, 0, 6), 0x1234_5678_9ABC_DEF0, 0, 0x1234_5678_9ABC_DEF0),
        (float(D, 32, 2, 0, 6), double(1.5), 0, single(1.5)),
        (float(W, 32, 2, 0, 6), 0xFFFF_FFFD, 0, single(-3.0)),
        (float(L, 32, 2, 0, 6), -3i64 as u64, 0, single(-3.0)),
        (float(S, 33, 2, 0, 6), single(1.5), 0, double(1.5)),
        (float(W, 33, 2, 0, 6), 0xFFFF_FFFD, 0, double(-3.0)),
        (float(L, 33, 2, 0, 6), -3i64 as u64, 0, double(-3.0)),
        (float(S, 36, 2, 0, 6), single(-3.0), 0, 0xFFFF_FFFD),
        (float(D, 36, 2, 0, 6), double(-3.0), 0, 0xFFFF_FFFD),
        (float(S, 37, 2, 0, 6), single(-3.0), 0, -3i64 as u64),
        (float(D, 37, 2, 0, 6), double(-3.0), 0, -3i64 as u64),
        // ROUND, TRUNC, CEIL and FLOOR, to L and to W.
        (float(S, 8, 2, 0, 6), single(2.5), 0, 2),
        (float(D, 9, 2, 0, 6), double(2.5), 0, 2),
        (float(S, 10, 2, 0, 6), single(2.5), 0, 3),
        (float(D, 11, 2, 0, 6), double(2.5), 0, 2),
        (float(D, 12, 2, 0, 6), double(3.5), 0, 4),
        (float(S, 13, 2, 0, 6), single(3.5), 0, 3),
        (float(D, 14, 2, 0, 6), double(3.5), 0, 4),
        (float(S, 15, 2, 0, 6), single(-3.5), 0, 0xFFFF_FFFC),
    ] {
        for status in [STATUS, WIDE] {
            let rig = run(status, &[word, NOP], &[(2, fs), (4, ft)], &[]);
            assert_eq!(rig.cpu.float(6), expected, "{word:X} of {fs:X} and {ft:X}");
        }
    }
}

#[test]
fn cvt_uses_the_rounding_mode_of_the_control_register() {
    for (mode, expected) in [(0, 2), (1, 2), (2, 3), (3, 2)] {
        let words = [cop(1, 6, 1, 31), NOP, float(S, 36, 2, 0, 6), NOP];
        let rig = run(STATUS, &words, &[(2, u64::from(2.5f32.to_bits()))], &[(1, mode)]);
        assert_eq!(rig.cpu.float(6), expected, "mode {mode}");
    }
}

#[test]
fn a_comparison_sets_the_condition_for_branches() {
    let single = |value: f32| u64::from(value.to_bits());
    let nan = 0x7F80_0001;
    // Bit 2 is "less", bit 1 is "equal" and bit 0 is "unordered".
    for condition in 0..8 {
        for (fs, ft, bit) in [
            (single(1.0), single(2.0), 4),
            (single(2.0), single(2.0), 2),
            (single(3.0), single(2.0), 0),
            (nan, single(2.0), 1),
        ] {
            let is_true = condition & bit != 0;
            // BC1T and BC1F, and the likely ones. The slot of those does nothing when they are not taken.
            for kind in 0..4 {
                let branch = cop(1, 8, kind, 0) | 3;
                let compare = float(S, 48 + condition, 2, 4, 0);
                let words = [compare, NOP, branch, addiu(2, 0, 1), addiu(3, 0, 1), NOP, NOP];
                let rig = run(STATUS, &words, &[(2, fs), (4, ft)], &[]);
                let taken = is_true == (kind & 1 == 1);
                assert_eq!(rig.cpu.register(3), u64::from(!taken), "{condition} {kind}");
                assert_eq!(rig.cpu.register(2), u64::from(taken || kind < 2));
                assert_eq!(rig.cpu.float_control() >> 23 & 1, u32::from(is_true));
            }
        }
    }
}

#[test]
fn the_control_registers_keep_their_bits() {
    // CTC1 and CFC1. FCR0 is read-only.
    let words = [cop(1, 6, 1, 31), cop(1, 6, 1, 0), NOP, cop(1, 2, 2, 31), cop(1, 2, 3, 0), NOP];
    let rig = run(STATUS, &words, &[], &[(1, 0xFE7C_0FFF)]);
    assert_eq!((rig.cpu.register(2), rig.cpu.register(3)), (0xFFF, 0x0A00));
    let rig = run(STATUS, &words, &[], &[(1, 0xFF83_F07F & !0x3_F000)]);
    assert_eq!(rig.cpu.register(2), 0x0180_007F);
}

/// PRId and FCR0 as they were read on one console, the owner's (n64-bench/console/m1-2026-12-01.txt), with MFC0 and CFC1.
#[test]
fn prid_and_fcr0_are_those_of_the_console_that_was_measured() {
    let words = [mfc0(2, register::PRID), cop(1, 2, 3, 0), NOP];
    let rig = run(STATUS, &words, &[], &[]);
    assert_eq!((rig.cpu.register(2), rig.cpu.register(3)), (0x0B10, 0x0A00));
}

/// Runs an instruction that raises an exception, with a control register, and gives the one after it.
fn trapped(word: u32, floats: &[(usize, u64)], control: u32) -> Rig {
    let mut rig = Rig::new(&[word, NOP]);
    rig.cpu.cop1.control = control;
    rig.cpu.set_float(6, 0x77);
    for &(number, value) in floats {
        rig.cpu.set_float(number, value);
    }
    rig.run_to(GENERAL);
    assert_eq!((rig.code(), rig.cpu.system(register::EPC)), (15, START), "{word:X}");
    assert_eq!(rig.cpu.float(6), 0x77);
    rig
}

#[test]
fn an_exception_that_is_enabled_sets_its_cause_and_no_flag() {
    let one = u64::from(1f32.to_bits());
    let divide = float(S, 3, 2, 4, 6);
    // Division by zero is bit 15 of the causes, bit 10 of those that are enabled, and bit 5 of the flags.
    let rig = trapped(divide, &[(2, one)], 1 << 10 | 0x3_0040);
    assert_eq!(rig.cpu.float_control(), 1 << 10 | 1 << 15 | 0x40);
    let mut rig = Rig::new(&[divide, NOP]);
    rig.cpu.set_float(2, one);
    rig.run_words(2);
    assert_eq!(rig.cpu.float_control(), 1 << 15 | 1 << 5);
    assert_eq!(rig.cpu.float(6), u64::from(f32::INFINITY.to_bits()));
    // The next one clears the causes and keeps the flags. MOV changes nothing.
    for (word, control) in
        [(float(S, 0, 2, 2, 6), 1 << 5), (float(S, 6, 2, 0, 6), 1 << 15 | 1 << 5)]
    {
        let mut rig = Rig::new(&[divide, word, NOP]);
        rig.cpu.set_float(2, one);
        rig.run_words(3);
        assert_eq!(rig.cpu.float_control(), control);
    }
}

#[test]
fn codes_and_formats_that_do_not_exist_are_unimplemented_operations() {
    for word in [
        float(S, 16, 2, 4, 6),
        float(S, 32, 2, 4, 6),
        float(D, 33, 2, 4, 6),
        float(S, 34, 2, 4, 6),
        float(D, 47, 2, 4, 6),
        float(W, 0, 2, 4, 6),
        float(W, 36, 2, 4, 6),
        float(L, 5, 2, 4, 6),
        float(L, 48, 2, 4, 6),
        float(18, 0, 2, 4, 6),
        float(31, 0, 2, 4, 6),
        cop(1, 3, 0, 0),
        cop(1, 7, 0, 0),
        cop(1, 9, 0, 0),
    ] {
        // Only E is set, whatever was there before.
        let rig = trapped(word, &[], 0x1_F07C);
        assert_eq!(rig.cpu.float_control(), 1 << 17 | 0x7C, "{word:X}");
    }
}

#[test]
fn ctc1_writes_first_and_then_raises_what_is_enabled() {
    for (value, raised) in [
        (1 << 17, true),
        (1 << 16 | 1 << 11, true),
        (1 << 12 | 1 << 7, true),
        (1 << 16, false),
        (1 << 16 | 0x780, false),
        (0xFFC, false),
    ] {
        let mut rig = Rig::new(&[cop(1, 6, 1, 31), NOP]).with(&[(1, value)]);
        rig.run_to(if raised { GENERAL } else { START + 4 });
        assert_eq!(u64::from(rig.cpu.float_control()), value);
        assert!(!raised || rig.code() == 15);
    }
}
