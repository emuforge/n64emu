//! What the tests share: a small assembler, a console that writes down what the RSP does, and
//! numbers that look random and are the same each time.
#![allow(dead_code, reason = "each test uses some of it")]

use n64_rsp::{Bus, Rsp, row_cycles};

pub const DMEM: u32 = 0x0400_0000;
pub const IMEM: u32 = 0x0400_1000;
pub const DMA_ADDRESS: u32 = 0x0404_0000;
pub const DMA_RAM: u32 = 0x0404_0004;
pub const DMA_READ: u32 = 0x0404_0008;
pub const DMA_WRITE: u32 = 0x0404_000c;
pub const STATUS: u32 = 0x0404_0010;
pub const DMA_FULL: u32 = 0x0404_0014;
pub const DMA_BUSY: u32 = 0x0404_0018;
pub const SEMAPHORE: u32 = 0x0404_001c;
pub const PC: u32 = 0x0408_0000;

/// In SP_STATUS as it is read.
pub const HALTED: u32 = 1;
pub const BROKEN: u32 = 2;
pub const BUSY: u32 = 4;
pub const FULL: u32 = 8;

/// What the RSP did to the rest of the console, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Time(u32, usize, bool),
    Read(u32, usize),
    Write(u32, usize),
    ReadDpc(u8),
    WriteDpc(u8, u32),
    Interrupt(bool),
}

/// A console with 64 KB of RDRAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Console {
    pub ram: Vec<u8>,
    pub dpc: [u32; 8],
    pub calls: Vec<(u64, Call)>,
    /// What each row takes, when it is not what it takes by itself.
    pub time: Option<u32>,
    /// It lets a lead make reads of the RDP's registers ahead (`Bus::may_call_ahead`).
    pub ahead: bool,
}

impl Default for Console {
    fn default() -> Self {
        let mut random = Random::new(5);
        let ram = (0..0x10000).map(|_| random.next() as u8).collect();
        Self { ram, dpc: [0; 8], calls: Vec::new(), time: None, ahead: false }
    }
}

impl Bus for Console {
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32 {
        self.calls.push((at, Call::Time(address, bytes, write)));
        self.time.unwrap_or(row_cycles(bytes))
    }

    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) {
        self.calls.push((at, Call::Read(address, data.len())));
        for (n, byte) in data.iter_mut().enumerate() {
            *byte = self.ram.get((address as usize + n) & 0xff_ffff).copied().unwrap_or(0);
        }
    }

    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) {
        self.calls.push((at, Call::Write(address, data.len())));
        for (n, &byte) in data.iter().enumerate() {
            if let Some(to) = self.ram.get_mut((address as usize + n) & 0xff_ffff) {
                *to = byte;
            }
        }
    }

    fn read_dpc(&mut self, at: u64, register: u8) -> u32 {
        self.calls.push((at, Call::ReadDpc(register)));
        // It depends on the time, as the RDP's clock does.
        self.dpc[usize::from(register)] ^ at as u32
    }

    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
        self.calls.push((at, Call::WriteDpc(register, value ^ u32::from(dmem[0]))));
        self.dpc[usize::from(register)] = value;
    }

    fn may_call_ahead(&mut self, _: n64_rsp::CallKind, _: u64) -> bool {
        self.ahead
    }

    fn set_interrupt(&mut self, at: u64, on: bool) {
        self.calls.push((at, Call::Interrupt(on)));
    }
}

impl Console {
    /// The calls but for those that ask for a time.
    pub fn copies(&self) -> Vec<(u64, Call)> {
        self.calls.iter().filter(|(_, call)| !matches!(call, Call::Time(..))).cloned().collect()
    }
}

/// Numbers that look random.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }

    pub fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }

    /// One of some values that are at a limit, or any.
    pub fn lane(&mut self) -> u16 {
        match self.below(12) {
            0 => 0,
            1 => 1,
            2 => 0x7fff,
            3 => 0x8000,
            4 => 0x8001,
            5 => 0xffff,
            _ => self.next() as u16,
        }
    }

    pub fn lanes(&mut self) -> [u16; 8] {
        core::array::from_fn(|_| self.lane())
    }
}

/// An instruction with an opcode, two registers and 16 bits.
pub fn immediate(op: u32, rt: u32, rs: u32, value: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | value as u32 & 0xffff
}

/// One with three registers.
pub fn special(op: u32, rd: u32, rs: u32, rt: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | op
}

pub const NOP: u32 = 0;
pub const BREAK: u32 = 0x0d;

pub fn addiu(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x09, rt, rs, value)
}
pub fn ori(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x0d, rt, rs, value)
}
pub fn lui(rt: u32, value: i32) -> u32 {
    immediate(0x0f, rt, 0, value)
}
pub fn lw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x23, rt, rs, offset)
}
pub fn sw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x2b, rt, rs, offset)
}
/// The offset of a branch is in instructions, from its delay slot on.
pub fn beq(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x04, rt, rs, offset)
}
pub fn bne(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x05, rt, rs, offset)
}
pub fn j(address: u32) -> u32 {
    0x02 << 26 | address >> 2
}
pub fn jal(address: u32) -> u32 {
    0x03 << 26 | address >> 2
}
pub fn jr(rs: u32) -> u32 {
    special(0x08, 0, rs, 0)
}
pub fn mfc0(rt: u32, register: u32) -> u32 {
    0x10 << 26 | rt << 16 | register << 11
}
pub fn mtc0(rt: u32, register: u32) -> u32 {
    0x10 << 26 | 4 << 21 | rt << 16 | register << 11
}
/// MFC2 (0), CFC2 (2), MTC2 (4) and CTC2 (6).
pub fn move2(op: u32, rt: u32, vs: u32, element: u32) -> u32 {
    0x12 << 26 | op << 21 | rt << 16 | vs << 11 | element << 7
}
/// A calculation of the vector unit.
pub fn vector(op: u32, vd: u32, vs: u32, vt: u32, element: u32) -> u32 {
    0x12 << 26 | 1 << 25 | element << 21 | vt << 16 | vs << 11 | vd << 6 | op
}
/// A load of the vector unit. The offset is in units of its size.
pub fn lwc2(op: u32, vt: u32, element: u32, offset: i32, rs: u32) -> u32 {
    0x32 << 26 | rs << 21 | vt << 16 | op << 11 | element << 7 | offset as u32 & 0x7f
}
/// A store of the vector unit.
pub fn swc2(op: u32, vt: u32, element: u32, offset: i32, rs: u32) -> u32 {
    0x3a << 26 | rs << 21 | vt << 16 | op << 11 | element << 7 | offset as u32 & 0x7f
}

/// Puts a program at address 0 of IMEM, with zeros after it, as the processor would.
pub fn load(rsp: &mut Rsp, console: &mut Console, at: u64, program: &[u32]) {
    for n in 0..1024 {
        let word = program.get(n as usize).copied().unwrap_or(NOP);
        rsp.write(at, IMEM + 4 * n, word, console);
    }
    rsp.write(at, PC, 0, console);
}

/// Runs a program from address 0 until it halts, from time 0 on. The first step is at 1.
pub fn run(program: &[u32]) -> (Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, program);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(100_000, &mut console);
    assert!(rsp.status.halted, "the program did not halt");
    (rsp, console)
}
