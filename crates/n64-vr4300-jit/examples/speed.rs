//! How fast the processor runs small loops with the recompiler, or without it when `N64_JIT=0`: `cargo run --release --example speed -p n64-vr4300-jit`. With a loop's name after
//! `--`, it only runs that one.
//!
//! Each loop stays in the caches, but for the last two. **It shows the shape of the interpreter, and not how fast a game is:** these
//! loops are easy for the computer to predict.

use std::time::Instant;

use n64_vr4300::{Bus, Size, Vr4300, register};

/// Memory that answers after a fixed time.
struct Memory(Vec<u32>);

impl Memory {
    fn at(&mut self, address: u32) -> &mut u32 {
        let mask = self.0.len() - 1;
        &mut self.0[address as usize >> 2 & mask]
    }
}

impl Bus for Memory {
    fn read(&mut self, _: u64, address: u32, _: Size) -> (u64, u32) {
        (u64::from(*self.at(address)), 20)
    }

    fn write(&mut self, _: u64, address: u32, _: Size, value: u64) -> u32 {
        *self.at(address) = value as u32;
        10
    }

    fn write_masked(&mut self, _: u64, _: u32, _: u64, _: u8) -> u32 {
        10
    }

    fn read_line(&mut self, _: u64, address: u32, line: &mut [u32]) -> u32 {
        for (at, word) in line.iter_mut().enumerate() {
            *word = *self.at(address + 4 * at as u32);
        }
        30
    }

    fn write_line(&mut self, _: u64, address: u32, line: &[u32; 4]) -> u32 {
        for (at, &word) in line.iter().enumerate() {
            *self.at(address + 4 * at as u32) = word;
        }
        15
    }

    fn stop_at(&self) -> u64 {
        u64::MAX
    }

    fn interrupts(&self) -> u8 {
        0
    }
}

/// An instruction with an immediate.
const fn imm(opcode: u32, rs: u32, rt: u32, immediate: i32) -> u32 {
    opcode << 26 | rs << 21 | rt << 16 | immediate as u32 & 0xFFFF
}

/// An instruction with opcode 0.
const fn special(function: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | sa << 6 | function
}

/// A double-precision instruction.
const fn double(function: u32, fs: u32, ft: u32, fd: u32) -> u32 {
    0x11 << 26 | 17 << 21 | ft << 16 | fs << 11 | fd << 6 | function
}

/// The end of each loop: back to its start, which is `words` instructions before.
fn close(body: &[u32]) -> Vec<u32> {
    let back = -(body.len() as i32) - 2;
    [body, &[imm(9, 1, 1, 1), imm(4, 0, 0, back), 0]].concat()
}

fn main() {
    let compute = [
        special(0x21, 1, 5, 5, 0),
        special(0x00, 0, 5, 6, 7),
        special(0x26, 5, 6, 5, 0),
        special(0x02, 0, 5, 6, 9),
        special(0x26, 5, 6, 5, 0),
        special(0x2B, 5, 6, 7, 0),
        special(0x21, 7, 8, 8, 0),
        imm(0x0C, 5, 9, 0xFF),
        imm(0x0D, 9, 9, 0x100),
        special(0x23, 8, 9, 10, 0),
    ];
    let memory = [
        imm(0x23, 2, 5, 0),
        imm(0x23, 2, 6, 4),
        imm(9, 5, 5, 1),
        special(0x21, 5, 6, 6, 0),
        imm(0x2B, 2, 5, 0),
        imm(0x24, 2, 7, 9),
        imm(0x2B, 2, 6, 8),
        special(0x24, 5, 6, 8, 0),
        imm(0x37, 2, 9, 16),
        imm(0x28, 2, 8, 24),
    ];
    let mapped: Vec<u32> =
        memory.iter().map(|&word| if word >> 31 == 1 { word + (1 << 21) } else { word }).collect();
    let float = [
        double(0, 2, 4, 6),
        double(2, 4, 6, 8),
        imm(0x35, 2, 10, 0),
        double(1, 8, 10, 12),
        double(0, 12, 6, 2),
        imm(0x3D, 2, 2, 8),
        imm(9, 5, 5, 1),
        special(0x21, 5, 6, 6, 0),
    ];
    // One load in each line of 16 KB, so that all of them miss. Then loads that go around the cache.
    let misses =
        [imm(0x23, 2, 5, 0), imm(9, 2, 2, 16), imm(0x0C, 2, 2, 0x3FFF), special(0x25, 2, 4, 2, 0)];
    let uncached = [imm(0x23, 10, 5, 0), imm(0x0C, 5, 5, 1)];
    println!("loop, million instructions a second, cycles for each instruction");
    for (name, body) in [
        ("integers", &compute[..]),
        ("loads and stores in kseg0", &memory[..]),
        ("loads and stores in mapped memory", &mapped[..]),
        ("doubles", &float[..]),
        ("loads that miss", &misses[..]),
        ("loads without the cache", &uncached[..]),
    ] {
        if std::env::args().nth(1).is_some_and(|only| only != name) {
            continue;
        }
        let mut best = f64::MAX;
        let (mut instructions, mut cycles) = (0, 0);
        for _ in 0..3 {
            let mut bus = Memory(vec![0; 1 << 18]);
            let program = close(body);
            bus.0[0x400..0x400 + program.len()].copy_from_slice(&program);
            let mut cpu = Vr4300::new();
            cpu.set_system(register::STATUS, 0x3000_0000);
            cpu.set_system(register::CONFIG, 3);
            cpu.set_system(register::ENTRY_HI, 0x4000);
            cpu.set_system(register::ENTRY_LO0, 0x4000 >> 6 | 0x1F);
            cpu.set_system(register::ENTRY_LO1, 0x5000 >> 6 | 0x1F);
            // TLBWI, and then nothing: 8 instructions are run with it.
            bus.0[0x300] = 0x4200_0002;
            cpu.set_pc(0xFFFF_FFFF_8000_0C00);
            cpu.run(&mut bus, 200);
            let data = 0xFFFF_FFFF_8000_4000;
            for (register, value) in [(2, data), (3, 0x4000), (4, data), (10, data + 0x2000_0000)] {
                cpu.set_register(register, value);
            }
            for number in [2, 4] {
                cpu.set_float(number, 1.5f64.to_bits());
            }
            cpu.set_pc(0xFFFF_FFFF_8000_1000);
            let (before, at) = (cpu.instructions(), cpu.now());
            let end = at + 200_000_000;
            let start = Instant::now();
            if std::env::var("N64_JIT").is_ok_and(|value| value == "0") {
                cpu.run(&mut bus, end);
            } else {
                n64_vr4300_jit::Jit::new(n64_jit::Check::Off)
                    .expect("a host that Cranelift supports")
                    .run(&mut cpu, &mut bus, end);
            }
            let time = start.elapsed().as_secs_f64();
            instructions = cpu.instructions() - before;
            cycles = cpu.now() - at;
            best = best.min(time);
        }
        let rate = instructions as f64 / best / 1e6;
        println!("{name}: {rate:.0}, {:.2}", cycles as f64 / instructions as f64);
    }
}
