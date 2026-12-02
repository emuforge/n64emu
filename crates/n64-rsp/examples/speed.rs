//! For developers: how much host time the RSP takes for each of its cycles, with a made-up program that works as microcode does
//! (vector loads, multiplications, stores, and a loop), run in pieces of a chosen size as the console runs it, with
//! `next_signal` after each piece. Usage: `cargo run --release -p n64-rsp --example speed [piece] [million cycles] [plain]`, where `plain` runs
//! each step in the plain way, without blocks.

use std::time::Instant;

use n64_rsp::{Bus, Rsp};

/// A console that does nothing.
struct Nothing;

impl Bus for Nothing {
    fn dma_time(&mut self, _: u64, _: u32, _: usize, _: bool) -> u32 {
        8
    }
    fn dma_read(&mut self, _: u64, _: u32, _: &mut [u8]) {}
    fn dma_write(&mut self, _: u64, _: u32, _: &[u8]) {}
    fn read_dpc(&mut self, _: u64, _: u8) -> u32 {
        0
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {}
    fn set_interrupt(&mut self, _: u64, _: bool) {}
}

fn immediate(op: u32, rt: u32, rs: u32, value: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | value as u32 & 0xffff
}
fn addiu(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x09, rt, rs, value)
}
fn andi(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x0c, rt, rs, value)
}
fn lw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x23, rt, rs, offset)
}
fn sw(rt: u32, offset: i32, rs: u32) -> u32 {
    immediate(0x2b, rt, rs, offset)
}
fn bne(rs: u32, rt: u32, offset: i32) -> u32 {
    immediate(0x05, rt, rs, offset)
}
fn lqv(vt: u32, offset: i32, rs: u32) -> u32 {
    0x32 << 26 | rs << 21 | vt << 16 | 4 << 11 | offset as u32 & 0x7f
}
fn sqv(vt: u32, offset: i32, rs: u32) -> u32 {
    0x3a << 26 | rs << 21 | vt << 16 | 4 << 11 | offset as u32 & 0x7f
}
fn vector(op: u32, vd: u32, vs: u32, vt: u32, element: u32) -> u32 {
    0x12 << 26 | 1 << 25 | element << 21 | vt << 16 | vs << 11 | vd << 6 | op
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let piece: u64 = arguments.next().and_then(|a| a.parse().ok()).unwrap_or(8);
    let millions: u64 = arguments.next().and_then(|a| a.parse().ok()).unwrap_or(200);
    let plain = arguments.next().is_some_and(|a| a == "plain");
    let program = [
        addiu(1, 0, 0),
        addiu(2, 0, 200),
        // The loop, at 8.
        lqv(1, 0, 1),
        lqv(2, 1, 1),
        vector(0x06, 3, 1, 2, 0),
        addiu(4, 4, 3),
        vector(0x0f, 3, 1, 2, 8),
        lw(5, 0x40, 1),
        vector(0x0e, 4, 2, 1, 0),
        addiu(5, 5, 1),
        vector(0x10, 5, 3, 4, 0),
        sw(5, 0x44, 1),
        vector(0x28, 6, 5, 1, 2),
        sqv(5, 2, 1),
        addiu(1, 1, 16),
        andi(1, 1, 0x3f0),
        addiu(2, 2, -1),
        bne(2, 0, -16),
        vector(0x07, 7, 6, 5, 3),
        // Again from the start.
        0x02 << 26,
        0,
    ];
    let mut rsp = Rsp::new();
    for (n, word) in program.iter().enumerate() {
        rsp.imem[4 * n..4 * n + 4].copy_from_slice(&word.to_be_bytes());
    }
    for (n, byte) in rsp.dmem.iter_mut().enumerate() {
        *byte = (n * 37 % 251) as u8;
    }
    rsp.forget_code();
    rsp.set_plain_steps(plain);
    let mut bus = Nothing;
    // Start it, as the processor does.
    rsp.write(0, 0x0404_0010, 1, &mut bus);
    let end = millions * 1_000_000;
    let started = Instant::now();
    let mut at = 0;
    let mut signals = 0u64;
    while at < end {
        at += piece;
        rsp.run_to(at, &mut bus);
        signals = signals.wrapping_add(rsp.next_signal().unwrap_or(0));
    }
    let seconds = started.elapsed().as_secs_f64();
    // A mark, a run of a piece without calls, and a rewind, a million times each.
    let times = 1_000_000;
    let started = Instant::now();
    for _ in 0..times {
        rsp.mark();
    }
    let mark = started.elapsed().as_secs_f64() * 1e9 / f64::from(times);
    let started = Instant::now();
    for _ in 0..times {
        rsp.mark();
        let at = rsp.clock + piece;
        rsp.run_to_call(at, &mut bus);
        rsp.rewind();
    }
    let lead = started.elapsed().as_secs_f64() * 1e9 / f64::from(times);
    println!("mark_ns {mark:.1} mark_run_rewind_ns {lead:.1}");
    println!(
        "plain {plain} piece {piece} cycles {} seconds {seconds:.3} ns_per_cycle {:.3} check {:x} {signals:x}",
        rsp.clock,
        seconds * 1e9 / rsp.clock as f64,
        rsp.scalar.r[4] ^ rsp.scalar.r[5] ^ u32::from(rsp.vector.r[7].0[3]),
    );
}
