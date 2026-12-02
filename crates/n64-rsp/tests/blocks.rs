//! Blocks give the same as running each step in the plain way: random programs with jumps in delay slots, halts, DMA into IMEM
//! and writes of the processor, in pieces of any size, with accesses and loaded states.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use n64_rsp::Rsp;
use n64_rsp::decode::{BRANCH, decode};

/// A program of any instructions, with more of those that can be seen from outside, and of
/// short jumps. Few of them halt. `quiet` is 0 for that, 1 for only a few that can be seen, and 2 for none.
/// With 2, no jump is in a delay slot either, as that counts as seen.
fn program(random: &mut Random, quiet: u32) -> Vec<u32> {
    let mut program: Vec<u32> = (0..1024)
        .map(|n| {
            let any = random.next();
            let kind = match quiet {
                0 => random.below(40),
                1 => random.below(400),
                _ => 40,
            };
            let near = random.below(24) as i32 - 12;
            match kind {
                0 => [BREAK, NOP, NOP][random.below(3) as usize],
                1 => mtc0(any & 31, 4),
                2 | 3 => mtc0(any & 31, [0, 1, 2, 3, 7][random.below(5) as usize]),
                4 => mtc0(any & 31, 8 + any % 8),
                5 => mfc0(any & 31, any >> 8 & 15),
                6 if random.below(4) == 0 => jr(any & 31),
                _ => match random.below(16) {
                    0 => bne(any & 31, any >> 8 & 31, near),
                    1 => beq(any & 31, any >> 8 & 31, near),
                    2 => j((4 * n + 4 * near) as u32 & 0xfff),
                    3 => addiu(any & 31, any >> 8 & 31, near),
                    4 => ori(any & 31, 0, any as i32 >> 8 & 0x1fff),
                    5 => lw(any & 31, any as i32 >> 8 & 0xfff, 0),
                    6 => sw(any & 31, any as i32 >> 8 & 0xfff, 0),
                    7 => lwc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                    8 => swc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                    9 => move2(any >> 8 & 6, any & 31, any >> 13 & 31, any >> 18 & 15),
                    _ => vector(any & 63, any >> 6 & 31, any >> 11 & 31, any >> 16 & 31, any >> 28),
                },
            }
        })
        .collect();
    if quiet == 2 {
        let jumps = |word: u32| decode(word).has(BRANCH);
        for n in 0..1024 {
            if jumps(program[n]) && jumps(program[(n + 1) % 1024]) {
                program[(n + 1) % 1024] = NOP;
            }
        }
    }
    program
}

/// An RSP with a random program and registers that has just started, at time 10.
fn start(random: &mut Random, quiet: u32) -> (Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &program(random, quiet));
    for byte in rsp.dmem.iter_mut() {
        *byte = random.next() as u8;
    }
    for register in &mut rsp.scalar.r[1..] {
        *register = random.next() >> random.below(24);
    }
    for register in &mut rsp.vector.r {
        register.0 = random.lanes();
    }
    console.time = [None, Some(0), Some(70)][random.below(3) as usize];
    rsp.write(0, PC, random.next(), &mut console);
    let on_break = [0, 1 << 8][random.below(2) as usize];
    rsp.write(10, STATUS, 1 | on_break, &mut console);
    (rsp, console)
}

/// Something that the processor does. The same for each RSP that gets the same numbers.
fn access(rsp: &mut Rsp, console: &mut Console, at: u64, kind: u32, value: u32) -> u32 {
    match kind % 16 {
        0 => rsp.write(at, STATUS, value & 0x1ff_fffc | 1, console),
        1 => rsp.write(at, STATUS, 2, console),
        2 => rsp.write(at, PC, value, console),
        3 => rsp.write(at, IMEM + (value & 0xffc), value.rotate_left(9), console),
        4 => rsp.write(at, DMEM + (value & 0xffc), value.rotate_left(9), console),
        5 => rsp.write(at, DMA_ADDRESS, value, console),
        6 => rsp.write(at, DMA_RAM, value & 0xffff, console),
        7 => rsp.write(at, DMA_READ, value & 0xff00_70ff, console),
        8 => rsp.write(at, DMA_WRITE, value & 0xff00_70ff, console),
        9 => rsp.write(at, SEMAPHORE, 0, console),
        10 => return rsp.read(at, SEMAPHORE, console),
        11 => return rsp.read(at, STATUS, console),
        12 => return rsp.read(at, DMA_RAM, console),
        13 => return rsp.read(at, DMEM + (value & 0xffc), console),
        14 => return rsp.read(at, PC, console),
        // It goes on after it was halted.
        _ => rsp.write(at, STATUS, 1, console),
    }
    0
}

#[test]
fn blocks_give_the_same_as_plain_steps_in_any_pieces_with_accesses_and_loaded_states() {
    let mut random = Random::new(31);
    let mut steps = 0;
    for round in 0..600 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let (mut plain, mut its_console) = (rsp.clone(), console.clone());
        plain.set_plain_steps(true);
        let mut at = 10;
        for _ in 0..40 {
            for _ in 0..random.below(6) {
                let size = 1 << random.below(10);
                at += u64::from(random.below(size));
                rsp.run_to(at, &mut console);
                if random.below(3) == 0 {
                    plain.run_to(at, &mut its_console);
                }
            }
            plain.run_to(at, &mut its_console);
            assert!(rsp == plain, "round {round} at {at}");
            assert_eq!(console, its_console, "round {round} at {at}");
            if random.below(10) == 0 {
                let mut io = StateIo::save();
                rsp.state(&mut io);
                rsp = Rsp::new();
                rsp.state(&mut StateIo::load(io.into_bytes()));
                assert!(rsp.fits(at));
            }
            let (kind, value) = (random.next(), random.next());
            let read = access(&mut rsp, &mut console, at, kind, value);
            assert_eq!(access(&mut plain, &mut its_console, at, kind, value), read);
        }
        steps += plain.clock;
    }
    println!("{steps} cycles");
}
