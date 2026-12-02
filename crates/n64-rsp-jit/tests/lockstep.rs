//! The recompiler gives the same as the interpreter's plain steps: random programs with the vector unit's calculations, loads and stores
//! and the scalar unit, from random states, in pieces of any size.

use n64_rsp::vector::Lanes;
use n64_rsp::{Bus, Rsp};
use n64_rsp_jit::Jit;

#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Console {
    calls: u64,
}

impl Bus for Console {
    fn dma_time(&mut self, _: u64, _: u32, _: usize, _: bool) -> u32 {
        self.calls += 1;
        8
    }
    fn dma_read(&mut self, _: u64, _: u32, _: &mut [u8]) {
        self.calls += 1;
    }
    fn dma_write(&mut self, _: u64, _: u32, _: &[u8]) {
        self.calls += 1;
    }
    fn read_dpc(&mut self, at: u64, _: u8) -> u32 {
        self.calls += 1;
        at as u32
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {
        self.calls += 1;
    }
    fn set_interrupt(&mut self, _: u64, _: bool) {
        self.calls += 1;
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
    fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }
    fn lane(&mut self) -> u16 {
        match self.below(10) {
            0 => 0,
            1 => 0x7fff,
            2 => 0x8000,
            3 => 0xffff,
            4 => 1,
            _ => self.next() as u16,
        }
    }
}

fn immediate(op: u32, rt: u32, rs: u32, value: u32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | value & 0xffff
}

/// A program of any instructions but those that use the console, with short branches, and a jump back to the start.
fn program(random: &mut Random) -> Vec<u32> {
    let mut program = Vec::new();
    while program.len() < 1000 {
        let any = random.next();
        let (a, b, c) = (any & 31, any >> 5 & 31, any >> 10 & 31);
        program.push(match random.below(20) {
            0..=7 => {
                0x12 << 26
                    | 1 << 25
                    | (any >> 15 & 15) << 21
                    | b << 16
                    | c << 11
                    | a << 6
                    | random.below(64)
            }
            8 => {
                0x32 << 26
                    | 20 << 21
                    | a << 16
                    | random.below(12) << 11
                    | random.below(16) << 7
                    | random.below(128)
            }
            9 => {
                0x3a << 26
                    | 20 << 21
                    | a << 16
                    | random.below(12) << 11
                    | random.below(16) << 7
                    | random.below(128)
            }
            10 => {
                0x12 << 26
                    | [0, 2, 4, 6][random.below(4) as usize] << 21
                    | b << 16
                    | c << 11
                    | random.below(16) << 7
            }
            11 => immediate(0x23, 1 + random.below(19), 20, random.below(0x1000)),
            12 => immediate(0x2b, b, 20, random.below(0x1000)),
            13 => immediate(
                [0x20, 0x21, 0x24, 0x25, 0x28, 0x29][random.below(6) as usize],
                1 + random.below(19),
                20,
                random.next(),
            ),
            14 => immediate(
                [0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f][random.below(7) as usize],
                1 + random.below(19),
                b,
                random.next(),
            ),
            15 => {
                b << 21
                    | c << 16
                    | (1 + random.below(19)) << 11
                    | (any >> 20 & 31) << 6
                    | [0, 2, 3, 4, 6, 7, 0x20, 0x22, 0x24, 0x25, 0x26, 0x27, 0x2a, 0x2b]
                        [random.below(14) as usize]
            }
            16 if random.below(3) == 0 => immediate(0x05, b, c, random.below(8)),
            _ => 0,
        });
    }
    program.push(0x02 << 26);
    program.push(0);
    program
}

fn start(random: &mut Random) -> Rsp {
    let mut rsp = Rsp::new();
    for (n, word) in program(random).into_iter().enumerate() {
        rsp.imem[4 * n..4 * n + 4].copy_from_slice(&word.to_be_bytes());
    }
    for byte in rsp.dmem.iter_mut() {
        *byte = random.next() as u8;
    }
    for register in &mut rsp.scalar.r[1..20] {
        *register = random.next();
    }
    rsp.scalar.r[20] = random.below(0x1000);
    for lanes in rsp.vector.r.iter_mut().chain([
        &mut rsp.vector.high,
        &mut rsp.vector.mid,
        &mut rsp.vector.low,
    ]) {
        *lanes = Lanes(core::array::from_fn(|_| random.lane()));
    }
    for flags in [
        &mut rsp.vector.carry,
        &mut rsp.vector.unequal,
        &mut rsp.vector.compare,
        &mut rsp.vector.greater,
    ] {
        *flags = Lanes(core::array::from_fn(|_| if random.below(2) == 0 { 0 } else { 0xffff }));
    }
    rsp.forget_code();
    rsp.write(0, 0x0404_0010, 1, &mut Console::default());
    rsp
}

#[test]
fn the_recompiler_gives_the_same_as_plain_steps() {
    let mut random = Random(0x1234_5678_9abc_def1);
    for round in 0..200 {
        let mut plain = start(&mut random);
        let mut compiled = plain.clone();
        plain.set_plain_steps(true);
        compiled.set_recompiler(Some(Box::new(Jit::with_most(1 + random.below(8) as usize))));
        let (mut one, mut other) = (Console::default(), Console::default());
        let mut at = 0;
        for piece in 0..40 {
            let size = 1 << random.below(10);
            at += 1 + u64::from(random.below(size));
            plain.run_to(at, &mut one);
            compiled.run_to(at, &mut other);
            assert!(
                plain == compiled,
                "round {round}, piece {piece} at {at}:\\n{:?}\\n{:?}",
                plain.vector,
                compiled.vector
            );
        }
    }
}
