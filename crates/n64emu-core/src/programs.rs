//! **Small programs of our own, for tests and the developer program.** Only a few instructions are here, by the formats of NEC's manual
//! (chapters 16 and 17). Those for the RSP are the same ones. They are no part of what a game uses.
//!
//! **The RSP's registers are from n64brew's page Reality Signal Processor/Interface:** SP_DMA_SPADDR is 04040000 (bit 12 chooses IMEM),
//! SP_DMA_RAMADDR 04040004, SP_DMA_RDLEN 04040008 (from RDRAM to the RSP), SP_STATUS 04040010 (a write: bit 0 clears the halt, bit 3 clears the
//! interrupt, bit 8 sets the interrupt at a BREAK; a read: bit 0 is the halt), SP_DMA_BUSY 04040018, and SP_PC 04080000.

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
pub const T4: u32 = 12;
pub const T5: u32 = 13;
pub const T6: u32 = 14;
pub const S0: u32 = 16;
pub const S1: u32 = 17;
pub const S2: u32 = 18;
pub const S3: u32 = 19;
pub const S4: u32 = 20;
pub const S5: u32 = 21;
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
pub const fn sll(rd: u32, rt: u32, shift: u32) -> u32 {
    rt << 16 | rd << 11 | shift << 6
}
pub const fn or(rd: u32, rs: u32, rt: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | 0x25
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

/// A cartridge's data with this boot code at 40h, and this game at 1000h, whose entry (the header's word at 8) is `80000400`.
pub fn file_with_game(boot: &[u32], game: &[u32]) -> Vec<u8> {
    let mut file = file(boot);
    file[8..12].copy_from_slice(&GAME_ENTRY.to_be_bytes());
    for (bytes, word) in file[0x1000..].as_chunks_mut::<4>().0.iter_mut().zip(game) {
        *bytes = word.to_be_bytes();
    }
    file
}

/// Where [`file_with_game`]'s game begins.
pub const GAME_ENTRY: u32 = 0x8000_0400;

/// **A boot code that needs what IMEM has, as the 6105's does:** it reads IMEM's first word before anything wrote it, and then goes around for
/// ever. Its own start can never pass a trial here.
pub fn reads_imem() -> Vec<u32> {
    [&set(T0, 0xA400_1000)[..], &[lw(T1, 0, T0), beq(ZERO, ZERO, -1), NOP]].concat()
}

/// **The game of our own test ROM for our own start** ([`file_with_game`] with [`reads_imem`]): it ends the boot, and then keeps in DMEM's
/// F00h, F04h and F08h the words of RDRAM at 318h, 300h and 3F0h, where our start leaves the memory's size (also at 3F0h for a 6105) and the TV
/// type.
pub fn own_start_game() -> Vec<u32> {
    let keep = |from: u32, to: u32| -> Vec<u32> {
        [&set(T0, from)[..], &[lw(T1, 0, T0)], &set(T0, to), &[sw(T1, 0, T0)]].concat()
    };
    [
        keep(0xA000_0318, DMEM_RESULTS),
        keep(0xA000_0300, DMEM_RESULTS + 4),
        keep(0xA000_03F0, DMEM_RESULTS + 8),
        end_boot(),
    ]
    .concat()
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

/// A program whose branches go to places that are named.
struct Program {
    words: Vec<u32>,
    places: Vec<(&'static str, usize)>,
    branches: Vec<(usize, &'static str)>,
}

impl Program {
    fn new() -> Self {
        Self { words: Vec::new(), places: Vec::new(), branches: Vec::new() }
    }
    fn add(&mut self, words: impl IntoIterator<Item = u32>) {
        self.words.extend(words);
    }
    fn here(&mut self, name: &'static str) {
        self.places.push((name, self.words.len()));
    }
    /// A branch to a place, with a NOP after it.
    fn branch(&mut self, word: u32, to: &'static str) {
        self.branches.push((self.words.len(), to));
        self.words.extend([word, NOP]);
    }
    fn done(mut self) -> Vec<u32> {
        for (at, to) in self.branches {
            let place = self.places.iter().find(|place| place.0 == to).unwrap().1;
            let offset = place as i64 - at as i64 - 1;
            self.words[at] = self.words[at] & 0xFFFF_0000 | (offset as u32 & 0xFFFF);
        }
        self.words
    }
}

/// Where [`rdram_steps`] keeps the number of chips that it found, in DMEM.
pub const DMEM_CHIPS: u32 = 0xA400_0F10;

/// **The steps of n64brew's RDRAM page to set up the memory's chips** (its "Initialization Sequence", which the project's owner allowed), as
/// a program of our own: the RI's current and timing, Delay for all chips with a repeated write, all chips to the top, then for each chip
/// its place and the current that works, with a test of its memory, then all off and at the top again, and each one in its place with its
/// current. Then refresh. 1 MB chips, and the order that puts them after 2 MB ones, are left out.
///
/// `delay_at` is where Delay is written: 08 by the page's table, or 04, as its list of steps has it (A3F80004). The current is
/// found by trying each step with a write and a read of the chip's first word, and not by the page's sums.
pub fn rdram_steps(delay_at: u32) -> Vec<u32> {
    steps(delay_at, true)
}

/// The same with Delay at 08, and **the writes to all chips in the MI's normal mode**, as the probe showed one game's boot code making them.
pub fn rdram_steps_normal() -> Vec<u32> {
    steps(0x08, false)
}

fn steps(delay_at: u32, upper: bool) -> Vec<u32> {
    const RI: u32 = 0xA470_0000;
    const MI_MODE: u32 = 0xA430_0000;
    const ALL: u32 = 0xA3F8_0000;
    const TOP: u32 = 0xA3F0_8000;
    const REGISTERS: u32 = 0xA3F0_0000;
    const TABLE: u32 = 0xA400_0C00;
    const KEPT: u32 = 0xA400_0D00;
    const MEMORY: u32 = 0xA000_0000;
    let mut p = Program::new();
    // Steps 1 to 4: the RI's current, its timing (its page has these for the boot code), and a reset of the chips' mode
    for (register, value) in [(0x04, 0x40), (0x08, 0), (0x0C, 0x14), (0x00, 0), (0x00, 0x0E)] {
        p.add(store(RI + register, value));
    }
    // Step 5: Delay, with 16 bytes and its halves the wrong way round
    p.add(store(MI_MODE, 0x10F));
    p.add(store(ALL + delay_at, 0x1808_2838));
    // Step 6: RefRow, and all chips at the top. The page says that registers at 4 in their 8 bytes need the upper mode
    if upper {
        p.add(store(MI_MODE, 0x2000));
    }
    p.add(store(ALL + 0x14, 0));
    p.add(store(ALL + 0x04, 0x8000_0000));
    if !upper {
        p.add(store(MI_MODE, 0x2000));
    }
    // Step 8, for each chip: S0 counts them
    p.add([addiu(S0, ZERO, 0)]);
    p.add(set(S4, KEPT));
    p.here("chip");
    p.add([sll(T0, S0, 27)]);
    p.add(set(T1, TOP + 4));
    p.add([sw(T0, 0, T1)]);
    p.add(set(S1, REGISTERS));
    p.add([sll(T1, S0, 11), addu(S1, S1, T1)]);
    p.add(set(S3, MEMORY));
    p.add([sll(T1, S0, 21), addu(S3, S3, T1)]);
    p.add(set(S2, TABLE));
    p.add([addiu(T3, ZERO, 64)]);
    p.here("current");
    p.add([lw(T1, 0, S2), sw(T1, 0xC, S1)]);
    p.add([addiu(T2, ZERO, -1), sw(T2, 0, S3), lw(T4, 0, S3)]);
    p.branch(beq(T4, T2, 0), "found");
    p.add([addiu(S2, S2, 4), addiu(T3, T3, -1)]);
    p.branch(bne(T3, ZERO, 0), "current");
    // No chip answers: there are no more
    p.branch(beq(ZERO, ZERO, 0), "second");
    p.here("found");
    // The same current, set automatically, which is kept for the second pass
    p.add([lui(T5, 0x8000), or(T1, T1, T5), sw(T1, 0xC, S1)]);
    p.add([sll(T6, S0, 2), addu(T6, T6, S4), sw(T1, 0, T6)]);
    // What the chip is
    p.add([lw(T4, 0, S1), addiu(S0, S0, 1), addiu(T3, ZERO, 8)]);
    p.branch(bne(S0, T3, 0), "chip");
    // Step 9: all of them off, and at the top
    p.here("second");
    p.add(store(ALL + 0x0C, 0xC400_0000));
    p.add(store(ALL + 0x04, 0x8000_0000));
    // Step 10: each one in its place, with its current
    p.add([addiu(S5, ZERO, 0)]);
    p.here("place");
    p.branch(beq(S5, S0, 0), "end");
    p.add([sll(T0, S5, 27)]);
    p.add(set(T1, TOP + 4));
    p.add([sw(T0, 0, T1)]);
    p.add(set(S1, REGISTERS));
    p.add([sll(T1, S5, 11), addu(S1, S1, T1)]);
    p.add([sll(T6, S5, 2), addu(T6, T6, S4), lw(T1, 0, T6), sw(T1, 0xC, S1)]);
    p.add([addiu(S5, S5, 1)]);
    p.branch(beq(ZERO, ZERO, 0), "place");
    p.here("end");
    p.add(set(T0, DMEM_CHIPS));
    p.add([sw(S0, 0, T0)]);
    p.add(store(MI_MODE, 0x1000));
    // Step 11: refresh, with a bit for each chip of 2 MB
    p.add([addiu(T1, ZERO, 1), T1 << 16 | S0 << 21 | T1 << 11 | 4]);
    p.add([addiu(T1, T1, -1), sll(T1, T1, 19)]);
    p.add(set(T0, 0x6_3634));
    p.add([or(T1, T1, T0)]);
    p.add(set(T0, RI + 0x10));
    p.add([sw(T1, 0, T0)]);
    p.add(end_boot());
    // The table of currents, set by hand and with the chip on, from none to all
    let table = (0..64u32).map(|steps| 0x4600_0000 | crate::rdram::spread(63 - steps));
    let mut words = p.done();
    assert!(words.len() * 4 <= 0xC00 - 0x40, "the program reaches its table");
    words.resize((0xC00 - 0x40) / 4, 0);
    words.extend(table);
    words
}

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

/// **The RSP waits for DPC_CURRENT to change, and the processor changes it after about `delay` rounds of its own loop,** by giving the RDP
/// commands at 100000h (DPC_START, then DPC_END). Then the RSP keeps DPC_CLOCK and DPC_CURRENT at DMEM's F00h and F04h, and breaks with its
/// interrupt. The processor waits for it in a loop that uses nothing, and its handler keeps Count at 3000h of the memory and ends the boot.
/// It runs from the memory with its cache, so only the RSP's stops let it see the interrupt in time. A core that passes the RSP's loop has to
/// see the write in the middle of it.
pub fn rsp_waits_for_dpc(delay: u32) -> Vec<u32> {
    // COP0's registers 10 and 12 are DPC_CURRENT and DPC_CLOCK
    let rsp = [
        mfc0(T0, 10),
        mfc0(T1, 10),
        beq(T1, T0, -2),
        NOP,
        mfc0(T2, 12),
        sw(T2, 0xF00, ZERO),
        sw(T1, 0xF04, ZERO),
        BREAK,
        NOP,
    ];
    // The handler, at the vector for interrupts in the memory: it never returns
    let mut handler = vec![mfc0(K1, 9)];
    handler.extend(set(K0, 0xA000_3000));
    handler.extend([sw(K1, 0, K0)]);
    handler.extend(store(SP_STATUS, 0x8));
    handler.extend(end_boot());
    let mut main = Program::new();
    main.add(store(MI_MASK, 0x2));
    main.add(store(SP_PC, 0));
    // It clears halt and broke, and sets the interrupt on break
    main.add(store(SP_STATUS, 0x105));
    main.add([addiu(T3, ZERO, delay as i32)]);
    main.here("delay");
    main.add([addiu(T3, T3, -1)]);
    main.branch(bne(T3, ZERO, 0), "delay");
    main.add(store(0xA410_0000, 0x10_0000));
    main.add(store(0xA410_0004, 0x10_0040));
    // IE and IM2, without BEV and ERL
    main.add([ori(T0, ZERO, 0x401), mtc0(T0, 12), NOP, NOP]);
    main.add([beq(ZERO, ZERO, -1), NOP]);

    let mut boot = set_up_memory();
    // KSEG0 is cached (K0 is 3)
    boot.extend([mfc0(T0, 16), ori(T0, T0, 3), mtc0(T0, 16)]);
    boot.extend(copy(0xA400_1000, &rsp));
    boot.extend(copy(0xA000_0180, &handler));
    boot.extend(copy(0xA000_1000, &main.done()));
    boot.extend([&set(T0, 0x8000_1000)[..], &[jr(T0), NOP]].concat());
    boot
}

/// **The RSP gives the RDP commands for ever and adds up what it reads of DPC_CURRENT and DPC_STATUS meanwhile, and the processor reads
/// SP_STATUS** after waits of different lengths. The sum keeps what each of these reads gives, also when the processor's
/// access comes while the RSP is ahead of it.
pub fn rsp_sums_dpc_while_the_processor_looks() -> Vec<u32> {
    // COP0's registers 8 to 11 are DPC_START, DPC_END, DPC_CURRENT and DPC_STATUS
    let addu = |rd: u32, rs: u32, rt: u32| rs << 21 | rt << 16 | rd << 11 | 0x21;
    let andi = |rt: u32, rs: u32, value: u32| 0x0C << 26 | rs << 21 | rt << 16 | value;
    let bgtz = |rs: u32| 0x07 << 26 | rs << 21;
    let mut rsp =
        vec![lui(T3, 0x10), mtc0(T3, 8), addiu(T4, T3, 0x400), mtc0(T4, 9), addiu(T5, ZERO, 60)];
    let round = [mfc0(T0, 10), mfc0(T1, 11), addu(T2, T2, T0), addu(T2, T2, T1), addiu(T5, T5, -1)];
    rsp.extend(round);
    rsp.extend([bne(T5, ZERO, -1 - round.len() as i32), NOP]);
    rsp.extend([beq(ZERO, ZERO, -1 - rsp.len() as i32), NOP]);
    let mut main = Program::new();
    main.add(store(SP_PC, 0));
    main.add(store(SP_STATUS, 0x1));
    main.add(set(S0, SP_STATUS));
    main.here("look");
    main.add([lw(T0, 0, S0), addiu(S1, S1, 7), andi(T3, S1, 0x3F)]);
    main.here("delay");
    main.add([addiu(T3, T3, -1)]);
    main.branch(bgtz(T3), "delay");
    main.branch(beq(ZERO, ZERO, 0), "look");

    let mut boot = set_up_memory();
    boot.extend([mfc0(T0, 16), ori(T0, T0, 3), mtc0(T0, 16)]);
    boot.extend(copy(0xA400_1000, &rsp));
    boot.extend(copy(0xA000_1000, &main.done()));
    boot.extend([&set(T0, 0x8000_1000)[..], &[jr(T0), NOP]].concat());
    boot
}

/// **The RSP counts for ever, and the processor waits for the VI's interrupts, with nothing else.** The VI interrupts at line 2 of each field,
/// and the handler keeps Count of the first 16 at 3000h of the memory, counts them at 2000h, and clears the interrupt. The processor waits in
/// a loop that uses nothing, so a console that parks it has to see each interrupt at its time, however often the RSP stops it.
pub fn rsp_runs_vi_interrupts() -> Vec<u32> {
    rsp_runs_vi_interrupts_while(&[beq(ZERO, ZERO, -1), NOP])
}

/// The same, with a loop that turns the MI's interrupts off and on again in each round and counts the rounds, as one that goes through an operating
/// system does.
pub fn vi_interrupts_while_masks_change() -> Vec<u32> {
    let round = [
        lw(S2, 0xC, S0),
        // Without the VI's interrupt, and with it
        sw(S3, 0xC, S0),
        addiu(S1, S1, 1),
        sw(S4, 0xC, S0),
        lw(S2, 8, S0),
    ];
    let mut idle = set(S0, 0xA430_0000).to_vec();
    idle.extend([addiu(S3, ZERO, 0x40), addiu(S4, ZERO, 0x80)]);
    idle.extend(round);
    idle.extend([NOP; 18]);
    idle.extend([beq(ZERO, ZERO, -1 - 18 - round.len() as i32), NOP]);
    rsp_runs_vi_interrupts_while(&idle)
}

/// The same, with a loop that waits for Count again and again.
pub fn vi_interrupts_while_time_passes() -> Vec<u32> {
    // SUBU and SLTU
    let register =
        |function: u32, rs: u32, rt: u32, rd: u32| rs << 21 | rt << 16 | rd << 11 | function;
    let idle = [
        ori(S3, ZERO, 0x7000),
        mfc0(S0, 9),
        mfc0(S1, 9),
        addiu(S4, S4, 1),
        register(0x23, S1, S0, S2),
        register(0x2B, S2, S3, S2),
        bne(S2, ZERO, -5),
        NOP,
        beq(ZERO, ZERO, -8),
        NOP,
    ];
    rsp_runs_vi_interrupts_while(&idle)
}

fn rsp_runs_vi_interrupts_while(idle: &[u32]) -> Vec<u32> {
    let rsp = [addiu(T0, T0, 1), beq(ZERO, ZERO, -2), NOP];
    // The handler, at the vector for interrupts in the memory
    let mut p = Program::new();
    p.add([mfc0(K1, 9)]);
    p.add(set(K0, 0xA000_2000));
    p.add([lw(T2, 0, K0), addiu(T3, ZERO, 16)]);
    p.branch(beq(T2, T3, 0), "counted");
    p.add([sll(T4, T2, 2), addu(T4, T4, K0), sw(K1, 0x1000, T4)]);
    p.here("counted");
    p.add([addiu(T2, T2, 1), sw(T2, 0, K0)]);
    // Writing VI_CURRENT clears it
    p.add(store(0xA440_0010, 0));
    p.add([ERET, NOP]);
    let handler = p.done();
    let mut main = Vec::new();
    // The VI: its interrupt at line 2, as the trials have it
    for (register, value) in [(0x18, 525), (0x1C, 3093), (0x0C, 2), (0x28, 0x25_01FF), (0x00, 2)] {
        main.extend(store(0xA440_0000 + register, value));
    }
    // Only the VI's interrupt
    main.extend(store(MI_MASK, 0x80));
    main.extend(store(SP_PC, 0));
    main.extend(store(SP_STATUS, 0x5));
    main.extend(store(0xBFC0_07FC, 8));
    // IE and IM2, without BEV and ERL
    main.extend([ori(T0, ZERO, 0x401), mtc0(T0, 12), NOP, NOP]);
    main.extend(idle);

    let mut boot = set_up_memory();
    boot.extend([mfc0(T0, 16), ori(T0, T0, 3), mtc0(T0, 16)]);
    boot.extend(copy(0xA400_1000, &rsp));
    boot.extend(copy(0xA000_0180, &handler));
    boot.extend(copy(0xA000_1000, &main));
    boot.extend([&set(T0, 0x8000_1000)[..], &[jr(T0), NOP]].concat());
    boot
}
