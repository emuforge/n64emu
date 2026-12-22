//! Minimal branch-classification helpers used by `FastmemJit`.

use n64_vr4300::recompile::Instruction;

/// Whether `word` is a likely branch (`BEQL`, `BNEL`, `BLEZL`, `BGTZL`, `BLTZL`, `BGEZL`, `BLTZALL`, `BGEZALL`, `BC1FL`, `BC1TL`).
#[inline]
#[must_use]
pub const fn is_likely_branch(word: u32) -> bool {
    let i = Instruction(word);
    match i.opcode() {
        0x14..=0x17 => true,
        0x01 => matches!(i.rt(), 0x02 | 0x03 | 0x12 | 0x13),
        0x11 if i.rs() == 8 => matches!(i.rt(), 2 | 3),
        _ => false,
    }
}

/// Static target of a branch or direct jump at `pc`, or `None` for indirect jumps (`JR`/`JALR`).
#[inline]
#[must_use]
pub const fn static_target(word: u32, pc: u64) -> Option<u64> {
    let i = Instruction(word);
    let slot = pc.wrapping_add(4);
    match i.opcode() {
        0x02 | 0x03 => Some(i.jump(slot)),
        0x01 | 0x04..=0x07 | 0x14..=0x17 => Some(i.branch(slot)),
        0x11 if i.rs() == 8 => Some(i.branch(slot)),
        _ => None,
    }
}

/// Whether `word` is an unconditional branch or jump (whose target is always taken).
#[inline]
#[must_use]
pub const fn is_unconditional(word: u32) -> bool {
    let i = Instruction(word);
    match i.opcode() {
        0x00 => matches!(i.function(), 0x08 | 0x09),
        0x02 | 0x03 => true,
        0x04 | 0x14 => i.rs() == i.rt(),
        0x06 | 0x16 => i.rs() == 0,
        0x01 => matches!(i.rt(), 0x01 | 0x03 | 0x11 | 0x13) && i.rs() == 0,
        _ => false,
    }
}

/// The cycles that an instruction is charged. **Measured in this emulator's exact mode,** as averages of each kind in 14 games, with the misses of
/// both caches and without loops that wait: loads take 1.4 to 6.3 cycles, stores 2.1 to 6.7 and branches 1.0 to 3.7. The numbers here are near
/// those of the games that use all of the processor's time, which miss least.
#[must_use]
pub const fn cycles(word: u32) -> i32 {
    let i = Instruction(word);
    match i.opcode() {
        0x00 => match i.function() {
            0x08 | 0x09 => 2,
            0x18 | 0x19 => 5,
            0x1C | 0x1D => 8,
            0x1A | 0x1B => 37,
            0x1E | 0x1F => 69,
            _ => 1,
        },
        0x01..=0x07 | 0x14..=0x17 => 2,
        0x1A | 0x1B | 0x20..=0x27 | 0x31 | 0x35 | 0x37 => 3,
        0x28..=0x2E | 0x39 | 0x3D | 0x3F => 4,
        0x2F => 7,
        0x10 => 2,
        0x11 if i.rs() == 8 => 2,
        0x11 if i.rs() < 8 => 1,
        0x11 => match (i.function(), i.rs()) {
            (0x02, _) => 4,
            (0x03 | 0x04, 16) => 29,
            (0x03 | 0x04, _) => 58,
            (0x05..=0x07 | 0x30..=0x3F, _) => 1,
            _ => 4,
        },
        _ => 1,
    }
}

/// **Whether a block that branches back to its own start is a loop that waits:** each round then does what the one before did, until a load
/// gives something else. `words` ends with the branch and its delay slot.
///
/// It only loads and calculates, and no register that it writes is read before the round has written it. So a round has nothing from the one
/// before.
#[must_use]
pub fn is_wait(words: &[u32]) -> bool {
    let Some(written) = words.iter().map(|&word| registers(word)).try_fold(0, |all, one| {
        let (_, writes) = one?;
        Some(all | writes)
    }) else {
        return false;
    };
    let mut done = 1;
    words.iter().filter_map(|&word| registers(word)).all(|(reads, writes)| {
        let fresh = reads & written & !done == 0;
        done |= writes;
        fresh
    })
}

/// The general registers that an instruction reads and writes, as bits, if it is one that a loop that waits may have.
const fn registers(word: u32) -> Option<(u32, u32)> {
    let i = Instruction(word);
    let (rs, rt, rd) = (1 << i.rs(), 1 << i.rt(), 1 << i.rd());
    Some(match i.opcode() {
        0x00 => match i.function() {
            0x00 | 0x02 | 0x03 | 0x38 | 0x3A..=0x3C | 0x3E | 0x3F => (rt, rd),
            0x04 | 0x06 | 0x07 | 0x14 | 0x16 | 0x17 | 0x20..=0x27 | 0x2A..=0x2F => (rs | rt, rd),
            _ => return None,
        },
        // BLTZ, BGEZ and their likely forms, without a link
        0x01 if i.rt() < 4 => (rs, 0),
        0x02 => (0, 0),
        0x04..=0x07 | 0x14..=0x17 => (rs | rt, 0),
        0x08..=0x0E | 0x18 | 0x19 => (rs, rt),
        0x0F => (0, rt),
        0x20 | 0x21 | 0x23..=0x25 | 0x27 | 0x37 => (rs, rt),
        _ => return None,
    })
}

/// Whether an instruction that [`is_wait`] allows is a load.
#[must_use]
pub const fn is_load(word: u32) -> bool {
    Instruction(word).opcode() >= 0x20
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOP: u32 = 0;
    const BACK: u32 = 0x1000_FFFF;

    #[test]
    fn a_loop_waits_only_if_a_round_has_nothing_from_the_one_before() {
        assert!(is_wait(&[BACK, NOP]));
        // lw $8, 0($4); beq $8, $0
        assert!(is_wait(&[0x8C88_0000, 0x1100_FFFE, NOP]));
        // lw $8, 0($4); andi $8, $8, 1; bne $8, $0
        assert!(is_wait(&[0x8C88_0000, 0x3108_0001, 0x1500_FFFD, NOP]));
        // The same with the load in the delay slot: the branch sees that of the round before
        assert!(!is_wait(&[0x1100_FFFF, 0x8C88_0000]));
        // addiu $8, $8, -1; bne $8, $0
        assert!(!is_wait(&[0x2508_FFFF, 0x1500_FFFE, NOP]));
        // lw $4, 0($4), which follows a list
        assert!(!is_wait(&[0x8C84_0000, 0x1480_FFFE, NOP]));
        // sw $0, 0($4), and a floating point instruction
        assert!(!is_wait(&[0xAC80_0000, BACK, NOP]));
        assert!(!is_wait(&[0x4604_1180, BACK, NOP]));
    }
}
