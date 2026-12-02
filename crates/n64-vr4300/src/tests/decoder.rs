//! Every encoding of the manual's opcode tables, run as a program would run it, with random values in the fields that are not
//! part of the code. What a table names is not a reserved instruction. What it marks as reserved is one, or is the exception
//! that the manual gives instead. The tables are figure 16-1 (16.7) and figure 17-3 (17.6).

use super::asm::*;
use super::rig::*;
use crate::processor::Vr4300;
use crate::register;

/// What an instruction has to raise, if it raises anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expected {
    /// Anything but a reserved instruction, a coprocessor that is not usable, or an unimplemented operation. Other exceptions
    /// (addresses, traps, SYSCALL, BREAK) can come from the random fields.
    Named,
    /// A reserved instruction (code 10).
    Reserved,
    /// A coprocessor that is not usable (code 11), with CE.
    Unusable(u64),
    /// A floating point exception with only E among the causes (code 15).
    Unimplemented,
}
use Expected::{Named, Reserved, Unimplemented, Unusable};

/// Status after a cold reset (6.4.4): ERL and BEV.
const COLD: u64 = 0x0040_0004;
const KX: u64 = 0x80;
const CU1: u64 = 1 << 29;
const CU2: u64 = 1 << 30;
const CU3: u64 = 1 << 31;
/// Where the game's code runs from: DMEM, uncached in kseg1.
const DMEM: u64 = 0xFFFF_FFFF_A400_0040;

/// Runs one instruction after a cold reset, with some bits of Status added, and gives its exception code, if it raised one.
fn run(word: u32, more: u64) -> Option<(u64, u64, u32)> {
    let mut rig = Rig::new(&[]);
    rig.cpu = Vr4300::new();
    rig.bus.set_words(0x0400_0040, &[word, 0, 0, 0, 0, 0, 0, 0]);
    let status = rig.cpu.system(register::STATUS);
    assert_eq!(status as u32 & 0x0FFF_FFFF, COLD as u32 & 0x0FFF_FFFF);
    rig.cpu.set_system(register::STATUS, status | more);
    rig.cpu.set_pc(DMEM);
    rig.cpu.run(&mut rig.bus, 400);
    let cause = rig.cpu.system(register::CAUSE);
    let raised = rig.cpu.system(register::STATUS) & 2 != 0 && rig.cpu.system(register::EPC) == DMEM;
    raised.then(|| (cause >> 2 & 31, cause >> 28 & 3, rig.cpu.float_control()))
}

/// Checks one encoding in one state.
#[track_caller]
fn check(word: u32, more: u64, expected: Expected, row: &str) {
    let got = run(word, more);
    let fits = match (expected, got) {
        (Named, None) => true,
        (Named, Some((code, _, control))) => {
            code != 10 && code != 11 && (code != 15 || control >> 17 & 1 == 0)
        }
        (Reserved, Some((10, _, _))) => true,
        (Unusable(unit), Some((11, ce, _))) => ce == unit,
        (Unimplemented, Some((15, _, control))) => control >> 12 & 0x3F == 0x20,
        _ => false,
    };
    assert!(fits, "{row}: {word:08X} with Status bits {more:X} gave {got:?}, and not {expected:?}");
}

/// Some encodings with random values in the bits that a mask leaves free.
fn words(random: &mut Random, fixed: u32, free: u32) -> Vec<u32> {
    (0..6).map(|_| fixed | random.next() as u32 & free).collect()
}

/// Both sizes of addresses in Kernel mode, which are the same for all instructions (6.3.5).
const KERNEL: [u64; 2] = [0, KX];

#[test]
fn every_code_of_the_cpu_opcode_table_is_what_figure_16_1_says() {
    let mut random = Random(0x16_0001);
    for opcode in (0..64u32).filter(|code| ![0, 1, 0x10, 0x11, 0x12].contains(code)) {
        let row = "figure 16-1, Opcode";
        let unit = match opcode {
            0x31 | 0x35 | 0x39 | 0x3D => Some((1, CU1)),
            0x32 | 0x36 | 0x3A | 0x3E => Some((2, CU2)),
            _ => None,
        };
        for word in words(&mut random, opcode << 26, 0x03FF_FFFF) {
            for kx in KERNEL {
                match unit {
                    // "*": reserved. 0x13 is COP3 (1.4.5), and is so also with CU3.
                    None if [0x13, 0x1C, 0x1D, 0x1E, 0x1F, 0x33, 0x3B].contains(&opcode) => {
                        check(word, kx, Reserved, row);
                        check(word, kx | CU3, Reserved, row);
                    }
                    None => check(word, kx, Named, row),
                    // LWC1 to SDC1 and LWC2 to SDC2 need their coprocessor (6.4.12).
                    Some((unit, bit)) => {
                        check(word, kx, Unusable(unit), row);
                        check(word, kx | bit, Named, row);
                    }
                }
            }
        }
    }
}

#[test]
fn every_function_of_special_is_what_figure_16_1_says() {
    let mut random = Random(0x16_0002);
    let reserved = [0x01, 0x05, 0x0A, 0x0B, 0x0E, 0x15, 0x28, 0x29, 0x35, 0x37, 0x39, 0x3D];
    for function in 0..64u32 {
        let expected = if reserved.contains(&function) { Reserved } else { Named };
        for word in words(&mut random, function, 0x03FF_FFC0) {
            for kx in KERNEL {
                check(word, kx, expected, "figure 16-1, SPECIAL function");
            }
        }
    }
}

#[test]
fn every_code_of_regimm_is_what_figure_16_1_says() {
    let mut random = Random(0x16_0003);
    let named = [0, 1, 2, 3, 8, 9, 10, 11, 12, 14, 16, 17, 18, 19];
    for rt in 0..32u32 {
        let expected = if named.contains(&rt) { Named } else { Reserved };
        for word in words(&mut random, 1 << 26 | rt << 16, 0x03E0_FFFF) {
            for kx in KERNEL {
                check(word, kx, expected, "figure 16-1, REGIMM rt");
            }
        }
    }
}

/// What the table of COPz rs (figure 16-1) says for CP0 and CP2: MF, DMF, CF, MT, DMT and CT, BC, and CO. The rest has a gamma.
fn copz(rs: u32, rt: u32) -> Expected {
    match rs {
        0 | 1 | 2 | 4 | 5 | 6 | 16.. => Named,
        // The table of COPz rt: BCF, BCT, BCFL and BCTL.
        8 if rt < 4 => Named,
        _ => Reserved,
    }
}

#[test]
fn every_code_of_cp0_is_what_figure_16_1_says_also_without_cu0_in_kernel_mode() {
    let mut random = Random(0x16_0004);
    for rs in 0..32u32 {
        for word in words(&mut random, 0x10 << 26 | rs << 21, 0x001F_FFFF) {
            let mut expected = copz(rs, word >> 16 & 31);
            // CP0 Function: 16 has a xi, which is a reserved instruction on the VR4300. A phi does nothing.
            if rs >= 16 && word & 63 == 0x10 {
                expected = Reserved;
            }
            for kx in KERNEL {
                check(word, kx, expected, "figure 16-1, COPz rs, COPz rt and CP0 Function");
            }
        }
    }
    // Each function of CO by itself, with the other bits 0.
    for function in 0..64u32 {
        let expected = if function == 0x10 { Reserved } else { Named };
        check(system(function), 0, expected, "figure 16-1, CP0 Function");
    }
}

#[test]
fn every_code_of_cp2_needs_cu2_and_then_is_what_figure_16_1_says() {
    let mut random = Random(0x16_0005);
    for rs in 0..32u32 {
        for word in words(&mut random, 0x12 << 26 | rs << 21, 0x001F_FFFF) {
            for kx in KERNEL {
                check(word, kx, Unusable(2), "6.4.12");
                check(
                    word,
                    kx | CU2,
                    copz(rs, word >> 16 & 31),
                    "figure 16-1, COPz rs and COPz rt",
                );
            }
        }
    }
}

/// What figure 17-3 and table 17-1 say about a format and a function of CP1.
fn float_function(format: u32, function: u32) -> Expected {
    let single_or_double = format == 16 || format == 17;
    match function {
        // ADD to NEG, and ROUND, TRUNC, CEIL and FLOOR to L and W.
        0..=15 if single_or_double => Named,
        // CVT.S and CVT.D, but not to the same format (8.2.7), and CVT.W and CVT.L.
        32 if format != 16 => Named,
        33 if format != 17 => Named,
        36 | 37 if single_or_double => Named,
        // C.cond.
        48..=63 if single_or_double => Named,
        _ => Unimplemented,
    }
}

#[test]
fn every_code_of_cp1_needs_cu1_and_then_is_what_figure_17_3_says() {
    let mut random = Random(0x17_0003);
    for rs in 0..32u32 {
        for word in words(&mut random, 0x11 << 26 | rs << 21, 0x001F_FFFF) {
            let expected = match rs {
                0 | 1 | 2 | 4 | 5 | 6 => Named,
                // BC: BCF, BCT, BCFL and BCTL. The others have "*" in figure 17-3: a reserved instruction.
                8 if word >> 16 & 31 < 4 => Named,
                8 => Reserved,
                16 | 17 | 20 | 21 => float_function(rs, word & 63),
                // Gamma in figure 17-3: an unimplemented operation. Figure 16-1's gamma would make it a reserved instruction for any COPz.
                _ => Unimplemented,
            };
            // CTC1 can enable a cause that it writes, which is a floating point exception of its own (17.5).
            let word = if rs == 6 { word & !(0x3F << 7) } else { word };
            for kx in KERNEL {
                check(word, kx, Unusable(1), "6.4.12");
                for fr in [0, 1 << 26] {
                    check(word, kx | CU1 | fr, expected, "figure 17-3 and table 17-1");
                }
            }
        }
    }
    // Each format and function, with the other bits 0.
    for format in 16..24 {
        for function in 0..64 {
            let expected = match format {
                16 | 17 | 20 | 21 => float_function(format, function),
                _ => Unimplemented,
            };
            check(float(format, function, 2, 4, 6), CU1, expected, "figure 17-3 and table 17-1");
        }
    }
}

/// A program at address 0 in User or Supervisor mode, mapped by the TLB, with some bits of Status.
fn in_mode(word: u32, status: u64) -> Option<u64> {
    let mut rig = Rig::new(&[]);
    rig.bus.set_words(PROGRAM, &[word, 0, 0, 0, 0, 0, 0, 0]);
    rig.cpu.code.tags = [0; 512];
    rig.cpu.tlb.write(0, 0x1F_E000, 0, [0x1F, 0x4000 | 0x1F]);
    rig.cpu.set_system(register::STATUS, status);
    rig.cpu.set_pc(u64::from(PROGRAM));
    let start = rig.cpu.now();
    rig.cpu.run(&mut rig.bus, start + 400);
    let raised = rig.cpu.system(register::STATUS) & 2 != 0
        && rig.cpu.system(register::EPC) == u64::from(PROGRAM);
    raised.then(|| rig.cpu.system(register::CAUSE) >> 2 & 31)
}

#[test]
fn instructions_with_64_bits_are_reserved_only_in_32_bit_user_and_supervisor_mode() {
    // Those with an epsilon in figure 16-1, and an eta in figure 17-3. 6.4.13 says that they are reserved instructions in 32-bit
    // User and Supervisor mode. For those of CP1, figure 17-3 says that they are unimplemented operations, but their own pages
    // say that they are reserved instructions, which is used here.
    let wide = [
        0x18 << 26,
        0x19 << 26,
        0x1A << 26,
        0x1B << 26,
        0x27 << 26 | 0x1000,
        0x2C << 26,
        0x2D << 26,
        0x34 << 26,
        0x37 << 26,
        0x3C << 26,
        0x3F << 26,
        0x14,
        0x16,
        0x17,
        0x1C,
        0x1D,
        0x1E,
        0x1F,
        0x2C,
        0x2D,
        0x2E,
        0x2F,
        0x38,
        0x3A,
        0x3B,
        0x3C,
        0x3E,
        0x3F,
        cop(0, 1, 2, 14),
        cop(0, 5, 2, 14),
        cop(1, 1, 2, 4),
        cop(1, 5, 2, 4),
        float(16, 8, 2, 0, 4),
        float(17, 11, 2, 0, 4),
        float(16, 37, 2, 0, 4),
        float(21, 32, 2, 0, 4),
        float(21, 33, 2, 0, 4),
    ];
    // CU0 and CU1, and User, Supervisor, and both with 64 bits.
    let units = 3 << 28;
    for word in wide {
        for (mode, reserved) in [(0x10, true), (0x08, true), (0x30, false), (0x48, false)] {
            let got = in_mode(word, units | mode);
            if reserved {
                assert_eq!(got, Some(10), "{word:08X} in {mode:X}");
            } else {
                assert!(got != Some(10) && got != Some(11), "{word:08X} in {mode:X}: {got:?}");
            }
        }
        // Without its coprocessor, that exception comes first (table 6-5).
        if word >> 26 == 0x10 || word >> 26 == 0x11 {
            assert_eq!(in_mode(word, 0x10), Some(11), "{word:08X}");
        }
    }
}

#[test]
fn what_needs_cp0_is_allowed_in_kernel_mode_and_needs_cu0_elsewhere() {
    // CACHE, ERET, the TLB's instructions, MTC0 and MFC0, also of a register that does not exist (6.4.12, 5.2.4).
    for word in
        [cache(0x10, 0, 0), ERET, TLBR, TLBWI, TLBWR, TLBP, mtc0(0, 12), mfc0(2, 7), mfc0(2, 31)]
    {
        for kx in KERNEL {
            check(word, kx, Named, "6.4.12");
        }
        for mode in [0x10, 0x08, 0x30] {
            assert_eq!(in_mode(word, mode), Some(11), "{word:08X} in {mode:X}");
            let got = in_mode(word, 1 << 28 | mode);
            assert!(got != Some(10) && got != Some(11), "{word:08X} in {mode:X}: {got:?}");
        }
    }
    // LL and SC are for all modes, and need nothing (16.6).
    for word in [imm(0x30, 0, 2, 0x100), imm(0x38, 0, 2, 0x100)] {
        check(word, 0, Named, "16.6");
        assert_eq!(in_mode(word, 0x10), None);
    }
}

#[test]
fn cfc0_and_ctc0_do_nothing() {
    // A guess: their pages say that they are not valid for CP0, and no exception.
    let mut rig =
        Rig::new(&[cop(0, 2, 2, 12), cop(0, 6, 3, 12), NOP, NOP]).with(&[(2, 7), (3, 0x1234)]);
    let status = rig.cpu.system(register::STATUS);
    rig.run_words(4);
    assert_eq!((rig.cpu.register(2), rig.cpu.system(register::STATUS)), (7, status));
}
