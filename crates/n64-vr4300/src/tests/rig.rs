//! A processor with a small bus of its own, and memory.

use crate::cache::{self, InstructionCache};
use crate::processor::{Stage, Vr4300};
use crate::{Bus, NO_ANSWER, Size, register};

/// A call that the bus got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Read(u32, Size),
    Write(u32, Size, u64),
    Masked(u32, u64, u8),
    ReadLine(u32, usize),
    WriteLine(u32, [u32; 4]),
}

/// How much memory there is. All addresses below the vectors for starting up are in it again and again.
pub const SIZE: usize = 1 << 20;

/// The bus: memory at all addresses, with the vectors for starting up apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestBus {
    pub memory: Vec<u8>,
    pub rom: Vec<u8>,
    /// Each call, with its time.
    pub calls: Vec<(u64, Call)>,
    /// How long reads, writes, lines of data, lines of instructions, and written lines take.
    pub waits: [u32; 5],
    pub stop: u64,
    pub pins: u8,
    /// Reads at this address, and lines with it, are answered with an error.
    pub bad: u32,
    /// Reads at this address, and lines with it, have no answer.
    pub dead: u32,
    /// How often [`Bus::failed`] was called, and whether the last call to the bus was one that it is for.
    pub asked: usize,
    pub can_be_asked: bool,
    pub has_failed: bool,
}

impl TestBus {
    fn at(&mut self, address: u32) -> &mut [u8] {
        if address >= 0x1FC0_0000 {
            let at = (address - 0x1FC0_0000) as usize & 0xFFF;
            &mut self.rom[at..]
        } else {
            &mut self.memory[address as usize & (SIZE - 1)..]
        }
    }

    pub fn word(&mut self, address: u32) -> u32 {
        u32::from_be_bytes(self.at(address)[..4].try_into().unwrap())
    }

    pub fn set_word(&mut self, address: u32, value: u32) {
        self.at(address)[..4].copy_from_slice(&value.to_be_bytes());
    }

    pub fn set_words(&mut self, address: u32, values: &[u32]) {
        for (at, &value) in values.iter().enumerate() {
            self.set_word(address + 4 * at as u32, value);
        }
    }

    fn note(&mut self, at: u64, call: Call) {
        if let Some(&(last, _)) = self.calls.last() {
            assert!(at >= last, "time went back");
        }
        assert!(at < self.stop, "{call:?} at {at}, and the stop is {}", self.stop);
        assert!(!self.can_be_asked, "nobody asked whether a read failed");
        self.calls.push((at, call));
    }

    /// The answer to a read of some bytes.
    fn answer(&mut self, address: u32, bytes: u32, wait: u32) -> u32 {
        let has = |place: u32| place & !(bytes - 1) == address;
        self.has_failed = has(self.bad);
        self.can_be_asked = !has(self.dead);
        if has(self.dead) { NO_ANSWER } else { wait }
    }
}

impl Bus for TestBus {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        self.note(at, Call::Read(address, size));
        let bytes = match size {
            Size::Byte => 1,
            Size::Half => 2,
            Size::Word => 4,
            Size::Double => 8,
        };
        assert_eq!(address as usize % bytes, 0);
        let value = self.at(address)[..bytes].iter().fold(0, |v, &b| v << 8 | u64::from(b));
        // What is above the value must not matter.
        let above = if bytes == 8 { 0 } else { 0xABCD_EF01_2345_6789 << (8 * bytes) };
        (value | above, self.answer(address, bytes as u32, self.waits[0]))
    }

    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
        self.note(at, Call::Write(address, size, value));
        let bytes = match size {
            Size::Byte => 1,
            Size::Half => 2,
            Size::Word => 4,
            Size::Double => 8,
        };
        assert_eq!(address as usize % bytes, 0);
        self.at(address)[..bytes].copy_from_slice(&value.to_be_bytes()[8 - bytes..]);
        self.waits[1]
    }

    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        self.note(at, Call::Masked(address, value, mask));
        for (byte, value) in value.to_be_bytes().into_iter().enumerate() {
            if mask & 0x80 >> byte != 0 {
                self.at(address & !7)[byte] = value;
            }
        }
        self.waits[1]
    }

    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        self.note(at, Call::ReadLine(address, line.len()));
        assert_eq!(address as usize % (4 * line.len()), 0);
        for (place, word) in line.iter_mut().enumerate() {
            *word = self.word(address + 4 * place as u32);
        }
        let wait = self.waits[if line.len() == 4 { 2 } else { 3 }];
        self.answer(address, 4 * line.len() as u32, wait)
    }

    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        self.note(at, Call::WriteLine(address, *line));
        assert_eq!(address % 16, 0);
        self.set_words(address, line);
        self.waits[4]
    }

    fn stop_at(&self) -> u64 {
        self.stop
    }

    fn interrupts(&self) -> u8 {
        self.pins
    }

    fn failed(&mut self) -> bool {
        assert!(std::mem::take(&mut self.can_be_asked), "this is not right after a read");
        self.asked += 1;
        self.has_failed
    }
}

/// Where programs are, as physical addresses and in kseg0.
pub const PROGRAM: u32 = 0x1000;
pub const START: u64 = 0xFFFF_FFFF_8000_1000;
/// Where a test can have data, in kseg0 and in kseg1.
pub const DATA: u64 = 0xFFFF_FFFF_8000_4000;
pub const UNCACHED: u64 = 0xFFFF_FFFF_A000_4000;

/// CU1, CU0 and nothing else: Kernel mode with 32-bit addresses, and no interrupts.
pub const STATUS: u64 = 0x3000_0000;

/// A processor and its bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rig {
    pub cpu: Vr4300,
    pub bus: TestBus,
}

impl Rig {
    /// A program in the instruction cache and in memory, about to start in Kernel mode, with kseg0 cached.
    pub fn new(program: &[u32]) -> Self {
        let mut rig = Self {
            cpu: Vr4300::new(),
            bus: TestBus {
                memory: vec![0; SIZE],
                rom: vec![0; 0x1000],
                calls: Vec::new(),
                waits: [20, 10, 30, 40, 12],
                stop: u64::MAX,
                pins: 0,
                bad: u32::MAX,
                dead: u32::MAX,
                asked: 0,
                can_be_asked: false,
                has_failed: false,
            },
        };
        rig.bus.set_words(PROGRAM, program);
        rig.cpu.set_system(register::STATUS, STATUS);
        rig.cpu.set_system(register::CONFIG, 3);
        // No timer interrupt for a long time.
        rig.cpu.set_system(register::COMPARE, 0xFFFF_FFFF);
        rig.warm(START, program.len() + 32);
        rig.cpu.set_pc(START);
        rig
    }

    /// Puts instructions in the cache, so that their time is not that of misses.
    pub fn warm(&mut self, from: u64, words: usize) {
        for at in (from & !31..from + 4 * words as u64).step_by(32) {
            let physical = at as u32 & 0x1FFF_FFFF;
            let line = InstructionCache::line(at);
            for word in 0..8 {
                self.cpu.code.line_mut(line)[word] = self.bus.word(physical + 4 * word as u32);
            }
            self.cpu.code.tags[line] = physical & !0xFFF | cache::VALID;
            self.cpu.scratch.code_writes[line] += 1;
        }
    }

    /// Sets general registers.
    pub fn with(mut self, registers: &[(usize, u64)]) -> Self {
        for &(number, value) in registers {
            self.cpu.set_register(number, value);
        }
        self
    }

    /// Sets a register of CP0.
    pub fn with_system(mut self, number: usize, value: u64) -> Self {
        self.cpu.set_system(number, value);
        self
    }

    /// Goes as little further as it can.
    pub fn step(&mut self) {
        let now = self.cpu.now();
        self.cpu.run(&mut self.bus, now + 1);
        assert!(self.cpu.now() > now, "time stands still");
    }

    /// Whether the current instruction has not begun.
    fn is_at_start(&self) -> bool {
        self.cpu.pipe.stage == Stage::Start
    }

    /// Runs until it is at an address, and gives the time there. The instruction there has not begun.
    #[track_caller]
    pub fn run_to(&mut self, address: u64) -> u64 {
        for _ in 0..10_000 {
            if self.cpu.pc() == address {
                if self.cpu.pipe.stage == Stage::Fetch {
                    // Only the next instruction is missing, as after an exception. A run would go on to run this one.
                    self.cpu.scratch.until = u64::MAX;
                    self.cpu.resume_fetch(&mut self.bus);
                }
                if self.is_at_start() {
                    return self.cpu.now();
                }
            }
            self.step();
        }
        panic!("it never came to {address:X}, and is at {:X}", self.cpu.pc());
    }

    /// Runs some instructions from the start of the program.
    #[track_caller]
    pub fn run_words(&mut self, words: u64) -> u64 {
        self.run_to(START + 4 * words)
    }

    /// The calls to the bus, without their times.
    pub fn calls(&self) -> Vec<Call> {
        self.bus.calls.iter().map(|&(_, call)| call).collect()
    }

    /// ExcCode in Cause.
    pub fn code(&self) -> u64 {
        self.cpu.system(register::CAUSE) >> 2 & 31
    }
}

/// How long some instructions take that start in the cache, beyond one cycle for each. Two more come after them.
#[track_caller]
pub fn extra(program: &[u32], setup: impl Fn(Rig) -> Rig) -> u64 {
    let words = [program, &[0, 0]].concat();
    let mut rig = setup(Rig::new(&words));
    let start = rig.run_words(0);
    rig.run_words(words.len() as u64) - start - words.len() as u64
}

/// Numbers that look random, and are the same each time (xorshift64*).
#[derive(Clone, Debug)]
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number below `limit`.
    pub fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 32) % limit
    }

    /// One of some values.
    pub fn one<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len() as u64) as usize]
    }
}
