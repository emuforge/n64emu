//! How long programs take, step by step.

mod common;

use common::*;
use n64_rsp::Rsp;

/// The cycles from the first step to the one with BREAK.
fn cycles(program: &[u32]) -> u64 {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    let program = [program, &[BREAK]].concat();
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(0, STATUS, 1 | 1 << 8, &mut console);
    rsp.run_to(100_000, &mut console);
    let &[(at, Call::Interrupt(true))] = &console.calls[..] else {
        panic!("{:?}", console.calls);
    };
    at - 1
}

/// `vadd $v(d), $v(s), $v(t)`
fn vadd(d: u32, s: u32, t: u32) -> u32 {
    vector(0x10, d, s, t, 0)
}

const LQV: u32 = 4;

#[test]
fn a_scalar_and_a_vector_instruction_run_beside_each_other() {
    assert_eq!(cycles(&[addiu(1, 0, 1), addiu(2, 0, 1), addiu(3, 1, 1)]), 3);
    assert_eq!(cycles(&[vadd(1, 2, 3), vadd(4, 5, 6), NOP]), 2);
    // Scalar first, and vector first. BREAK is in the next step.
    assert_eq!(cycles(&[addiu(1, 0, 1), vadd(1, 2, 3)]), 1);
    assert_eq!(cycles(&[vadd(1, 2, 3), addiu(1, 0, 1)]), 1);
    // Vector and BREAK run together.
    assert_eq!(cycles(&[vadd(1, 2, 3)]), 0);
}

#[test]
fn a_pair_is_split_when_the_second_one_uses_what_the_first_one_writes() {
    let pair = |first, second| cycles(&[first, second, NOP]);
    // Steps before the last NOP and BREAK: two when split, and then VADD is beside NOP.
    assert_eq!(pair(lwc2(LQV, 1, 0, 0, 0), vadd(4, 5, 6)), 2);
    // Split, and it waits three cycles for the register.
    assert_eq!(pair(lwc2(LQV, 1, 0, 0, 0), vadd(4, 1, 6)), 5);
    // Split as it writes the same register, but nothing is read.
    assert_eq!(pair(lwc2(LQV, 1, 0, 0, 0), vadd(1, 5, 6)), 2);
    // The same with a control register: CTC2 to VCO, and VCE, which VADD does not use.
    assert_eq!(pair(move2(6, 1, 0, 0), vadd(4, 5, 6)), 2);
    assert_eq!(cycles(&[move2(6, 1, 0, 0), vadd(4, 5, 6)]), 1);
    assert_eq!(cycles(&[move2(6, 1, 2, 0), vadd(4, 5, 6)]), 1);
}

#[test]
fn a_vector_register_can_be_read_three_steps_later() {
    let between = |count: usize| {
        let mut program = vec![vadd(1, 2, 3)];
        program.extend(vec![vadd(8, 9, 10); count]);
        program.push(vadd(4, 1, 5));
        program.push(NOP);
        cycles(&program) - count as u64
    };
    // Two steps, and what is waited for.
    assert_eq!([0, 1, 2, 3, 4].map(between), [5, 4, 3, 2, 2]);
}

#[test]
fn a_loaded_scalar_register_can_be_read_two_steps_later() {
    let between = |count: usize| {
        let mut program = vec![lw(1, 0, 0)];
        program.extend(vec![addiu(9, 0, 1); count]);
        program.push(addiu(2, 1, 1));
        cycles(&program) - count as u64
    };
    assert_eq!([0, 1, 2, 3].map(between), [4, 3, 2, 2]);
    // Register 0 is never waited for.
    assert_eq!(cycles(&[lw(0, 0, 0), addiu(2, 0, 1)]), 2);
}

#[test]
fn a_store_waits_when_a_load_is_two_steps_before_it() {
    assert_eq!(cycles(&[lw(1, 0, 0), sw(2, 0, 0), NOP]), 3);
    assert_eq!(cycles(&[lw(1, 0, 0), NOP, sw(2, 0, 0)]), 4);
    assert_eq!(cycles(&[lw(1, 0, 0), NOP, NOP, sw(2, 0, 0)]), 4);
    // Two loads, one and two steps before.
    assert_eq!(cycles(&[lw(1, 0, 0), lw(1, 0, 0), sw(2, 0, 0)]), 5);
}

#[test]
fn a_taken_branch_takes_one_more_cycle() {
    // Not taken: the branch, its delay slot, and two more.
    assert_eq!(cycles(&[bne(0, 0, 3), NOP, NOP, NOP]), 4);
    // Taken, to BREAK: the branch, its delay slot, and one.
    assert_eq!(cycles(&[beq(0, 0, 3), NOP, NOP, NOP]), 3);
}

#[test]
fn the_step_after_a_branch_to_an_odd_word_and_a_delay_slot_have_one_instruction() {
    let pair = [vadd(1, 2, 3), addiu(1, 0, 1)];
    // The delay slot is not paired with what comes after it.
    // Taken takes one cycle more.
    assert_eq!(cycles(&[beq(0, 0, 1), vadd(1, 2, 3), addiu(1, 0, 1)]), 4);
    assert_eq!(cycles(&[bne(0, 0, 1), vadd(1, 2, 3), addiu(1, 0, 1)]), 3);
    // To word 4, and to word 3.
    assert_eq!(cycles(&[beq(0, 0, 3), NOP, NOP, NOP, pair[0], pair[1]]), 4);
    assert_eq!(cycles(&[beq(0, 0, 2), NOP, NOP, pair[0], pair[1]]), 5);
}

#[test]
fn no_step_takes_longer_than_the_limit() {
    // A branch beside a vector instruction, whose result the delay slot stores.
    let program = [vadd(1, 2, 3), beq(0, 0, 1), swc2(4, 1, 0, 0, 0), BREAK];
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &program);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(1, &mut console);
    assert_eq!((rsp.clock, rsp.scalar.pc), (2, 8));
    rsp.run_to(2, &mut console);
    assert_eq!((rsp.clock, rsp.scalar.pc), (2 + Rsp::LONGEST_STEP, 12));
}
