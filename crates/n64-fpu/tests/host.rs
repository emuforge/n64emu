//! The results against the host's own arithmetic, where that has the same rules: rounding to the nearest
//! number, with normal numbers as operands and a normal result. Where the host's result is not normal,
//! its size says what has to be raised.

mod common;

use common::{BINARY_D, BINARY_S, D, E, NONE, OI, Random, S, plain};
use n64_fpu::{Flags, Mode, Outcome, Rounding};

const NEAREST: Mode = Mode { rounding: Rounding::Nearest, flush: false, enabled: Flags(0) };

/// Checks a result in S. If `exact` is known, the inexact flag is checked too.
fn check_s(outcome: Outcome<u32>, host: f32, exact: Option<bool>, what: impl Fn() -> String) {
    if host.is_infinite() {
        assert_eq!(outcome, Outcome { bits: host.to_bits(), flags: OI }, "{}", what());
    } else if host.abs() < f32::MIN_POSITIVE && exact != Some(true) {
        assert_eq!(outcome.flags, E, "{}", what());
    } else if host.abs() > f32::MIN_POSITIVE {
        assert_eq!(outcome.bits, host.to_bits(), "{}", what());
        match exact {
            Some(true) => assert_eq!(outcome.flags, NONE, "{}", what()),
            Some(false) => assert_eq!(outcome.flags, Flags::INEXACT, "{}", what()),
            None => assert!(outcome.flags.0 <= 1, "{}", what()),
        }
    }
}

#[test]
fn single_results_are_the_hosts() {
    let mut random = Random(20);
    for _ in 0..1_000_000 {
        let (x, y) = random.pair(S);
        let (x, y) = (x as u32, y as u32);
        let (a, b) = (f32::from_bits(x), f32::from_bits(y));
        for (name, run) in BINARY_S {
            let host = match name {
                "add" => a + b,
                "sub" => a - b,
                "mul" => a * b,
                _ => a / b,
            };
            let exact = match name {
                // 24 and 24 bits fit into the 53 of a double, and so do the exponents.
                "mul" => Some(f64::from(a) * f64::from(b) == f64::from(host)),
                "div" if host.is_normal() => Some(f64::from(host) * f64::from(b) == f64::from(a)),
                "div" => Some(false),
                _ if host == 0.0 => continue, // It cancelled out, which another test has.
                _ => None,
            };
            let outcome = run(x, y, NEAREST);
            // The exact tiny products and quotients are left to software too.
            let exact = exact.filter(|_| host.is_normal());
            check_s(outcome, host, exact, || format!("{name} {a:e} {b:e}"));
        }
    }
}

#[test]
fn double_results_are_the_hosts() {
    let mut random = Random(21);
    for _ in 0..1_000_000 {
        let (x, y) = random.pair(D);
        let (a, b) = (f64::from_bits(x), f64::from_bits(y));
        for (name, run) in BINARY_D {
            let host = match name {
                "add" => a + b,
                "sub" => a - b,
                "mul" => a * b,
                _ => a / b,
            };
            let outcome = run(x, y, NEAREST);
            if host.is_infinite() {
                let bits = host.to_bits();
                assert_eq!(outcome, Outcome { bits, flags: OI }, "{name} {a:e} {b:e}");
            } else if host.abs() > f64::MIN_POSITIVE {
                assert_eq!(outcome.bits, host.to_bits(), "{name} {a:e} {b:e}");
                assert!(outcome.flags.0 <= 1, "{name} {a:e} {b:e}");
            } else if host.abs() < f64::MIN_POSITIVE && (host != 0.0 || a.abs() != b.abs()) {
                assert_eq!(outcome.flags, E, "{name} {a:e} {b:e}");
            }
        }
    }
}

#[test]
fn square_roots_are_the_hosts() {
    let check = |x: u32| {
        let a = f32::from_bits(x);
        let root = f64::from(a.sqrt());
        let exact = root * root == f64::from(a);
        let flags = if exact { NONE } else { Flags::INEXACT };
        let bits = a.sqrt().to_bits();
        assert_eq!(n64_fpu::sqrt_s(x, NEAREST), Outcome { bits, flags }, "{a:e}");
    };
    // The fractions are in the same order for each even and each odd exponent. So this is about one in 61 of all
    // fractions for both of them, and some of each of the other exponents.
    (0x3F80_0000..0x4080_0000).step_by(61).for_each(check);
    (0x0080_0000..0x7F80_0000).step_by(4093).for_each(check);
    let mut random = Random(22);
    for _ in 0..1_000_000 {
        let x = random.normal(D) & !D.sign();
        let outcome = n64_fpu::sqrt_d(x, NEAREST);
        assert_eq!(outcome.bits, f64::from_bits(x).sqrt().to_bits(), "{x:x}");
        assert!(outcome.flags.0 <= 1, "{x:x}");
    }
}

#[test]
fn conversions_between_the_formats_are_the_hosts() {
    for x in (0x0080_0000..0x7F80_0000u32).step_by(1021) {
        for x in [x, x | 0x8000_0000] {
            let bits = f64::from(f32::from_bits(x)).to_bits();
            assert_eq!(n64_fpu::cvt_d_s(x), Outcome { bits, flags: NONE });
            assert_eq!(n64_fpu::cvt_s_d(bits, NEAREST), Outcome { bits: x, flags: NONE });
        }
    }
    let mut random = Random(23);
    for _ in 0..1_000_000 {
        let exponent = random.below(290) as i32 - 155;
        let x = (random.normal(D) & !D.infinity()) | D.power(exponent);
        let a = f64::from_bits(x);
        let host = a as f32;
        let exact = host.is_normal().then(|| f64::from(host) == a);
        let outcome = n64_fpu::cvt_s_d(x, NEAREST);
        check_s(outcome, host, exact, || format!("cvt.s.d {a:e}"));
    }
}

/// Rounds in a mode, with the host's functions.
fn round(value: f64, rounding: Rounding) -> f64 {
    match rounding {
        Rounding::Nearest => value.round_ties_even(),
        Rounding::Zero => value.trunc(),
        Rounding::Up => value.ceil(),
        Rounding::Down => value.floor(),
    }
}

/// The integer for an exactly rounded value, if it is from `lowest` to below `end`.
fn integer(value: f64, rounding: Rounding, lowest: f64, end: f64) -> Outcome<u64> {
    let rounded = round(value, rounding);
    if rounded < lowest || rounded >= end {
        return n64_fpu::unimplemented(0);
    }
    let flags = if rounded == value { NONE } else { Flags::INEXACT };
    Outcome { bits: rounded as i64 as u64, flags }
}

#[test]
fn conversions_to_integers_are_the_hosts_in_each_mode() {
    let word = 2f64.powi(31);
    // An L result is less than 2^53 in size: -2^53 gives E (as measured on the owner's console)
    let long = 2f64.powi(53);
    let narrow =
        |outcome: Outcome<u64>| Outcome { bits: outcome.bits as u32, flags: outcome.flags };
    let check_s = |x: u32| {
        let value = f64::from(f32::from_bits(x));
        for rounding in common::ROUNDINGS {
            let expected = narrow(integer(value, rounding, -word, word));
            assert_eq!(n64_fpu::cvt_w_s(x, rounding), expected, "{value:e}");
            let expected = integer(value, rounding, 1.0 - long, long);
            assert_eq!(n64_fpu::cvt_l_s(x, rounding), expected, "{value:e}");
        }
    };
    for x in (0x0080_0000..0x7F80_0000).step_by(4093) {
        check_s(x);
        check_s(x | 0x8000_0000);
    }
    let mut random = Random(24);
    for _ in 0..500_000 {
        let exponent = random.below(70) as i32 - 5;
        check_s(((random.normal(S) & !S.infinity()) | S.power(exponent)) as u32);
        let x = (random.normal(D) & !D.infinity()) | D.power(exponent);
        let value = f64::from_bits(x);
        for rounding in common::ROUNDINGS {
            let expected = narrow(integer(value, rounding, -word, word));
            assert_eq!(n64_fpu::cvt_w_d(x, rounding), expected, "{value:e}");
            let expected = integer(value, rounding, 1.0 - long, long);
            assert_eq!(n64_fpu::cvt_l_d(x, rounding), expected, "{value:e}");
        }
    }
}

#[test]
fn conversions_from_integers_are_the_hosts() {
    let mut random = Random(25);
    for _ in 0..1_000_000 {
        let value = (random.next() as i64 >> 8) >> random.below(55);
        let mode = plain(Rounding::Nearest).rounding;
        let single = n64_fpu::cvt_s_l(value as u64, mode);
        assert_eq!(single.bits, (value as f32).to_bits(), "{value}");
        let exact = value as f32 as i64 == value;
        assert_eq!(single.flags == NONE, exact, "{value}");
        let double = n64_fpu::cvt_d_l(value as u64, mode);
        assert_eq!(double.bits, (value as f64).to_bits(), "{value}");
        let exact = value as f64 as i64 == value;
        assert_eq!(double.flags == NONE, exact, "{value}");
        let word = value as i32;
        let single = n64_fpu::cvt_s_w(word as u32, mode);
        assert_eq!(single.bits, (word as f32).to_bits(), "{word}");
        let double = n64_fpu::cvt_d_w(word as u32);
        let bits = f64::from(word).to_bits();
        assert_eq!(double, Outcome { bits, flags: NONE }, "{word}");
    }
}
