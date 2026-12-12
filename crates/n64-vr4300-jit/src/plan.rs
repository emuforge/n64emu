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
