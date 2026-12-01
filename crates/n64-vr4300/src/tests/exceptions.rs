//! Exceptions, their order, interrupts, the timer, resets, and modes.

use super::asm::*;
use super::rig::*;
use crate::register;

const GENERAL: u64 = 0xFFFF_FFFF_8000_0180;
const BOOT: u64 = 0xFFFF_FFFF_BFC0_0000;

/// All interrupts are enabled.
const ENABLED: u64 = STATUS | 0xFF01;

#[test]
fn an_exception_sets_epc_cause_and_exl() {
    for (word, code) in [
        (SYSCALL, 8),
        (BREAK | 0x1234 << 6, 9),
        // Codes that do not exist: in SPECIAL, REGIMM and alone, and COP3.
        (special(1, 0, 0, 0, 0), 10),
        (regimm(4, 0, 0), 10),
        (imm(0x1C, 0, 0, 0), 10),
        (imm(0x13, 0, 0, 0), 10),
        (imm(0x33, 0, 0, 0), 10),
        (imm(0x3B, 0, 0, 0), 10),
        // RFE of older processors, and a code of BC0 that does not exist.
        (system(0x10), 10),
        (cop(0, 8, 4, 0), 10),
    ] {
        for (bev, vector) in [(0, GENERAL), (0x40_0000, BOOT + 0x380)] {
            let mut rig = Rig::new(&[NOP, word]).with_system(register::STATUS, STATUS | bev);
            rig.run_to(vector);
            assert_eq!(rig.code(), code, "{word:X}");
            assert_eq!(rig.cpu.system(register::EPC), START + 4);
            assert_eq!(rig.cpu.system(register::CAUSE) >> 31 & 1, 0);
            assert_eq!(rig.cpu.system(register::STATUS) as u32, (STATUS | bev | 2) as u32);
        }
    }
}

#[test]
fn an_exception_in_a_delay_slot_has_the_address_of_the_branch() {
    for branch in [beq(0, 0, 5), bne(0, 0, 5), beql(0, 0, 5), jr(1)] {
        let mut rig = Rig::new(&[NOP, branch, SYSCALL]).with(&[(1, START)]);
        rig.run_to(GENERAL);
        assert_eq!(rig.cpu.system(register::EPC), START + 4, "{branch:X}");
        assert_eq!(rig.cpu.system(register::CAUSE) >> 31 & 1, 1);
    }
    // But not after it, and not in a slot that does nothing.
    let mut rig = Rig::new(&[beql(0, 1, 5), SYSCALL, SYSCALL]).with(&[(1, 1)]);
    rig.run_to(GENERAL);
    assert_eq!(rig.cpu.system(register::EPC), START + 8);
    assert_eq!(rig.cpu.system(register::CAUSE) >> 31 & 1, 0);
}

#[test]
fn with_exl_an_exception_keeps_epc_and_bd() {
    let mut rig = Rig::new(&[beq(0, 0, 5), SYSCALL]);
    rig = rig.with_system(register::EPC, 0x1234).with_system(register::STATUS, STATUS | 2);
    rig.run_to(GENERAL);
    assert_eq!(rig.cpu.system(register::EPC), 0x1234);
    assert_eq!((rig.code(), rig.cpu.system(register::CAUSE) >> 31 & 1), (8, 0));
}

#[test]
fn a_coprocessor_that_is_not_usable_is_named_in_cause() {
    // In User mode with 64-bit addresses, at address 0 for the program.
    let user = |status: u64, word: u32| {
        let mut rig = Rig::new(&[word]);
        rig.cpu.tlb.write(0, 0x1F_E000, 0, [0x1F, 0x4000 | 0x1F]);
        rig.cpu.set_system(register::STATUS, status | 0x30);
        rig.cpu.set_pc(u64::from(PROGRAM));
        rig.run_to(GENERAL);
        (rig.code(), rig.cpu.system(register::CAUSE) >> 28 & 3)
    };
    for word in [mfc0(1, 0), mtc0(1, 0), TLBP, ERET, cache(0, 0, 0), cop(0, 1, 1, 0)] {
        assert_eq!(user(0, word), (11, 0), "{word:X}");
    }
    let kernel = |word: u32| {
        let mut rig = Rig::new(&[word]).with_system(register::STATUS, 0);
        rig.run_to(GENERAL);
        (rig.code(), rig.cpu.system(register::CAUSE) >> 28 & 3)
    };
    // CP1 comes before the address of a load, and before codes that do not exist.
    for word in [cop(1, 0, 1, 0), float(16, 0, 0, 0, 0), imm(0x31, 0, 0, 1), cop(1, 8, 9, 0)] {
        assert_eq!(kernel(word), (11, 1), "{word:X}");
    }
    for word in [cop(2, 0, 1, 0), imm(0x32, 0, 0, 0), imm(0x3E, 0, 0, 0)] {
        assert_eq!(kernel(word), (11, 2), "{word:X}");
    }
}

#[test]
fn instructions_with_64_bits_do_not_exist_in_32_bit_user_and_supervisor_mode() {
    let words = [
        special(0x14, 0, 0, 0, 0),
        special(0x1C, 0, 0, 0, 0),
        special(0x1F, 0, 0, 0, 0),
        special(0x2C, 0, 0, 0, 0),
        special(0x38, 0, 0, 0, 0),
        special(0x3F, 0, 0, 0, 0),
        imm(0x18, 0, 0, 0),
        imm(0x1A, 0, 0, 0),
        imm(0x27, 0, 0, 0),
        imm(0x2C, 0, 0, 0),
        imm(0x34, 0, 0, 0),
        imm(0x37, 0, 0, 0),
        imm(0x3C, 0, 0, 0),
        imm(0x3F, 0, 0, 0),
        cop(0, 1, 0, 0),
        cop(1, 1, 0, 0),
        cop(1, 5, 0, 0),
        float(16, 8, 0, 0, 0),
        float(17, 37, 0, 0, 0),
        float(21, 32, 0, 0, 0),
    ];
    for word in words {
        // User, Supervisor, and both with 64 bits, where the TLB is needed for the program.
        for (mode, exists) in [(0x10, false), (0x08, false), (0x30, true), (0x48, true), (0, true)]
        {
            let mut rig = Rig::new(&[word]);
            rig.cpu.tlb.write(0, 0x1F_E000, 0, [0x1F, 0x4000 | 0x1F]);
            rig.cpu.set_system(register::STATUS, STATUS | mode);
            rig.cpu.set_pc(u64::from(PROGRAM));
            rig.run_to(if exists { u64::from(PROGRAM) + 4 } else { GENERAL });
            assert!(exists || rig.code() == 10, "{word:X} in {mode:X}");
        }
    }
}

#[test]
fn what_is_known_early_of_an_instruction_is_what_it_then_raises() {
    use crate::processor::Exception;
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let mut raised = [0; 4];
    for _ in 0..60_000 {
        // Mostly those that can be wrong.
        let opcode = random.one(&[0, 0, 1, 0x10, 0x11, 0x11, 0x12, 0x2F, 0x40]);
        let word = random.next() as u32;
        let word = if opcode == 0x40 { word } else { word & 0x03FF_FFFF | opcode << 26 };
        let status = random.one(&[0, 0x1000_0000, 0x2000_0000, 0x4000_0000, 0xF000_0000])
            | random.one(&[0, 0x10, 0x08, 0x30, 0x48]);
        let mut rig = Rig::new(&[word]);
        rig.cpu.tlb.write(0, 0x1F_E000, 0, [0x1F, 0x4000 | 0x1F]);
        rig.cpu.set_system(register::STATUS, status);
        rig.cpu.set_pc(u64::from(PROGRAM));
        rig.run_to(u64::from(PROGRAM));
        let early = rig.cpu.raises_early();
        rig.cpu.scratch.until = u64::MAX;
        let mut flow = rig.cpu.flow();
        let found = match rig.cpu.execute(&mut rig.bus, &mut flow) {
            Err(crate::processor::Halt::Raised(
                exception @ (Exception::Syscall
                | Exception::Break
                | Exception::Reserved
                | Exception::Unusable(_)),
            )) => Some(exception),
            _ => None,
        };
        assert_eq!(early, found, "{word:X} with Status {status:X}");
        raised[match found {
            None => 0,
            Some(Exception::Reserved) => 1,
            Some(Exception::Unusable(_)) => 2,
            Some(_) => 3,
        }] += 1;
    }
    assert!(raised.iter().all(|&count| count > 300), "{raised:?}");
}

#[test]
fn the_exceptions_of_one_instruction_are_in_the_manuals_order() {
    // The address is no multiple of 4, not allowed, and then not in the TLB. Each is found before the next.
    let check = |word: u32, base: u64, watch: u64| {
        let mut rig = Rig::new(&[word]).with(&[(1, base)]);
        rig = rig.with_system(register::WATCH_LO, watch);
        rig.bus.bad = 0x4000;
        for _ in 0..100 {
            if rig.cpu.system(register::STATUS) & 2 != 0 {
                return rig.code();
            }
            rig.step();
        }
        0
    };
    assert_eq!(check(lw(2, 1, 1), 0, 0), 4);
    assert_eq!(check(lw(2, 0, 1), 0, 0), 2);
    assert_eq!(check(sw(2, 0, 1), 0, 0), 3);
    // Watch comes before a bus error, and only for what it is set for.
    assert_eq!(check(lw(2, 0, 1), UNCACHED, 0), 7);
    assert_eq!(check(lw(2, 0, 1), DATA, 0), 7);
    assert_eq!(check(lw(2, 4, 1), UNCACHED, 0x4002), 23);
    assert_eq!(check(lw(2, 0, 1), DATA, 0x4002), 23);
    assert_eq!(check(lw(2, 0, 1), DATA, 0x4001), 7);
    assert_eq!(check(sw(2, 0, 1), DATA, 0x4001), 23);
    assert_eq!(check(lw(2, 8, 1), DATA, 0x4002), 7);
    // Never for CACHE, here Create_Dirty_Exclusive.
    assert_eq!(check(cache(0x0D, 0, 1), DATA, 0x4003), 0);
}

#[test]
fn watch_does_nothing_with_exl() {
    let mut rig = Rig::new(&[lw(2, 0, 1)]).with(&[(1, DATA)]);
    rig = rig.with_system(register::WATCH_LO, 0x4002).with_system(register::STATUS, STATUS | 2);
    rig.run_words(1);
}

#[test]
fn a_bus_error_names_the_instruction_and_no_address() {
    for (base, word, code) in
        [(UNCACHED, lw(2, 0, 1), 7), (DATA, lw(2, 4, 1), 7), (DATA, sw(2, 8, 1), 7)]
    {
        let mut rig = Rig::new(&[word, NOP, NOP]).with(&[(1, base), (2, 99)]);
        rig.cpu.cop0.bad_vaddr = 0x77;
        rig.bus.bad = 0x4000;
        rig.run_to(GENERAL);
        assert_eq!((rig.code(), rig.cpu.register(2)), (code, 99));
        assert_eq!(rig.cpu.system(register::EPC), START);
        assert_eq!(rig.cpu.system(register::BAD_VADDR), 0x77);
        // The line is not valid, so it is read again.
        rig.bus.bad = u32::MAX;
        rig.bus.calls.clear();
        rig.bus.set_word(0x180, ERET);
        rig.cpu.code.tags = [0; 512];
        rig.cpu.set_pc(GENERAL);
        rig.run_words(1);
        let is_data =
            |call: &Call| matches!(call, Call::Read(0x4000, _) | Call::ReadLine(0x4000, 4));
        assert_eq!(rig.calls().iter().filter(|call| is_data(call)).count(), 1);
    }
    // For an instruction, it comes when its turn does. A jump before it goes elsewhere.
    for (base, bad) in [(START, PROGRAM + 32), (START + 0x2000_0000, PROGRAM + 32)] {
        let mut rig = Rig::new(&[NOP; 12]);
        rig.cpu.code.tags = [0; 512];
        rig.bus.bad = bad;
        rig.cpu.set_pc(base);
        rig.run_to(GENERAL);
        assert_eq!((rig.code(), rig.cpu.system(register::EPC)), (6, base + 32));
        assert_eq!(rig.bus.asked, rig.calls().len());
    }
}

#[test]
fn a_fault_of_a_slot_that_does_nothing_is_none() {
    // The branch is the last word of a line, and the next line cannot be read.
    let mut rig = Rig::new(&[NOP, NOP, NOP, NOP, NOP, NOP, beql(0, 1, 2), NOP]);
    rig = rig.with(&[(1, 1)]);
    let at = START + 24;
    let mut moved = rig.clone();
    moved.bus.set_words(PROGRAM, &[NOP, NOP, NOP, NOP, NOP, NOP, NOP, beql(0, 1, 0x20)]);
    moved.cpu.code.tags = [0; 512];
    moved.bus.bad = PROGRAM + 32;
    moved.cpu.set_pc(at);
    // The slot itself is at the bad line. So its fault is dropped, and the one after it is found.
    moved.run_to(GENERAL);
    assert_eq!((moved.code(), moved.cpu.system(register::EPC)), (6, START + 36));
}

#[test]
fn a_jump_to_a_bad_address_is_an_error_at_that_address() {
    for target in [START + 2, START + 1, START + 3] {
        let mut rig = Rig::new(&[jr(1), addiu(2, 0, 5)]).with(&[(1, target)]);
        rig.run_to(GENERAL);
        assert_eq!((rig.code(), rig.cpu.register(2)), (4, 5));
        assert_eq!(rig.cpu.system(register::EPC), target);
        assert_eq!(rig.cpu.system(register::BAD_VADDR), target);
        assert_eq!(rig.cpu.system(register::CAUSE) >> 31 & 1, 0);
    }
}

#[test]
fn the_line_after_an_instruction_that_raises_an_exception_in_ex_is_not_read() {
    // The eighth word of a line. "No request is issued to the external memory" (4.7.3).
    let reads = |word: u32, registers: &[(usize, u64)]| {
        let mut rig = Rig::new(&[NOP, NOP, NOP, NOP, NOP, NOP, NOP, word]).with(registers);
        rig.cpu.code.tags = [0; 512];
        rig.warm(START, 8);
        rig.warm(0xFFFF_FFFF_8000_0180, 32);
        rig.run_to(GENERAL);
        rig.calls()
    };
    for word in [SYSCALL, BREAK, imm(0x1C, 0, 0, 0), cop(2, 0, 0, 0)] {
        assert_eq!(reads(word, &[]), [], "{word:X}");
    }
    // An exception in DC comes too late for that: the next instruction is fetched a cycle before.
    for (word, value) in [(special(0x20, 1, 1, 1, 0), 0x7FFF_FFFF), (lw(1, 1, 1), DATA)] {
        assert_eq!(reads(word, &[(1, value)]), [Call::ReadLine(PROGRAM + 32, 8)], "{word:X}");
    }
}

#[test]
fn an_instruction_that_was_not_fetched_is_fetched_if_there_is_no_exception_after_all() {
    // The floating point unit is enabled just in time for the last word of the line.
    let words = [
        NOP,
        NOP,
        NOP,
        NOP,
        NOP,
        mtc0(1, register::STATUS),
        NOP,
        float(16, 5, 0, 0, 0),
        addiu(2, 0, 7),
        addiu(3, 0, 8),
    ];
    let mut rig = Rig::new(&words).with(&[(1, STATUS)]).with_system(register::STATUS, 0x1000_0000);
    rig.cpu.code.tags = [0; 512];
    rig.warm(START, 8);
    rig.run_words(10);
    assert_eq!((rig.cpu.register(2), rig.cpu.register(3)), (7, 8));
}

#[test]
fn an_interrupt_needs_its_bit_ie_and_neither_exl_nor_erl() {
    for pin in 0..5 {
        let mask = 1u64 << (10 + pin);
        for (status, taken) in [
            (STATUS | mask | 1, true),
            (STATUS | mask, false),
            (STATUS | 0xFF00 & !mask | 1, false),
            (STATUS | mask | 3, false),
            (STATUS | mask | 5, false),
        ] {
            let mut rig = Rig::new(&[NOP, NOP]).with_system(register::STATUS, status);
            rig.bus.pins = 1 << pin;
            rig.run_to(if taken { GENERAL } else { START + 8 });
            assert_eq!(rig.cpu.system(register::CAUSE) as u32 & 0xFF00, mask as u32);
            if taken {
                assert_eq!((rig.code(), rig.cpu.system(register::EPC)), (0, START));
            }
        }
    }
}

#[test]
fn software_can_raise_two_interrupts() {
    for bit in [0x100, 0x200] {
        let words = [mtc0(1, register::CAUSE), NOP, NOP, NOP, NOP, NOP];
        let mut rig = Rig::new(&words).with(&[(1, bit)]).with_system(register::STATUS, ENABLED);
        rig.run_to(GENERAL);
        assert_eq!(rig.cpu.system(register::CAUSE) as u32 & 0xFF00, bit as u32);
    }
    // All other bits of Cause are read-only.
    let words = [mtc0(1, register::CAUSE), NOP, NOP, NOP];
    let mut rig = Rig::new(&words).with(&[(1, u64::MAX)]);
    rig.run_words(4);
    assert_eq!(rig.cpu.system(register::CAUSE), 0x300);
}

#[test]
fn the_timer_raises_its_interrupt_when_count_is_compare() {
    let mut rig = Rig::new(&[NOP; 40]).with_system(register::STATUS, ENABLED);
    let start = rig.run_words(2);
    let count = rig.cpu.system(register::COUNT);
    rig.cpu.set_system(register::COMPARE, count + 5);
    rig.run_to(GENERAL);
    assert_eq!(rig.cpu.system(register::CAUSE) as u32 & 0xFF00, 0x8000);
    // Count goes up with every second cycle. The instruction that is in DC then is aborted.
    let at = START + 8 + 4 * (2 * (start / 2 + 5) - start);
    assert_eq!(rig.cpu.system(register::EPC), at);
    // Writing Compare ends it, and writing Cause does not.
    rig.cpu.set_system(register::CAUSE, 0);
    assert_eq!(rig.cpu.system(register::CAUSE) & 0x8000, 0x8000);
    rig.cpu.set_system(register::COMPARE, 0);
    assert_eq!(rig.cpu.system(register::CAUSE) & 0x8000, 0);
}

#[test]
fn count_wraps_and_the_timer_comes_again_after_a_round() {
    let mut rig = Rig::new(&[NOP]);
    rig.cpu.set_system(register::COUNT, 0xFFFF_FFFF);
    rig.cpu.set_system(register::COMPARE, 2);
    let cop0 = &mut rig.cpu.cop0;
    let now = cop0.timer_at - 6;
    assert_eq!(cop0.count(now), 0xFFFF_FFFF);
    for (later, count, pending) in [(2, 0, false), (4, 1, false), (6, 2, true), (8, 3, true)] {
        cop0.tick(now + later);
        assert_eq!((cop0.count(now + later), cop0.cause & 0x8000 != 0), (count, pending));
    }
    assert_eq!(cop0.timer_at, now + 6 + (1 << 33));
    // Also when it looks late, and after more than one round.
    cop0.cause = 0;
    cop0.tick(now + 6 + 5 * (1 << 33) + 100);
    assert_eq!((cop0.cause, cop0.timer_at), (0x8000, now + 6 + 6 * (1 << 33)));
}

#[test]
fn an_exception_of_an_instruction_comes_before_an_interrupt() {
    for (word, registers, code) in [
        (SYSCALL, vec![], 8),
        (special(0x20, 1, 1, 2, 0), vec![(1, 0x7FFF_FFFF)], 12),
        (special(0x34, 1, 1, 0, 0), vec![], 13),
        (lw(2, 1, 1), vec![(1, DATA)], 4),
        (sw(2, 0, 1), vec![(1, 0x10_0000)], 3),
        // What raises nothing is aborted, and has done nothing.
        (lw(2, 0, 1), vec![(1, DATA), (2, 9)], 0),
        (sw(2, 0, 1), vec![(1, UNCACHED), (2, 9)], 0),
        (addiu(2, 0, 1), vec![(2, 9)], 0),
        (TLBWI, vec![(2, 9)], 0),
        (cache(0x0D, 0, 1), vec![(1, DATA), (2, 9)], 0),
        (beq(0, 0, 5), vec![(2, 9)], 0),
        (ERET, vec![(2, 9)], 0),
        // The cycles in EX pass, also more than once.
        (special(0x1E, 1, 1, 0, 0), vec![(2, 9)], 0),
    ] {
        let mut rig = Rig::new(&[word]).with(&registers).with_system(register::STATUS, ENABLED);
        rig.warm(GENERAL, 2);
        rig.run_words(0);
        let before = rig.clone();
        rig.bus.pins = 4;
        rig.run_to(GENERAL);
        assert_eq!(rig.code(), code, "{word:X}");
        assert_eq!(rig.cpu.system(register::EPC), START);
        if code == 0 {
            assert_eq!(rig.cpu.registers, before.cpu.registers, "{word:X}");
            assert_eq!(rig.cpu.tlb, before.cpu.tlb);
            assert_eq!(rig.cpu.data, before.cpu.data);
            assert_eq!(rig.calls(), []);
        }
    }
}

#[test]
fn an_interrupt_in_a_dropped_slot_goes_back_to_the_branch() {
    let mut rig = Rig::new(&[beql(0, 1, 5), SYSCALL, NOP]).with(&[(1, 1)]);
    rig = rig.with_system(register::STATUS, ENABLED);
    rig.run_words(1);
    rig.bus.pins = 1;
    rig.run_to(GENERAL);
    assert_eq!(rig.cpu.system(register::EPC), START);
    assert_eq!(rig.cpu.system(register::CAUSE) >> 31 & 1, 1);
    assert_eq!(rig.code(), 0);
}

#[test]
fn eret_goes_back_and_clears_one_level() {
    for (status, left) in [(2, 0), (4, 0), (6, 2)] {
        let target = if status & 4 != 0 { START + 12 } else { START + 8 };
        let mut rig = Rig::new(&[ERET, addiu(2, 0, 1), NOP, NOP, NOP]);
        rig = rig.with_system(register::STATUS, STATUS | status);
        rig =
            rig.with_system(register::EPC, START + 8).with_system(register::ERROR_EPC, START + 12);
        rig.run_to(target);
        // There is no delay slot.
        assert_eq!(rig.cpu.register(2), 0);
        assert_eq!(rig.cpu.system(register::STATUS) & 6, left);
    }
}

#[test]
fn resets_and_nmi_go_to_the_same_vector_with_their_own_status() {
    let prepared = || {
        let status = STATUS | 0xFF01 | 1 << 27;
        let mut rig = Rig::new(&[NOP, beq(0, 0, 5), NOP, NOP]).with(&[(3, 99)]);
        rig = rig.with_system(register::STATUS, status).with_system(register::WIRED, 5);
        rig.cpu.cop0.status |= 1 << 21;
        rig = rig.with_system(register::CONFIG, 0x0600_0003);
        rig.run_words(2);
        assert!(rig.cpu.pipe.delayed);
        rig
    };
    let [erl, sr, ts, bev, rp] = [1 << 2, 1 << 20, 1 << 21, 1 << 22, 1 << 27];
    let start = prepared().cpu.now();

    let mut rig = prepared();
    rig.cpu.cold_reset();
    rig.cpu.run(&mut rig.bus, start);
    assert_eq!((rig.cpu.pc(), rig.cpu.now()), (BOOT, start));
    let status = rig.cpu.system(register::STATUS);
    assert_eq!(status & (erl | sr | ts | bev | rp), erl | bev);
    assert_eq!(rig.cpu.system(register::WIRED), 0);
    assert_eq!(rig.cpu.system(register::RANDOM), 31);
    // EC is 7 for this console's clocks, EP is 0 and BE is 1 (figure 5-16).
    assert_eq!(rig.cpu.system(register::CONFIG), 0x7006_E463);

    let mut rig = prepared();
    rig.cpu.soft_reset();
    assert_eq!(rig.cpu.pc(), BOOT);
    let status = rig.cpu.system(register::STATUS);
    assert_eq!(status & (erl | sr | ts | bev | rp), erl | sr | bev);
    assert_eq!(rig.cpu.system(register::ERROR_EPC), START + 4);
    assert_eq!((rig.cpu.register(3), rig.cpu.system(register::WIRED)), (99, 5));
    // With ERL, ErrorEPC stays.
    rig.cpu.soft_reset();
    assert_eq!(rig.cpu.system(register::ERROR_EPC), START + 4);

    let mut rig = prepared();
    rig.cpu.nmi();
    rig.run_to(BOOT);
    let status = rig.cpu.system(register::STATUS);
    assert_eq!(status & (erl | sr | ts | bev | rp), erl | sr | bev | rp);
    assert_eq!(rig.cpu.system(register::ERROR_EPC), START + 4);
    assert_eq!(rig.cpu.register(3), 99);
}

#[test]
fn a_read_without_an_answer_stops_the_processor_until_a_reset() {
    let uncached = START + 0x2000_0000;
    for (program, pc, dead) in [
        (vec![lw(2, 0, 1)], START, 0x4000),
        (vec![lw(2, 0, 3)], START, 0x4000),
        (vec![sw(2, 4, 3)], START, 0x4000),
        // Fetches: the first one of a program, and a later one, with and without the cache.
        (vec![NOP; 16], START + 0x100, PROGRAM + 0x100),
        (vec![NOP; 16], uncached, PROGRAM),
        (vec![NOP; 16], uncached, PROGRAM + 12),
        // Fill in CACHE.
        (vec![cache(0x14, 0, 3)], START, 0x4000),
    ] {
        let mut rig = Rig::new(&program).with(&[(1, UNCACHED), (3, DATA)]);
        rig = rig.with_system(register::STATUS, ENABLED);
        rig.bus.dead = dead;
        rig.cpu.set_pc(pc);
        rig.cpu.run(&mut rig.bus, 1000);
        assert!(rig.cpu.is_stopped());
        assert_eq!(rig.cpu.now(), 1000);
        let calls = rig.calls();
        // Neither an interrupt nor an NMI helps, and time goes on.
        rig.bus.pins = 1;
        rig.cpu.nmi();
        rig.cpu.run(&mut rig.bus, 2000);
        assert_eq!((rig.cpu.now(), rig.cpu.pc()), (2000, rig.clone().cpu.pc()));
        rig.cpu.run(&mut rig.bus, u64::MAX);
        assert_eq!(rig.cpu.now(), 2000);
        assert_eq!(rig.calls(), calls);
        // A state says so too.
        let mut io = forge_state::StateIo::save();
        io.io(&mut rig.cpu);
        let mut loaded = Rig::new(&[]);
        let mut io = forge_state::StateIo::load(io.into_bytes());
        io.io(&mut loaded.cpu);
        assert_eq!(io.failed(), None);
        assert_eq!(loaded.cpu, rig.cpu);
        loaded.cpu.run(&mut loaded.bus, 3000);
        assert!(loaded.cpu.is_stopped() && loaded.calls().is_empty());
        for is_cold in [true, false] {
            for start in [&rig, &loaded] {
                let mut rig = start.clone();
                rig.bus.pins = 0;
                if is_cold {
                    rig.cpu.cold_reset();
                } else {
                    rig.cpu.soft_reset();
                }
                assert!(!rig.cpu.is_stopped());
                rig.run_to(BOOT + 8);
            }
        }
    }
}
