//! **Small programs of our own, for tests and the developer program.** Only a few instructions are here, by the formats of NEC's manual
//! (chapters 16 and 17). Those for the RSP are the same ones. They are no part of what a game uses.
//!
//! **The addresses of the RSP's registers are from what an agent knew from its training,** as n64brew's Memory map only names their area. The
//! tests show that the RSP's crate takes them so: SP_MEM_ADDR is 04040000, SP_DRAM_ADDR 04040004, SP_RD_LEN 04040008 (from RDRAM to DMEM),
//! SP_STATUS 04040010 (a write: bit 0 clears the halt, 3 clears the interrupt, 8 sets the interrupt at a break), SP_DMA_BUSY 04040018, and the
//! program counter 04080000.

use std::sync::Arc;

use n64_cart::Rom;

/// Some registers.
pub const ZERO: u32 = 0;
pub const T0: u32 = 8;
pub const T1: u32 = 9;
pub const T2: u32 = 10;
pub const T3: u32 = 11;
pub const K0: u32 = 26;

pub const K1: u32 = 27;
/// The registers of the RSP and the MI, as the processor sees them without its cache.
pub const SP_MEM_ADDR: u32 = 0xA404_0000;
pub const SP_DRAM_ADDR: u32 = 0xA404_0004;
pub const SP_RD_LEN: u32 = 0xA404_0008;
pub const SP_STATUS: u32 = 0xA404_0010;
pub const SP_DMA_BUSY: u32 = 0xA404_0018;
pub const SP_PC: u32 = 0xA408_0000;
pub const MI_MASK: u32 = 0xA430_000C;

pub const NOP: u32 = 0;
pub const ERET: u32 = 0x4200_0018;
/// The RSP stops.
pub const BREAK: u32 = 0xD;

const fn immediate(op: u32, rs: u32, rt: u32, value: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | value as u32 & 0xFFFF
}

pub const fn addiu(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x09, rs, rt, value)
}
pub const fn ori(rt: u32, rs: u32, value: u32) -> u32 {
    immediate(0x0D, rs, rt, value as i32)
}
pub const fn lui(rt: u32, value: u32) -> u32 {
    immediate(0x0F, 0, rt, value as i32)
}
pub const fn lw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x23, rs, rt, offset)
}
pub const fn sw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x2B, rs, rt, offset)
}
/// Branches count from the instruction after them.
pub const fn beq(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x04, rs, rt, offset)
}
pub const fn bne(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x05, rs, rt, offset)
}
pub const fn jr(rs: u32) -> u32 {
    rs << 21 | 8
}
pub const fn addu(rd: u32, rs: u32, rt: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | 0x21
}
pub const fn mtc0(rt: u32, register: u32) -> u32 {
    0x4080_0000 | rt << 16 | register << 11
}
pub const fn mfc0(rt: u32, register: u32) -> u32 {
    0x4000_0000 | rt << 16 | register << 11
}

/// Any 32 bits into a register.
pub const fn set(register: u32, value: u32) -> [u32; 2] {
    [lui(register, value >> 16), ori(register, register, value & 0xFFFF)]
}

/// Stores a value at an address, with T0 and T1.
pub fn store(address: u32, value: u32) -> Vec<u32> {
    [&set(T0, address)[..], &set(T1, value), &[sw(T1, 0, T0)]].concat()
}

/// It ends the boot, and then goes around for ever.
pub fn end_boot() -> Vec<u32> {
    [store(0xBFC0_07FC, 8), vec![beq(ZERO, ZERO, -1), NOP]].concat()
}

/// A cartridge's data with this program in place of its boot code. It is all of it.
pub fn file(program: &[u32]) -> Vec<u8> {
    let mut file = vec![0; 1 << 20];
    file[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    for (bytes, word) in file[0x40..].as_chunks_mut::<4>().0.iter_mut().zip(program) {
        *bytes = word.to_be_bytes();
    }
    assert!(program.len() * 4 <= 0xFC0);
    file
}

pub fn rom(program: &[u32]) -> Arc<Rom> {
    Arc::new(Rom::from_file(file(program)).unwrap())
}

/// Writes these words to an address, one after the other.
pub fn copy(address: u32, words: &[u32]) -> Vec<u32> {
    words.iter().zip(0u32..).flat_map(|(&word, n)| store(address + n * 4, word)).collect()
}

/// **Sets up the memory's chips, as n64brew's RDRAM page lists the steps** (its "Initialization Sequence", which the project's owner
/// allowed), but for finding the current: each chip gets one that works. It is for 4 MiB, with two chips. A game's own boot code does this
/// itself.
pub fn set_up_memory() -> Vec<u32> {
    const MI_MODE: u32 = 0xA430_0000;
    const ALL: u32 = 0xA3F8_0000;
    // The Delay of all of them, which needs a write of 16 bytes and its halves the other way round
    let mut words = store(MI_MODE, 0x10F);
    words.extend(store(ALL + 0x08, 0x1808_2838));
    // DeviceId and Mode are at 4 in their 8 bytes, which needs the upper mode
    words.extend(store(MI_MODE, 0x2000));
    words.extend(store(ALL + 0x04, 0x8000_0000));
    for chip in 0..2 {
        // The first one that is off answers at the place where all of them are, and goes to its own. Then it is turned on.
        words.extend(store(0xA3F0_8004, chip << 27));
        let place = 0xA3F0_0000 + ((chip * 2) << 10);
        // Its current is set automatically, at 32 of 63
        words.extend(store(place + 0x0C, 0xC640_C0C0));
    }
    words.extend(store(MI_MODE, 0x1000));
    // Refresh, as the page has it at its end
    words.extend(store(0xA470_0010, 0x6_3634));
    words
}

/// **What the probe showed a cartridge's own boot code doing first, and then reads of the first chip's first register.** The device accesses are
/// those that the developer program printed, by address only. The values written are ours: RI_SELECT's are those that n64brew's RDRAM
/// Interface page gives for the boot code, and the rest are 0 or the page's usual ones. Then the processor reads `03F00000` without the cache,
/// in upper mode, and as a line of its data cache. It stores what it read at DMEM's F00h, F04h and F08h, and ends the boot.
pub fn rdram_registers_first() -> Vec<u32> {
    const RI: u32 = 0xA470_0000;
    const MI_MODE: u32 = 0xA430_0000;
    let mut words = [&set(T0, RI + 0x0C)[..], &[lw(T1, 0, T0)]].concat();
    for (register, value) in [(0x04, 0x40), (0x08, 0), (0x0C, 0x14), (0x00, 0), (0x00, 0x0E)] {
        words.extend(store(RI + register, value));
    }
    words.extend(store(MI_MODE, 0x10F));
    words.extend([&set(T0, 0xA430_0004)[..], &[lw(T1, 0, T0)]].concat());
    words.extend(store(MI_MODE, 0x2000));
    words.extend(store(MI_MODE, 0x1000));
    words.extend(store(RI + 0x10, 0x6_3634));
    words.extend([&set(T0, RI + 0x10)[..], &[lw(T1, 0, T0)]].concat());
    // The reads, which keep what they read in T2
    let read = |from: u32, to: u32| -> Vec<u32> {
        [&set(T0, from)[..], &[lw(T2, 0, T0)], &set(T0, DMEM_RESULTS + to), &[sw(T2, 0, T0)]]
            .concat()
    };
    words.extend(read(0xA3F0_0000, 0));
    words.extend(store(MI_MODE, 0x2000));
    words.extend(read(0xA3F0_0000, 4));
    words.extend(store(MI_MODE, 0x1000));
    // KSEG0 is cached (K0 is 3), so this load fills a line
    words.extend([mfc0(T0, 16), ori(T0, T0, 3), mtc0(T0, 16)]);
    words.extend(read(0x83F0_0000, 8));
    words.extend(end_boot());
    words
}

/// Where [`rdram_registers_first`] keeps what it read.
pub const DMEM_RESULTS: u32 = 0xA400_0F00;

/// What the RSP does in [`rsp_rounds`]: it adds up the first 256 bytes of DMEM, puts the sum at 800h, and stops with an interrupt.
const RSP_SUM: [u32; 9] = [
    addiu(T0, ZERO, 0),
    addiu(T2, ZERO, 0x100),
    addiu(T2, T2, -4),
    lw(T1, 0, T2),
    addu(T0, T0, T1),
    bne(T2, ZERO, -4),
    NOP,
    sw(T0, 0x800, ZERO),
    BREAK,
];

/// Starts the RSP after a DMA of 256 bytes from 2000h of RDRAM to DMEM. It uses T0 and T1.
fn start_rsp() -> Vec<u32> {
    let mut words = store(SP_MEM_ADDR, 0);
    words.extend(store(SP_DRAM_ADDR, 0x2000));
    words.extend(store(SP_RD_LEN, 0xFF));
    // Until the DMA is over
    words.extend([&set(T0, SP_DMA_BUSY)[..], &[lw(T1, 0, T0), bne(T1, ZERO, -2), NOP]].concat());
    words.extend(store(SP_PC, 0));
    words.extend(store(SP_STATUS, 0x101));
    words
}

/// **A program that runs from the memory with the processor's cache, and makes the RSP work again and again.** Each round, the processor copies
/// 256 bytes to DMEM with the RSP's DMA, and starts the RSP. It adds them up, and stops with an interrupt. The processor's handler keeps the sum at
/// 3000h, changes a word of the bytes, and starts the next round. It ends the boot first, so that the PIF does not stop it.
pub fn rsp_rounds() -> Vec<u32> {
    // The handler, at the vector for interrupts in the memory
    let mut handler = vec![lui(K0, 0xA400), lw(K1, 0x800, K0)];
    handler.extend(set(K0, 0xA000_3000));
    handler.extend([sw(K1, 0, K0)]);
    handler.extend(set(K0, 0xA000_2000));
    handler.extend([lw(K1, 0, K0), addiu(K1, K1, 3), sw(K1, 0, K0)]);
    handler.extend(store(SP_STATUS, 0x8));
    handler.extend(start_rsp());
    handler.extend([ERET, NOP]);
    // The main program, which goes on in the memory
    let mut main = store(MI_MASK, 0x2);
    main.extend(start_rsp());
    // IE and IM2, without BEV and ERL
    main.extend([ori(T0, ZERO, 0x401), mtc0(T0, 12), NOP, NOP]);
    main.extend([beq(ZERO, ZERO, -1), NOP]);

    let mut boot = set_up_memory();
    boot.extend(store(0xBFC0_07FC, 8));
    // KSEG0 is cached (K0 is 3)
    boot.extend([mfc0(T0, 16), ori(T0, T0, 3), mtc0(T0, 16)]);
    boot.extend(copy(0xA400_1000, &RSP_SUM));
    boot.extend(copy(0xA000_0180, &handler));
    boot.extend(copy(0xA000_1000, &main));
    boot.extend([&set(T0, 0x8000_1000)[..], &[jr(T0), NOP]].concat());
    boot
}
