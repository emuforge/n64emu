//! **Puts together the small programs of tests,** which are our own. Only a few instructions are here, by the formats of NEC's manual
//! (chapters 16 and 17). Those for the RSP are the same ones.

use std::sync::Arc;

use n64_cart::Rom;

/// Some registers.
pub(crate) const ZERO: u32 = 0;
pub(crate) const T0: u32 = 8;
pub(crate) const T1: u32 = 9;
pub(crate) const T2: u32 = 10;
pub(crate) const T3: u32 = 11;
pub(crate) const K0: u32 = 26;

pub(crate) const NOP: u32 = 0;
pub(crate) const ERET: u32 = 0x4200_0018;
/// The RSP stops.
pub(crate) const BREAK: u32 = 0xD;

const fn immediate(op: u32, rs: u32, rt: u32, value: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | value as u32 & 0xFFFF
}

pub(crate) const fn addiu(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x09, rs, rt, value)
}
pub(crate) const fn ori(rt: u32, rs: u32, value: u32) -> u32 {
    immediate(0x0D, rs, rt, value as i32)
}
pub(crate) const fn lui(rt: u32, value: u32) -> u32 {
    immediate(0x0F, 0, rt, value as i32)
}
pub(crate) const fn lw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x23, rs, rt, offset)
}
pub(crate) const fn sw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x2B, rs, rt, offset)
}
/// Branches count from the instruction after them.
pub(crate) const fn beq(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x04, rs, rt, offset)
}
pub(crate) const fn bne(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x05, rs, rt, offset)
}
pub(crate) const fn addu(rd: u32, rs: u32, rt: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | 0x21
}
pub(crate) const fn mtc0(rt: u32, register: u32) -> u32 {
    0x4080_0000 | rt << 16 | register << 11
}
pub(crate) const fn mfc0(rt: u32, register: u32) -> u32 {
    0x4000_0000 | rt << 16 | register << 11
}

/// Any 32 bits into a register.
pub(crate) const fn set(register: u32, value: u32) -> [u32; 2] {
    [lui(register, value >> 16), ori(register, register, value & 0xFFFF)]
}

/// Stores a value at an address, with T0 and T1.
pub(crate) fn store(address: u32, value: u32) -> Vec<u32> {
    [&set(T0, address)[..], &set(T1, value), &[sw(T1, 0, T0)]].concat()
}

/// It ends the boot, and then goes around for ever.
pub(crate) fn end_boot() -> Vec<u32> {
    [store(0xBFC0_07FC, 8), vec![beq(ZERO, ZERO, -1), NOP]].concat()
}

/// A cartridge's data with this program in place of its boot code. It is all of it.
pub(crate) fn file(program: &[u32]) -> Vec<u8> {
    let mut file = vec![0; 1 << 20];
    file[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    for (bytes, word) in file[0x40..].chunks_exact_mut(4).zip(program) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    assert!(program.len() * 4 <= 0xFC0);
    file
}

pub(crate) fn rom(program: &[u32]) -> Arc<Rom> {
    Arc::new(Rom::from_file(file(program)).unwrap())
}
