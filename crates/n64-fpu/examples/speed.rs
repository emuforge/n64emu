//! Measures how long each operation takes, on operands as games could have them: normal numbers of similar
//! sizes, rounded to the nearest number.
//!
//! `cargo run --release --locked -p n64-fpu --example speed`

use n64_fpu::*;
use std::hint::black_box;
use std::time::Instant;

const COUNT: usize = 4096;
const ROUNDS: usize = 2000;

/// Prints the best of nine runs, in nanoseconds for each operation. Each one needs the flags of the one before
/// it, through its first operand. The mode is not written in between: reading all of it right after one
/// of its fields was written is slow, and would be most of what is measured.
fn time<T: Copy + std::ops::BitXor<Output = T> + From<u8>>(
    name: &str,
    values: &[(T, T)],
    run: impl Fn(T, T, Mode) -> u32,
) {
    let mut best = f64::MAX;
    for _ in 0..9 {
        let mode = black_box(Mode::default());
        let mut unimplemented = 0u8;
        let start = Instant::now();
        for _ in 0..ROUNDS {
            for &(a, b) in values {
                let flags = run(a ^ T::from(unimplemented), b, mode);
                unimplemented = (flags >> 5) as u8;
            }
        }
        black_box(unimplemented);
        let time = start.elapsed().as_secs_f64() * 1e9 / (COUNT * ROUNDS) as f64;
        best = best.min(time);
    }
    println!("{name:10} {best:6.2} ns");
}

fn main() {
    // A generator of numbers that look random (xorshift64).
    let mut state = 1u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut value = || {
        let exponent = (next() >> 32) % 20 + 1013;
        (next() & 0x800F_FFFF_FFFF_FFFF) | (exponent << 52)
    };
    let double: Vec<(u64, u64)> = (0..COUNT).map(|_| (value(), value())).collect();
    let to_single = |bits: u64| (f64::from_bits(bits) as f32).to_bits();
    let single: Vec<(u32, u32)> =
        double.iter().map(|&(a, b)| (to_single(a), to_single(b))).collect();
    let mix = |bits: u32, flags: Flags| {
        black_box(bits);
        u32::from(flags.0)
    };

    time("add.s", &single, |a, b, mode| {
        let outcome = add_s(a, b, mode);
        mix(outcome.bits, outcome.flags)
    });
    time("sub.s", &single, |a, b, mode| {
        let outcome = sub_s(a, b, mode);
        mix(outcome.bits, outcome.flags)
    });
    time("mul.s", &single, |a, b, mode| {
        let outcome = mul_s(a, b, mode);
        mix(outcome.bits, outcome.flags)
    });
    time("div.s", &single, |a, b, mode| {
        let outcome = div_s(a, b, mode);
        mix(outcome.bits, outcome.flags)
    });
    time("sqrt.s", &single, |a, _, mode| {
        let outcome = sqrt_s(a & 0x7FFF_FFFF, mode);
        mix(outcome.bits, outcome.flags)
    });
    time("c.lt.s", &single, |a, b, _| {
        let outcome = compare_s(a, b, 12);
        mix(u32::from(outcome.bits), outcome.flags)
    });
    time("cvt.w.s", &single, |a, _, mode| {
        let outcome = cvt_w_s(a, mode.rounding);
        mix(outcome.bits, outcome.flags)
    });
    time("cvt.s.w", &single, |a, _, mode| {
        let outcome = cvt_s_w(a, mode.rounding);
        mix(outcome.bits, outcome.flags)
    });
    time("cvt.d.s", &single, |a, _, _| {
        let outcome = cvt_d_s(a);
        mix(outcome.bits as u32, outcome.flags)
    });
    time("cvt.s.d", &double, |a, _, mode| {
        let outcome = cvt_s_d(a, mode);
        mix(outcome.bits, outcome.flags)
    });
    time("add.d", &double, |a, b, mode| {
        let outcome = add_d(a, b, mode);
        mix(outcome.bits as u32, outcome.flags)
    });
    time("mul.d", &double, |a, b, mode| {
        let outcome = mul_d(a, b, mode);
        mix(outcome.bits as u32, outcome.flags)
    });
    time("div.d", &double, |a, b, mode| {
        let outcome = div_d(a, b, mode);
        mix(outcome.bits as u32, outcome.flags)
    });
    time("sqrt.d", &double, |a, _, mode| {
        let outcome = sqrt_d(a & !(1 << 63), mode);
        mix(outcome.bits as u32, outcome.flags)
    });
}
