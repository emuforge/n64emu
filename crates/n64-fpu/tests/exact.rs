//! The results against exact arithmetic with whole numbers of any size.
//!
//! The check shares nothing with the crate, and does not compute a result at all. It only compares the exact one
//! (a quotient of whole numbers, or a square root) with numbers of the format, and searches for the two on either
//! side of it. Then it rounds, as the manual's tables say.

mod common;

use common::{BINARY_D, BINARY_S, D, E, NONE, OI, ROUNDINGS, Random, S, Shape, UI};
use n64_fpu::{Flags, Mode, Rounding};
use std::cmp::Ordering;

/// A whole number of any size, lowest digit first, and without zeros at the end.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Big(Vec<u64>);

impl Big {
    fn new(value: u64) -> Self {
        Self(vec![value]).trimmed()
    }

    fn trimmed(mut self) -> Self {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        self
    }

    fn shifted(&self, by: u32) -> Self {
        let mut digits = vec![0; by as usize / 64];
        let bits = by % 64;
        let mut carry = 0;
        for &digit in &self.0 {
            digits.push((digit << bits) | carry);
            carry = if bits == 0 { 0 } else { digit >> (64 - bits) };
        }
        digits.push(carry);
        Self(digits).trimmed()
    }

    fn times(&self, other: &Self) -> Self {
        let mut digits = vec![0u64; self.0.len() + other.0.len()];
        for (i, &a) in self.0.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &b) in other.0.iter().enumerate() {
                let sum = u128::from(a) * u128::from(b) + u128::from(digits[i + j]) + carry;
                digits[i + j] = sum as u64;
                carry = sum >> 64;
            }
            digits[i + other.0.len()] = carry as u64;
        }
        Self(digits).trimmed()
    }

    fn plus(&self, other: &Self) -> Self {
        let mut digits = Vec::new();
        let mut carry = 0u128;
        for i in 0..self.0.len().max(other.0.len()) + 1 {
            let digit = |big: &Self| u128::from(big.0.get(i).copied().unwrap_or(0));
            let sum = digit(self) + digit(other) + carry;
            digits.push(sum as u64);
            carry = sum >> 64;
        }
        Self(digits).trimmed()
    }

    /// `self - other`, which is not negative.
    fn minus(&self, other: &Self) -> Self {
        let mut borrow = false;
        let digits = (0..self.0.len())
            .map(|i| {
                let (digit, a) = self.0[i].overflowing_sub(other.0.get(i).copied().unwrap_or(0));
                let (digit, b) = digit.overflowing_sub(u64::from(borrow));
                borrow = a || b;
                digit
            })
            .collect();
        assert!(!borrow, "the result would be negative");
        Self(digits).trimmed()
    }

    fn compare(&self, other: &Self) -> Ordering {
        self.0.len().cmp(&other.0.len()).then_with(|| self.0.iter().rev().cmp(other.0.iter().rev()))
    }
}

/// `number * 2^exponent`, with its sign apart.
#[derive(Clone, Debug)]
struct Dyadic {
    negative: bool,
    number: Big,
    exponent: i32,
}

impl Dyadic {
    /// The value of a normal number's bits.
    fn from_bits(shape: Shape, bits: u64) -> Self {
        assert!(shape.is_normal(bits));
        let biased = ((bits & shape.infinity()) >> shape.fraction_bits) as i32;
        Self {
            negative: bits & shape.sign() != 0,
            number: Big::new((bits & shape.fraction()) | shape.min_normal()),
            exponent: biased - shape.bias() - shape.fraction_bits as i32,
        }
    }

    fn plus(&self, other: &Self) -> Self {
        let exponent = self.exponent.min(other.exponent);
        let a = self.number.shifted((self.exponent - exponent) as u32);
        let b = other.number.shifted((other.exponent - exponent) as u32);
        let (negative, number) = if self.negative == other.negative {
            (self.negative, a.plus(&b))
        } else if a.compare(&b) == Ordering::Less {
            (other.negative, b.minus(&a))
        } else {
            (self.negative, a.minus(&b))
        };
        Self { negative, number, exponent }
    }
}

/// An exact result that is not zero: `value / divisor`, or the square root of that.
struct Exact {
    value: Dyadic,
    divisor: Big,
    root: bool,
}

impl Exact {
    fn new(value: Dyadic) -> Self {
        Self { value, divisor: Big::new(1), root: false }
    }

    /// Compares its magnitude with `number * 2^exponent`.
    fn compare(&self, number: u64, exponent: i32) -> Ordering {
        let number = Big::new(number);
        let (number, exponent) =
            if self.root { (number.times(&number), 2 * exponent) } else { (number, exponent) };
        let number = number.times(&self.divisor);
        let lowest = exponent.min(self.value.exponent);
        let left = self.value.number.shifted((self.value.exponent - lowest) as u32);
        left.compare(&number.shifted((exponent - lowest) as u32))
    }

    /// The largest number of the format's precision, and of any exponent, that is not larger in
    /// magnitude: `number * 2^exponent`, with the number's highest bit at the place of the hidden one.
    fn floor(&self, shape: Shape) -> (u64, i32) {
        const LOWEST: i32 = -2300;
        const HIGHEST: i32 = 2300;
        // Numbers in order of size have keys in order.
        let number = |key: u128| {
            let hidden = u128::from(shape.min_normal());
            let exponent = LOWEST + (key / hidden) as i32 - shape.fraction_bits as i32;
            ((hidden + key % hidden) as u64, exponent)
        };
        let mut below = 0u128;
        let mut above = ((HIGHEST - LOWEST) as u128) << shape.fraction_bits;
        let compare = |key| {
            let (number, exponent) = number(key);
            self.compare(number, exponent)
        };
        assert_ne!(compare(below), Ordering::Less);
        assert_eq!(compare(above), Ordering::Less);
        while above - below > 1 {
            let middle = (above + below) / 2;
            if compare(middle) == Ordering::Less {
                above = middle;
            } else {
                below = middle;
            }
        }
        number(below)
    }
}

/// What happened in a run, to see that it had all of it.
#[derive(Default, Debug)]
struct Seen {
    exact: u32,
    ties: u32,
    other: u32,
    overflows: u32,
    tiny: u32,
    exact_and_tiny: u32,
    /// It is below the smallest normal number, and is that number after rounding.
    up_to_normal: u32,
}

/// Checks that `run` gives the rounded `exact` result in each mode.
fn check(
    shape: Shape,
    exact: &Exact,
    seen: &mut Seen,
    what: &dyn Fn() -> String,
    run: &dyn Fn(Mode) -> (u64, Flags),
) {
    let negative = exact.value.negative;
    let sign = if negative { shape.sign() } else { 0 };
    let (below, scale) = exact.floor(shape);
    let is_exact = exact.compare(below, scale) == Ordering::Equal;
    let against_middle = exact.compare(2 * below + 1, scale - 1);
    let emin = 1 - shape.bias();
    match (is_exact, against_middle) {
        (true, _) => seen.exact += 1,
        (_, Ordering::Equal) => seen.ties += 1,
        _ => seen.other += 1,
    }
    for rounding in ROUNDINGS {
        let away = match rounding {
            _ if is_exact => false,
            Rounding::Nearest => {
                against_middle == Ordering::Greater
                    || (against_middle == Ordering::Equal && below % 2 == 1)
            }
            Rounding::Zero => false,
            Rounding::Up => !negative,
            Rounding::Down => negative,
        };
        let mut number = below + u64::from(away);
        let mut exponent = scale + shape.fraction_bits as i32;
        if number == 2 * shape.min_normal() {
            number /= 2;
            exponent += 1;
        }
        let overflow = exponent > shape.bias();
        let tiny = exponent < emin;
        seen.overflows += u32::from(overflow);
        seen.tiny += u32::from(tiny);
        seen.exact_and_tiny += u32::from(tiny && is_exact);
        seen.up_to_normal += u32::from(scale + (shape.fraction_bits as i32) < emin && !tiny);

        for flush in [false, true] {
            for enabled in [0, 1, 2, 4, 8, 16, 28, 31].map(Flags) {
                let mode = Mode { rounding, flush, enabled };
                let (bits, flags) = run(mode);
                let expected = if overflow {
                    let infinite = match rounding {
                        Rounding::Nearest => true,
                        Rounding::Zero => false,
                        Rounding::Up => !negative,
                        Rounding::Down => negative,
                    };
                    (sign | (shape.infinity() - u64::from(!infinite)), OI)
                } else if tiny && flush && enabled.0 & 3 == 0 {
                    let normal = match rounding {
                        Rounding::Nearest | Rounding::Zero => false,
                        Rounding::Up => !negative,
                        Rounding::Down => negative,
                    };
                    (sign | if normal { shape.min_normal() } else { 0 }, UI)
                } else if tiny {
                    assert_eq!(flags, E, "{} in {mode:?}", what());
                    continue;
                } else {
                    (
                        sign | shape.power(exponent) | (number & shape.fraction()),
                        if is_exact { NONE } else { Flags::INEXACT },
                    )
                };
                assert_eq!(
                    (bits, flags),
                    expected,
                    "{} in {mode:?}: {bits:x} and not {:x}",
                    what(),
                    expected.0
                );
            }
        }
    }
}

/// The exact result of an operation on normal numbers. A zero has no sign yet.
fn binary(shape: Shape, name: &str, a: u64, b: u64) -> Option<Exact> {
    let (a, mut b) = (Dyadic::from_bits(shape, a), Dyadic::from_bits(shape, b));
    let negative = a.negative != b.negative;
    match name {
        "add" | "sub" => {
            b.negative ^= name == "sub";
            let sum = a.plus(&b);
            (!sum.number.0.is_empty()).then(|| Exact::new(sum))
        }
        "mul" => Some(Exact::new(Dyadic {
            negative,
            number: a.number.times(&b.number),
            exponent: a.exponent + b.exponent,
        })),
        "div" => Some(Exact {
            value: Dyadic { negative, number: a.number, exponent: a.exponent - b.exponent },
            divisor: b.number,
            root: false,
        }),
        _ => unreachable!(),
    }
}

/// Checks one operation on two normal numbers.
fn check_binary(
    shape: Shape,
    name: &str,
    (a, b): (u64, u64),
    seen: &mut Seen,
    run: &dyn Fn(u64, u64, Mode) -> (u64, Flags),
) {
    match binary(shape, name, a, b) {
        Some(exact) => {
            check(shape, &exact, seen, &|| format!("{name} {a:x} {b:x}"), &|mode| run(a, b, mode))
        }
        None => {
            for rounding in ROUNDINGS {
                let zero = if rounding == Rounding::Down { shape.sign() } else { 0 };
                assert_eq!(run(a, b, common::plain(rounding)), (zero, NONE), "{name} {a:x} {b:x}");
            }
        }
    }
}

/// Checks the four operations with two operands, and the square root, on edges and random numbers.
fn check_arithmetic(
    shape: Shape,
    seed: u64,
    count: u32,
    operations: &[(&str, &dyn Fn(u64, u64, Mode) -> (u64, Flags))],
    sqrt: &dyn Fn(u64, Mode) -> (u64, Flags),
) {
    let mut random = Random(seed);
    let edges: Vec<u64> = shape.edges().into_iter().filter(|&bits| shape.is_normal(bits)).collect();
    for (name, run) in operations {
        let mut seen = Seen::default();
        for &a in edges.iter().filter(|&&a| a & shape.sign() == 0).step_by(3) {
            for &b in &edges {
                check_binary(shape, name, (a, b), &mut seen, run);
            }
        }
        for _ in 0..count {
            check_binary(shape, name, random.pair(shape), &mut seen, run);
        }
        for _ in 0..count / 10 {
            check_binary(shape, name, random.pair_below_normal(shape), &mut seen, run);
        }
        println!("{name} in {shape:?}: {seen:?}");
        assert!(seen.exact > 100 && seen.other > 1000 && seen.tiny > 100, "{seen:?}");
        assert!(seen.overflows > 100 && seen.exact_and_tiny > 10, "{seen:?}");
        // A quotient is never right in the middle of two numbers with the precision of its operands.
        assert_eq!(seen.ties > 100, *name != "div", "{seen:?}");
        // Normal numbers are multiples of the smallest denormal one. So is a sum of them, and one that is
        // below the smallest normal number is exact. And a quotient below 1 is at most
        // the number before 1. So only a product can round up to that one.
        assert_eq!(seen.up_to_normal > 10, *name == "mul", "{seen:?}");
        let sum = matches!(*name, "add" | "sub");
        assert!(!sum || seen.tiny == seen.exact_and_tiny, "{seen:?}");
    }
    let mut seen = Seen::default();
    let positive = edges.iter().copied().chain((0..count).map(|_| random.normal(shape)));
    for a in positive.map(|a| a & !shape.sign()) {
        let exact = Exact { root: true, ..Exact::new(Dyadic::from_bits(shape, a)) };
        check(shape, &exact, &mut seen, &|| format!("sqrt {a:x}"), &|mode| sqrt(a, mode));
    }
    println!("sqrt in {shape:?}: {seen:?}");
    assert!(seen.exact > 10 && seen.other > 1000, "{seen:?}");
}

fn check_single(seed: u64, count: u32) {
    let functions = BINARY_S.map(|(name, function)| {
        let run = move |a: u64, b: u64, mode: Mode| {
            let outcome = function(a as u32, b as u32, mode);
            (u64::from(outcome.bits), outcome.flags)
        };
        (name, run)
    });
    let operations: Vec<(&str, &dyn Fn(u64, u64, Mode) -> (u64, Flags))> = functions
        .iter()
        .map(|(name, run)| (*name, run as &dyn Fn(u64, u64, Mode) -> (u64, Flags)))
        .collect();
    check_arithmetic(S, seed, count, &operations, &|a, mode| {
        let outcome = n64_fpu::sqrt_s(a as u32, mode);
        (u64::from(outcome.bits), outcome.flags)
    });
}

fn check_double(seed: u64, count: u32) {
    let functions = BINARY_D.map(|(name, function)| {
        let run = move |a: u64, b: u64, mode: Mode| {
            let outcome = function(a, b, mode);
            (outcome.bits, outcome.flags)
        };
        (name, run)
    });
    let operations: Vec<(&str, &dyn Fn(u64, u64, Mode) -> (u64, Flags))> = functions
        .iter()
        .map(|(name, run)| (*name, run as &dyn Fn(u64, u64, Mode) -> (u64, Flags)))
        .collect();
    check_arithmetic(D, seed, count, &operations, &|a, mode| {
        let outcome = n64_fpu::sqrt_d(a, mode);
        (outcome.bits, outcome.flags)
    });
}

fn check_to_single(seed: u64, count: u32) {
    let mut random = Random(seed);
    let mut seen = Seen::default();
    let edges = D.edges().into_iter().filter(|&bits| D.is_normal(bits));
    // These have exponents around those of S.
    let random = (0..count).map(|_| {
        let exponent = random.below(290) as i32 - 155;
        (random.normal(D) & !D.infinity()) | D.power(exponent)
    });
    for a in edges.chain(random) {
        check(
            S,
            &Exact::new(Dyadic::from_bits(D, a)),
            &mut seen,
            &|| format!("cvt.s.d {a:x}"),
            &|mode| {
                let outcome = n64_fpu::cvt_s_d(a, mode);
                (u64::from(outcome.bits), outcome.flags)
            },
        );
    }
    println!("cvt.s.d: {seen:?}");
    assert!(seen.ties > 10 && seen.overflows > 10 && seen.up_to_normal > 10, "{seen:?}");
    assert!(seen.exact_and_tiny > 10, "{seen:?}");
}

fn check_from_long(seed: u64, count: u32) {
    let mut random = Random(seed);
    let mut seen = Seen::default();
    for i in 0..count {
        let mut value = (random.next() as i64 >> 8) >> random.below(55);
        if i % 2 == 0 {
            // One with few bits set, which can be a tie.
            value = (value >> 28) << random.below(27);
        }
        if value == 0 {
            continue;
        }
        let exact = Exact::new(Dyadic {
            negative: value < 0,
            number: Big::new(value.unsigned_abs()),
            exponent: 0,
        });
        let what = || format!("from the integer {value:x}");
        check(S, &exact, &mut seen, &what, &|mode| {
            let outcome = n64_fpu::cvt_s_l(value as u64, mode.rounding);
            (u64::from(outcome.bits), outcome.flags)
        });
        check(D, &exact, &mut seen, &what, &|mode| {
            let outcome = n64_fpu::cvt_d_l(value as u64, mode.rounding);
            (outcome.bits, outcome.flags)
        });
        if i32::try_from(value).is_ok() {
            check(S, &exact, &mut seen, &what, &|mode| {
                let outcome = n64_fpu::cvt_s_w(value as u32, mode.rounding);
                (u64::from(outcome.bits), outcome.flags)
            });
            check(D, &exact, &mut seen, &what, &|_| {
                let outcome = n64_fpu::cvt_d_w(value as u32);
                (outcome.bits, outcome.flags)
            });
        }
    }
    println!("from integers: {seen:?}");
    assert!(seen.ties > 10 && seen.other > 100 && seen.exact > 100, "{seen:?}");
}

#[test]
fn single_arithmetic_is_the_exact_result_rounded_once() {
    check_single(1, 40_000);
}

#[test]
fn double_arithmetic_is_the_exact_result_rounded_once() {
    check_double(2, 40_000);
}

#[test]
fn a_double_becomes_a_single_by_rounding_its_exact_value_once() {
    check_to_single(3, 40_000);
}

#[test]
fn an_integer_becomes_the_number_that_its_exact_value_rounds_to() {
    check_from_long(4, 40_000);
}

#[test]
#[ignore = "the four tests above with other and many more numbers, which takes minutes in a release build"]
fn all_of_this_is_so_for_many_more_numbers() {
    std::thread::scope(|scope| {
        scope.spawn(|| check_single(5, 500_000));
        scope.spawn(|| check_double(6, 250_000));
        scope.spawn(|| check_double(7, 250_000));
        scope.spawn(|| check_to_single(8, 2_000_000));
        scope.spawn(|| check_from_long(9, 1_000_000));
    });
}
