//! A small assembler: a function for each format, and names for what the tests use most (16.1 and 16.7).

/// An instruction with an immediate.
pub const fn imm(opcode: u32, rs: u32, rt: u32, immediate: i32) -> u32 {
    opcode << 26 | rs << 21 | rt << 16 | immediate as u32 & 0xFFFF
}

/// An instruction with opcode 0.
pub const fn special(function: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | sa << 6 | function
}

/// An instruction with opcode 1.
pub const fn regimm(rt: u32, rs: u32, immediate: i32) -> u32 {
    imm(1, rs, rt, immediate)
}

/// Floating point arithmetic.
pub const fn float(format: u32, function: u32, fs: u32, ft: u32, fd: u32) -> u32 {
    0x11 << 26 | format << 21 | ft << 16 | fs << 11 | fd << 6 | function
}

/// A move between a coprocessor and the general registers.
pub const fn cop(unit: u32, rs: u32, rt: u32, rd: u32) -> u32 {
    (0x10 | unit) << 26 | rs << 21 | rt << 16 | rd << 11
}

/// A function of CP0.
pub const fn system(function: u32) -> u32 {
    0x10 << 26 | 1 << 25 | function
}

pub const NOP: u32 = 0;
pub const SYSCALL: u32 = 0x0C;
pub const BREAK: u32 = 0x0D;
pub const ERET: u32 = system(0x18);
pub const TLBR: u32 = system(1);
pub const TLBWI: u32 = system(2);
pub const TLBWR: u32 = system(6);
pub const TLBP: u32 = system(8);

pub const fn addiu(rt: u32, rs: u32, immediate: i32) -> u32 {
    imm(0x09, rs, rt, immediate)
}
pub const fn ori(rt: u32, rs: u32, immediate: i32) -> u32 {
    imm(0x0D, rs, rt, immediate)
}
pub const fn lui(rt: u32, immediate: i32) -> u32 {
    imm(0x0F, 0, rt, immediate)
}
pub const fn addu(rd: u32, rs: u32, rt: u32) -> u32 {
    special(0x21, rs, rt, rd, 0)
}
pub const fn beq(rs: u32, rt: u32, offset: i32) -> u32 {
    imm(0x04, rs, rt, offset)
}
pub const fn bne(rs: u32, rt: u32, offset: i32) -> u32 {
    imm(0x05, rs, rt, offset)
}
pub const fn beql(rs: u32, rt: u32, offset: i32) -> u32 {
    imm(0x14, rs, rt, offset)
}
pub const fn jr(rs: u32) -> u32 {
    special(0x08, rs, 0, 0, 0)
}
pub const fn lw(rt: u32, offset: i32, base: u32) -> u32 {
    imm(0x23, base, rt, offset)
}
pub const fn ld(rt: u32, offset: i32, base: u32) -> u32 {
    imm(0x37, base, rt, offset)
}
pub const fn sw(rt: u32, offset: i32, base: u32) -> u32 {
    imm(0x2B, base, rt, offset)
}
pub const fn sd(rt: u32, offset: i32, base: u32) -> u32 {
    imm(0x3F, base, rt, offset)
}
pub const fn cache(operation: u32, offset: i32, base: u32) -> u32 {
    imm(0x2F, base, operation, offset)
}
pub const fn mfc0(rt: u32, rd: usize) -> u32 {
    cop(0, 0, rt, rd as u32)
}
pub const fn mtc0(rt: u32, rd: usize) -> u32 {
    cop(0, 4, rt, rd as u32)
}
