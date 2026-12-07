//! Small programs: the scalar unit, jumps, the registers, BREAK and DMA.

mod common;

use common::*;
use n64_rsp::Rsp;

#[test]
fn a_new_rsp_is_halted_and_everything_else_is_zero() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.run_to(1000, &mut console);
    assert_eq!(rsp, Rsp::new());
    assert_eq!(rsp.read(1000, STATUS, &mut console), HALTED);
    assert_eq!(rsp.next_event(), None);
    assert_eq!(console.calls, []);
    rsp.write(1000, DMEM, 5, &mut console);
    rsp.reset(1234);
    let mut new = Rsp::new();
    new.clock = 1234;
    assert_eq!((rsp.next_event(), rsp), (None, new));
}

#[test]
fn scalar_instructions_calculate() {
    let (rsp, _) = run(&[
        addiu(1, 0, -5),
        ori(2, 0, 0x8001),
        lui(3, 0x8000),
        special(0x21, 4, 1, 2),           // addu
        special(0x23, 5, 0, 2),           // subu
        special(0x2a, 6, 3, 0),           // slt
        special(0x2b, 7, 3, 0),           // sltu
        special(0x27, 8, 0, 0),           // nor
        3 << 16 | 9 << 11 | 31 << 6 | 3,  // sra
        3 << 16 | 10 << 11 | 31 << 6 | 2, // srl
        special(0x04, 11, 1, 2),          // sllv by the lowest five bits of -5
        immediate(0x0a, 12, 1, -4),       // slti
        immediate(0x0b, 13, 1, -4),       // sltiu: both are large
        immediate(0x0c, 14, 1, 0xff00),   // andi
        addiu(0, 0, 77),
        BREAK,
    ]);
    let r = &rsp.scalar.r;
    assert_eq!(r[..4], [0, 0xffff_fffb, 0x8001, 0x8000_0000]);
    assert_eq!(r[4..8], [0x7ffc, 0xffff_7fff, 1, 0]);
    assert_eq!(r[8..12], [0xffff_ffff, 0xffff_ffff, 1, 0x0800_0000]);
    assert_eq!(r[12..15], [1, 1, 0xff00]);
}

#[test]
fn every_byte_of_a_scalar_access_wraps_within_dmem() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    let program = [
        lui(1, 0x1122),
        ori(1, 1, 0x3344),
        sw(1, 0xffe, 0),
        lw(2, 0x0ffe, 0),
        immediate(0x21, 3, 0, 0xfff),   // lh
        immediate(0x24, 4, 0, -0x1000), // lbu, at 0xf000
        BREAK,
    ];
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(100, &mut console);
    assert_eq!(rsp.scalar.r[1..5], [0x1122_3344, 0x1122_3344, 0x2233, 0x33]);
    assert_eq!(rsp.read(100, DMEM + 0xffc, &mut console), 0x1122);
    assert_eq!(rsp.read(100, DMEM, &mut console), 0x3344_0000);
}

#[test]
fn the_delay_slot_runs_and_links_come_after_it() {
    let (rsp, _) = run(&[
        jal(0x14),
        addiu(1, 1, 1), // the delay slot
        addiu(2, 2, 1), // after the call
        BREAK,
        NOP,
        addiu(3, 31, 0), // 14: the function
        jr(31),
        addiu(4, 0, 4),
    ]);
    assert_eq!(rsp.scalar.r[1..5], [1, 1, 8, 4]);
    assert_eq!(rsp.scalar.pc, 0x10);
}

#[test]
fn a_branch_that_is_not_taken_still_links_after_it_has_read_the_register() {
    // BGEZAL $31: it reads the register before it writes the link to it.
    let (rsp, _) = run(&[
        addiu(31, 0, -1),
        1 << 26 | 31 << 21 | 0x11 << 16 | 2,
        NOP,
        BREAK,
        addiu(1, 0, 1),
        BREAK,
    ]);
    assert_eq!((rsp.scalar.r[31], rsp.scalar.r[1]), (12, 0));
}

#[test]
fn the_program_wraps_at_the_end_of_imem() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &[BREAK]);
    rsp.write(0, IMEM + 0xffc, addiu(1, 1, 7), &mut console);
    rsp.write(0, PC, 0xffff_ffff, &mut console);
    assert_eq!(rsp.read(0, PC, &mut console), 0xffc);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(100, &mut console);
    assert_eq!((rsp.scalar.r[1], rsp.scalar.pc), (7, 4));
}

#[test]
fn opcodes_without_an_instruction_do_nothing_but_those_of_special_shift() {
    let (rsp, _) = run(&[
        addiu(1, 0, 0x7f4),
        0x11 << 26 | 0x3f_ffff,         // COP1
        0x30 << 26 | 1 << 21 | 2 << 16, // LL
        special(0x18, 3, 1, 1),         // MULT
        BREAK,
    ]);
    assert_eq!(rsp.scalar.r[2], 0);
    assert_eq!(rsp.scalar.r[3], 0x7f4 >> 20);
    let (rsp, _) = run(&[addiu(1, 0, 0x7e4), special(0x0c, 3, 1, 9), BREAK]);
    assert_eq!(rsp.scalar.r[3], 0x7e4 >> 4);
}

#[test]
fn break_halts_and_interrupts_only_when_it_should() {
    let (rsp, console) = run(&[BREAK]);
    assert_eq!((rsp.status(), console.calls.len()), (HALTED | BROKEN, 0));

    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &[NOP, BREAK]);
    rsp.write(10, STATUS, 1 | 1 << 8, &mut console);
    assert_eq!(rsp.read(10, STATUS, &mut console), 1 << 6);
    // The first step is after the write, and the second one is BREAK.
    rsp.run_to(11, &mut console);
    assert!(console.calls.is_empty());
    rsp.run_to(12, &mut console);
    assert_eq!(console.calls, [(12, Call::Interrupt(true))]);
    assert_eq!(rsp.read(12, STATUS, &mut console), HALTED | BROKEN | 1 << 6);
    rsp.write(13, STATUS, 1 << 2 | 1 << 3, &mut console);
    assert_eq!(console.calls[1], (13, Call::Interrupt(false)));
    assert_eq!(rsp.read(13, STATUS, &mut console), HALTED | 1 << 6);
}

#[test]
fn a_break_in_a_delay_slot_still_goes_to_the_target_afterwards() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(
        &mut rsp,
        &mut console,
        0,
        &[j(0x10), BREAK, addiu(1, 0, 1), BREAK, addiu(2, 0, 2), BREAK],
    );
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(100, &mut console);
    assert_eq!(rsp.read(100, PC, &mut console), 0x10);
    rsp.write(100, STATUS, 1, &mut console);
    rsp.run_to(200, &mut console);
    assert_eq!(rsp.scalar.r[1..3], [0, 2]);

    // Writing the program counter forgets the jump.
    load(
        &mut rsp,
        &mut console,
        200,
        &[j(0x10), BREAK, addiu(3, 0, 3), BREAK, addiu(4, 0, 4), BREAK],
    );
    rsp.write(200, STATUS, 1, &mut console);
    rsp.run_to(300, &mut console);
    rsp.write(300, PC, 8, &mut console);
    rsp.write(300, STATUS, 1, &mut console);
    rsp.run_to(400, &mut console);
    assert_eq!(rsp.scalar.r[3..5], [3, 0]);
}

#[test]
fn setting_and_clearing_the_same_flag_does_nothing() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    // All pairs at once: nothing but clearing "broken" happens.
    let pairs = 0x1ff_fffb;
    rsp.write(0, STATUS, pairs, &mut console);
    assert_eq!((rsp.read(0, STATUS, &mut console), console.calls.len()), (HALTED, 0));
    // All of the upper ones but halt, and then all of the lower ones but halt.
    rsp.write(0, STATUS, 0x155_5550, &mut console);
    assert_eq!(rsp.read(0, STATUS, &mut console), 0x7fe1);
    rsp.write(0, STATUS, pairs, &mut console);
    assert_eq!(rsp.read(0, STATUS, &mut console), 0x7fe1);
    rsp.write(0, STATUS, 0xaa_aaa8, &mut console);
    assert_eq!(rsp.read(0, STATUS, &mut console), HALTED);
    assert_eq!(console.calls, [(0, Call::Interrupt(true)), (0, Call::Interrupt(false))]);
}

#[test]
fn a_read_of_the_semaphore_takes_it_for_both_processors() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    assert_eq!(rsp.read(0, SEMAPHORE, &mut console), 0);
    assert_eq!(rsp.read(0, SEMAPHORE, &mut console), 1);
    load(&mut rsp, &mut console, 0, &[mfc0(1, 7), mtc0(0, 7), mfc0(2, 7), mfc0(3, 7), BREAK]);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(100, &mut console);
    assert_eq!(rsp.scalar.r[1..4], [1, 0, 1]);
    rsp.write(100, SEMAPHORE, 0x1234, &mut console);
    assert_eq!(rsp.read(100, SEMAPHORE, &mut console), 0);
}

#[test]
fn the_program_uses_the_rdps_registers_at_the_time_of_its_step() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    console.dpc[3] = 0x5000;
    rsp.write(0, DMEM, 0x4400_0000, &mut console);
    let program = [addiu(1, 0, 0x100), mtc0(1, 8), mfc0(2, 11), mtc0(1, 9), BREAK];
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(20, STATUS, 1, &mut console);
    rsp.run_to(100, &mut console);
    let expected =
        [(22, Call::WriteDpc(0, 0x144)), (23, Call::ReadDpc(3)), (24, Call::WriteDpc(1, 0x144))];
    assert_eq!(console.calls, expected);
    assert_eq!(rsp.scalar.r[2], 0x5000 ^ 23);
}

#[test]
fn the_memories_and_registers_are_there_again_and_again() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.write(0, DMEM + 0x10, 1, &mut console);
    rsp.write(0, IMEM + 0x10, 2, &mut console);
    rsp.write(0, DMA_RAM, 0xff12_345f, &mut console);
    rsp.write(0, DMA_READ, 0, &mut console);
    assert_eq!(rsp.read(0, 0x0403_e013, &mut console), 1);
    assert_eq!(rsp.read(0, 0x0403_f010, &mut console), 2);
    assert_eq!(rsp.read(0, 0x0407_ffe4, &mut console), 0x12_3458);
    // After the one row.
    assert_eq!(rsp.read(5, 0x0404_0024, &mut console), 0x12_3460);
    rsp.write(5, 0x040b_ffe0, 0x124, &mut console);
    assert_eq!(rsp.read(5, PC, &mut console), 0x124);
    assert_eq!(rsp.read(5, PC + 4, &mut console), 0);
}

/// n64brew's Memory_map: the size of an access is ignored, and the word on the bus is written.
#[test]
fn a_write_writes_the_whole_word_whatever_the_mask_says() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.write(0, DMEM, 0x1234_5678, &mut console);
    // What the page says that `SB` puts on the bus for address 04000001.
    rsp.write(0, DMEM + 1, 0x3456_7800, &mut console);
    assert_eq!(rsp.read(0, DMEM, &mut console), 0x3456_7800);
}

#[test]
fn a_dma_has_rows_with_gaps_and_ends_each_at_its_time() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.write(0, DMA_ADDRESS, 0xff3, &mut console);
    rsp.write(0, DMA_RAM, 0x1007, &mut console);
    // Rows of 16 bytes, three of them, with 8 bytes between.
    rsp.write(100, DMA_READ, 8 << 20 | 2 << 12 | 0xf, &mut console);
    assert_eq!(rsp.read(100, STATUS, &mut console), HALTED | BUSY);
    assert_eq!(rsp.read(101, DMA_BUSY, &mut console), 1);
    assert_eq!(rsp.read(101, DMA_READ, &mut console), 8 << 20 | 2 << 12 | 8);
    assert_eq!(rsp.next_event(), Some(102));
    assert_eq!(*rsp.dmem, [0; 4096]);
    rsp.run_to(102, &mut console);
    assert_eq!(rsp.read(102, DMA_WRITE, &mut console), 8 << 20 | 1 << 12 | 8);
    assert_eq!(rsp.read(102, DMA_ADDRESS, &mut console), 0);
    assert_eq!(rsp.read(102, DMA_RAM, &mut console), 0x1018);
    rsp.run_to(1000, &mut console);
    // Each row's time is asked for when it starts, and its copy is made when it ends.
    let rows = [0x1000, 0x1018, 0x1030].into_iter().zip([100, 102, 104]);
    let calls: Vec<_> = rows
        .flat_map(|(ram, at)| [(at, Call::Time(ram, 16, false)), (at + 2, Call::Read(ram, 16))])
        .collect();
    assert_eq!(console.calls, calls);
    assert_eq!(rsp.dmem[0xff0..], console.ram[0x1000..0x1010]);
    assert_eq!(rsp.dmem[..16], console.ram[0x1018..0x1028]);
    assert_eq!(rsp.dmem[16..32], console.ram[0x1030..0x1040]);
    assert_eq!(rsp.dmem[32..0xff0], [0; 0xff0 - 32]);
    assert_eq!(rsp.read(1000, STATUS, &mut console), HALTED);
    assert_eq!(rsp.read(1000, DMA_READ, &mut console), 8 << 20 | 0xff8);
    assert_eq!(rsp.next_event(), None);
}

#[test]
fn a_second_dma_waits_and_the_registers_show_the_first_one() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    for n in 0..16 {
        rsp.write(0, IMEM + n * 4, n * 0x0101_0101, &mut console);
    }
    let start = |rsp: &mut Rsp, console: &mut Console, at, address, ram, register, length| {
        rsp.write(at, DMA_ADDRESS, address, console);
        rsp.write(at, DMA_RAM, ram, console);
        rsp.write(at, register, length, console);
    };
    start(&mut rsp, &mut console, 10, 0x1000, 0x2000, DMA_WRITE, 0x3f);
    start(&mut rsp, &mut console, 12, 0x200, 0x2000, DMA_READ, 0x1f);
    assert_eq!(rsp.read(12, STATUS, &mut console), HALTED | BUSY | FULL);
    assert_eq!(rsp.read(12, DMA_FULL, &mut console), 1);
    assert_eq!(rsp.read(12, DMA_ADDRESS, &mut console), 0x1000);
    // Another one takes the place of the one that waits.
    start(&mut rsp, &mut console, 13, 0x400, 0x2010, DMA_READ, 0x17);
    rsp.run_to(18, &mut console);
    assert_eq!(rsp.read(18, STATUS, &mut console), HALTED | BUSY);
    assert_eq!(rsp.read(18, DMA_ADDRESS, &mut console), 0x400);
    rsp.run_to(21, &mut console);
    assert_eq!(rsp.read(21, STATUS, &mut console), HALTED);
    assert_eq!(console.copies(), [(18, Call::Write(0x2000, 64)), (21, Call::Read(0x2010, 24))]);
    assert_eq!(rsp.dmem[0x400..0x418], rsp.imem[0x10..0x28]);
    assert_eq!(rsp.dmem[0x200..0x220], [0; 32]);
}

#[test]
fn a_program_that_was_loaded_by_dma_is_what_runs() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    for (n, word) in [addiu(5, 0, 55), BREAK].into_iter().enumerate() {
        console.ram[0x100 + 4 * n..][..4].copy_from_slice(&word.to_be_bytes());
    }
    let program = [
        addiu(1, 0, 0x1010),
        addiu(2, 0, 0x100),
        addiu(3, 0, 7),
        mtc0(1, 0),
        mtc0(2, 1),
        mtc0(3, 2),
        // Wait for its end, and go there.
        mfc0(4, 6),
        bne(4, 0, -2),
        NOP,
        j(0x10),
        NOP,
    ];
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(100, &mut console);
    assert_eq!((rsp.scalar.r[5], rsp.status()), (55, HALTED | BROKEN));
}

#[test]
fn a_row_that_goes_past_the_last_address_is_still_one_row() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.write(0, DMA_RAM, 0xff_fff8, &mut console);
    rsp.write(0, DMA_READ, 0x17, &mut console);
    rsp.run_to(10, &mut console);
    let calls = [(0, Call::Time(0xff_fff8, 24, false)), (3, Call::Read(0xff_fff8, 24))];
    assert_eq!(console.calls, calls);
    assert_eq!(rsp.dmem[..8], [0; 8]);
    assert_eq!(rsp.dmem[8..24], console.ram[..16]);
    assert_eq!(rsp.read(10, DMA_RAM, &mut console), 16);
}

#[test]
fn a_row_wraps_within_its_memory_in_both_directions() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.write(0, DMA_ADDRESS, 0x1ff0, &mut console);
    rsp.write(0, DMA_READ, 0xfff, &mut console);
    rsp.run_to(1000, &mut console);
    assert_eq!(rsp.imem[0xff0..], console.ram[..16]);
    assert_eq!(rsp.imem[..0xff0], console.ram[16..0x1000]);
    assert_eq!(*rsp.dmem, [0; 4096]);
    rsp.write(1000, DMA_ADDRESS, 0x1ff0, &mut console);
    rsp.write(1000, DMA_RAM, 0x4000, &mut console);
    rsp.write(1000, DMA_WRITE, 0xfff, &mut console);
    rsp.run_to(2000, &mut console);
    let (from, to) = console.ram.split_at(0x4000);
    assert_eq!(from[..0x1000], to[..0x1000]);
}

#[test]
fn rows_that_take_no_time_still_end_one_after_the_other() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    console.time = Some(0);
    // 256 rows, and as many again that wait.
    rsp.write(10, DMA_READ, 0xff << 12, &mut console);
    rsp.write(10, DMA_WRITE, 0xff << 12, &mut console);
    assert_eq!(rsp.next_event(), Some(11));
    rsp.run_to(10, &mut console);
    assert_eq!(console.copies(), []);
    rsp.run_to(265, &mut console);
    assert_eq!((console.copies().len(), rsp.read(265, STATUS, &mut console)), (255, 13));
    rsp.run_to(266, &mut console);
    assert_eq!((console.copies().len(), rsp.read(266, STATUS, &mut console)), (256, 5));
    rsp.run_to(u64::MAX, &mut console);
    assert_eq!((console.copies().len(), rsp.status()), (512, HALTED));
    assert!(console.copies().is_sorted_by(|a, b| a.0 < b.0));

    // At the last time of all, and with the longest rows.
    console.time = Some(u32::MAX);
    rsp.write(u64::MAX, DMA_READ, 0xff << 12, &mut console);
    rsp.run_to(u64::MAX, &mut console);
    assert_eq!(rsp.status(), HALTED);
}

/// A row of 80 bytes, from 100 to 110, and an access at its end and one cycle before and after it.
#[test]
fn an_access_at_a_rows_end_comes_after_it() {
    for (at, ended) in [(109, false), (110, true), (111, true)] {
        let start = || {
            let (mut rsp, mut console) = (Rsp::new(), Console::default());
            rsp.write(0, DMA_ADDRESS, 0x100, &mut console);
            rsp.write(0, DMA_RAM, 0x200, &mut console);
            rsp.write(100, DMA_READ, 0x4f, &mut console);
            assert_eq!(rsp.next_event(), Some(110));
            (rsp, console)
        };
        let (mut rsp, mut console) = start();
        assert_eq!(rsp.read(at, STATUS, &mut console), if ended { 1 } else { 5 });
        assert_eq!(rsp.read(at, DMA_RAM, &mut console), if ended { 0x250 } else { 0x200 });
        let word = u32::from_be_bytes(console.ram[0x200..0x204].try_into().unwrap());
        let found = rsp.read(at, DMEM + 0x100, &mut console);
        assert_eq!(found, if ended { word } else { 0 });
        assert_eq!(rsp.next_event(), if ended { None } else { Some(110) });

        // Registers that are written then are for the next transfer.
        let (mut rsp, mut console) = start();
        rsp.write(at, DMA_ADDRESS, 0x800, &mut console);
        rsp.write(at, DMA_RAM, 0x300, &mut console);
        rsp.write(at, DMA_WRITE, 0x0f, &mut console);
        assert_eq!(rsp.read(at, STATUS, &mut console), if ended { 5 } else { 13 });
        let second = if ended { at } else { 110 };
        assert_eq!(rsp.next_event(), Some(if ended { at + 2 } else { 110 }));
        rsp.run_to(1000, &mut console);
        let calls = [(110, Call::Read(0x200, 80)), (second + 2, Call::Write(0x300, 16))];
        assert_eq!(console.copies(), calls);

        // A byte that the processor writes before the end is lost, and later it stays.
        let (mut rsp, mut console) = start();
        rsp.write(at, DMEM + 0x100, !word, &mut console);
        rsp.run_to(1000, &mut console);
        let found = rsp.read(1000, DMEM + 0x100, &mut console);
        assert_eq!(found, if ended { !word } else { word });
    }
}

#[test]
fn a_row_goes_on_while_the_rsp_is_halted_and_is_gone_after_a_reset() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &[j(0), NOP]);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.write(10, DMA_READ, 1 << 12 | 0x4f, &mut console);
    rsp.write(15, STATUS, 2, &mut console);
    assert_eq!(rsp.next_event(), Some(20));
    rsp.run_to(24, &mut console);
    assert_eq!(console.copies(), [(20, Call::Read(0, 80))]);
    rsp.reset(25);
    assert_eq!(rsp.next_event(), None);
    rsp.run_to(1000, &mut console);
    assert_eq!(console.copies().len(), 1);
    assert_eq!((*rsp.dmem, rsp.status()), ([0; 4096], HALTED));
}

#[test]
fn the_rsps_own_instruction_at_a_rows_end_sees_what_it_brought() {
    // The first step is at 1. The row starts with the step that writes its length, and ends 1 or
    // 2 cycles later. The load is one step after that.
    for (length, ended) in [(7, true), (15, false)] {
        let program = [ori(1, 0, length), mtc0(1, 2), lw(2, 0, 0), BREAK];
        let (rsp, console) = run(&program);
        let word = u32::from_be_bytes(console.ram[..4].try_into().unwrap());
        assert_eq!(rsp.scalar.r[2], if ended { word } else { 0 });
    }
}

#[test]
fn identical_imem_writes_by_mmio_or_dma_do_not_advance_code_epoch() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    let program = [ori(1, 0, 7), addiu(1, 1, 1), BREAK, NOP];
    load(&mut rsp, &mut console, 0, &program);
    let epoch = rsp.code_epoch();
    // Rewriting the same word via MMIO leaves code_epoch unchanged.
    rsp.write(1, IMEM, program[0], &mut console);
    assert_eq!(rsp.code_epoch(), epoch);
    // Writing a different word advances code_epoch.
    rsp.write(2, IMEM, program[1], &mut console);
    assert_ne!(rsp.code_epoch(), epoch);
    rsp.write(3, IMEM, program[0], &mut console);
    let epoch = rsp.code_epoch();
    // DMA of identical bytes into IMEM (both straight and wrapping) leaves code_epoch unchanged.
    for (i, &w) in program.iter().enumerate() {
        console.ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
    }
    rsp.write(10, DMA_ADDRESS, 0x1000, &mut console);
    rsp.write(11, DMA_RAM, 0, &mut console);
    rsp.write(12, DMA_READ, 15, &mut console);
    rsp.run_to(100, &mut console);
    assert_eq!(rsp.code_epoch(), epoch);
    // DMA of different bytes into IMEM advances code_epoch.
    console.ram[0..4].copy_from_slice(&program[1].to_be_bytes());
    rsp.write(110, DMA_ADDRESS, 0x1000, &mut console);
    rsp.write(111, DMA_RAM, 0, &mut console);
    rsp.write(112, DMA_READ, 15, &mut console);
    rsp.run_to(200, &mut console);
    assert_ne!(rsp.code_epoch(), epoch);
}
