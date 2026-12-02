//! What NEC's VR4300 manual (U10504EJ7V0UM00) says, worked out by hand. What it leaves open is in
//! `docs/hw/fpu.md`, and the tests of a guess say so.

mod common;

use common::{
    BINARY_D, BINARY_S, Binary, D, E, NONE, OI, ROUNDINGS, Random, S, UI, Unary, flushing, plain,
};
use n64_fpu::*;

const V: Flags = Flags::INVALID;
const Z: Flags = Flags::DIVISION;
const I: Flags = Flags::INEXACT;

const NAN_S: u32 = 0x7FBF_FFFF;
const NAN_D: u64 = 0x7FF7_FFFF_FFFF_FFFF;
const QUIET_S: u32 = 0x7F80_0001;
const QUIET_D: u64 = 0x7FF0_0000_0000_0001;
const SIGNALING_S: u32 = 0x7FC0_0000;
const SIGNALING_D: u64 = 0x7FF8_0000_0000_0000;
const INF_S: u32 = 0x7F80_0000;
const INF_D: u64 = 0x7FF0_0000_0000_0000;
const MAX_S: u32 = 0x7F7F_FFFF;
const MAX_D: u64 = 0x7FEF_FFFF_FFFF_FFFF;
const MIN_S: u32 = 0x0080_0000;
const MIN_D: u64 = 0x0010_0000_0000_0000;
const DENORMAL_S: u32 = 0x007F_FFFF;
const DENORMAL_D: u64 = 1;
const MINUS_S: u32 = 0x8000_0000;
const MINUS_D: u64 = 0x8000_0000_0000_0000;
const ONE_S: u32 = 0x3F80_0000;
const ONE_D: u64 = 0x3FF0_0000_0000_0000;

const NEAREST: Mode = Mode { rounding: Rounding::Nearest, flush: false, enabled: Flags(0) };

fn out<T>(bits: T, flags: Flags) -> Outcome<T> {
    Outcome { bits, flags }
}

/// All operations with one operand that are arithmetic, in S.
const UNARY_S: [(&str, Unary<u32>); 3] =
    [("sqrt", sqrt_s), ("abs", |fs, _| abs_s(fs)), ("neg", |fs, _| neg_s(fs))];

/// All operations with one operand that are arithmetic, in D.
const UNARY_D: [(&str, Unary<u64>); 3] =
    [("sqrt", sqrt_d), ("abs", |fs, _| abs_d(fs)), ("neg", |fs, _| neg_d(fs))];

/// Each rounding mode, with and without FS, and with nothing, each one and all of the exceptions enabled.
fn modes() -> impl Iterator<Item = Mode> {
    ROUNDINGS.into_iter().flat_map(|rounding| {
        [false, true].into_iter().flat_map(move |flush| {
            [0, 1, 2, 4, 8, 16, 31].into_iter().map(move |enabled| Mode {
                rounding,
                flush,
                enabled: Flags(enabled),
            })
        })
    })
}

/// 7.2.4, table 7-3.
#[test]
fn the_rm_field_chooses_the_rounding_mode() {
    assert_eq!([0, 1, 2, 3].map(Rounding::from_rm), ROUNDINGS);
    assert_eq!(Rounding::from_rm(0xFFFF_FFFC), Rounding::Nearest);
}

/// 7.2.4, "Enable Bits".
#[test]
fn what_is_enabled_traps_and_an_unimplemented_operation_always_does() {
    let both = out((), Flags::OVERFLOW | Flags::INEXACT);
    assert!(!both.traps(NONE));
    assert!(!both.traps(Flags::UNDERFLOW | Flags::INVALID | Flags::DIVISION));
    assert!(both.traps(Flags::OVERFLOW));
    assert!(both.traps(Flags::INEXACT));
    assert!(unimplemented(()).traps(NONE));
    assert!(!out((), NONE).traps(Flags(31)));
}

/// 7.3: "v is a signaling NaN if the most-significant bit of f is set". Table 8-2: a signalling NaN is
/// invalid, and a quiet one is left to software.
#[test]
fn a_nan_with_the_top_bit_of_its_fraction_is_invalid_and_any_other_is_left_to_software() {
    for sign in [0, MINUS_S] {
        for nan in [SIGNALING_S, 0x7FC0_0001, 0x7FFF_FFFF].map(|nan| nan | sign) {
            for (name, run) in BINARY_S {
                for other in [0, ONE_S, MAX_S, INF_S, nan, INF_S | MINUS_S] {
                    assert_eq!(run(nan, other, NEAREST), out(NAN_S, V), "{name}");
                    assert_eq!(run(other, nan, NEAREST), out(NAN_S, V), "{name}");
                }
            }
            for (name, run) in UNARY_S {
                assert_eq!(run(nan, NEAREST), out(NAN_S, V), "{name}");
            }
        }
        for nan in [QUIET_S, 0x7FBF_FFFF].map(|nan| nan | sign) {
            for (name, run) in BINARY_S {
                assert_eq!(run(nan, ONE_S, NEAREST).flags, E, "{name}");
                assert_eq!(run(ONE_S, nan, NEAREST).flags, E, "{name}");
            }
            for (name, run) in UNARY_S {
                assert_eq!(run(nan, NEAREST).flags, E, "{name}");
            }
        }
    }
    for sign in [0, MINUS_D] {
        for nan in [SIGNALING_D, 0x7FFF_FFFF_FFFF_FFFF].map(|nan| nan | sign) {
            for (name, run) in BINARY_D {
                for other in [0, ONE_D, MAX_D, INF_D, nan, INF_D | MINUS_D] {
                    assert_eq!(run(nan, other, NEAREST), out(NAN_D, V), "{name}");
                    assert_eq!(run(other, nan, NEAREST), out(NAN_D, V), "{name}");
                }
            }
            for (name, run) in UNARY_D {
                assert_eq!(run(nan, NEAREST), out(NAN_D, V), "{name}");
            }
        }
        for nan in [QUIET_D, 0x7FF7_FFFF_FFFF_FFFF].map(|nan| nan | sign) {
            for (name, run) in BINARY_D {
                assert_eq!(run(nan, ONE_D, NEAREST).flags, E, "{name}");
                assert_eq!(run(ONE_D, nan, NEAREST).flags, E, "{name}");
            }
            for (name, run) in UNARY_D {
                assert_eq!(run(nan, NEAREST).flags, E, "{name}");
            }
        }
    }
}

/// A guess: no page says so directly. It follows from B.1.5.
#[test]
fn what_is_left_to_software_comes_before_what_is_invalid_or_a_division_by_zero() {
    for (name, run) in BINARY_S {
        for left in [QUIET_S, DENORMAL_S, 1, DENORMAL_S | MINUS_S] {
            for other in [SIGNALING_S, INF_S, INF_S | MINUS_S, 0, MINUS_S, QUIET_S, 1] {
                assert_eq!(run(left, other, NEAREST).flags, E, "{name}");
                assert_eq!(run(other, left, NEAREST).flags, E, "{name}");
            }
        }
    }
    for (name, run) in BINARY_D {
        for left in [QUIET_D, DENORMAL_D, DENORMAL_D | MINUS_D] {
            for other in [SIGNALING_D, INF_D, INF_D | MINUS_D, 0, MINUS_D, QUIET_D, 1] {
                assert_eq!(run(left, other, NEAREST).flags, E, "{name}");
                assert_eq!(run(other, left, NEAREST).flags, E, "{name}");
            }
        }
    }
    assert_eq!(sqrt_s(DENORMAL_S | MINUS_S, NEAREST).flags, E);
    assert_eq!(sqrt_d(DENORMAL_D | MINUS_D, NEAREST).flags, E);
}

/// 8.2.7 and table 8-2. FS is about results: 7.2.4 speaks of "the result of the denormalized number".
#[test]
fn a_denormal_operand_is_left_to_software_in_each_mode() {
    for mode in modes() {
        for (name, run) in BINARY_S {
            for denormal in [1, 0x0040_0000, DENORMAL_S, MINUS_S | 1] {
                assert_eq!(run(denormal, ONE_S, mode).flags, E, "{name}");
                assert_eq!(run(ONE_S, denormal, mode).flags, E, "{name}");
            }
        }
        for (name, run) in BINARY_D {
            assert_eq!(run(DENORMAL_D, ONE_D, mode).flags, E, "{name}");
            assert_eq!(run(ONE_D, DENORMAL_D, mode).flags, E, "{name}");
        }
        for (name, run) in UNARY_S {
            assert_eq!(run(DENORMAL_S, mode).flags, E, "{name}");
        }
        for (name, run) in UNARY_D {
            assert_eq!(run(DENORMAL_D, mode).flags, E, "{name}");
        }
        assert_eq!(cvt_s_d(DENORMAL_D, mode).flags, E);
        for denormal in [DENORMAL_D, DENORMAL_D | MINUS_D] {
            assert_eq!(cvt_w_d(denormal, mode.rounding).flags, E);
            assert_eq!(cvt_l_d(denormal, mode.rounding).flags, E);
        }
        for denormal in [DENORMAL_S, DENORMAL_S | MINUS_S] {
            assert_eq!(cvt_w_s(denormal, mode.rounding).flags, E);
            assert_eq!(cvt_l_s(denormal, mode.rounding).flags, E);
        }
    }
    assert_eq!(cvt_d_s(DENORMAL_S).flags, E);
}

/// 8.2.3. Which NaN it is, is a guess: table 8-1 only says "a Quiet Not a Number".
#[test]
fn each_operation_that_has_no_result_gives_the_default_nan_and_is_invalid() {
    let minus = INF_S | MINUS_S;
    for mode in modes() {
        for (name, run, a, b) in [
            ("add", add_s as Binary<u32>, INF_S, minus),
            ("add", add_s, minus, INF_S),
            ("sub", sub_s, INF_S, INF_S),
            ("sub", sub_s, minus, minus),
            ("mul", mul_s, 0, INF_S),
            ("mul", mul_s, minus, 0),
            ("mul", mul_s, INF_S, MINUS_S),
            ("div", div_s, 0, 0),
            ("div", div_s, MINUS_S, 0),
            ("div", div_s, INF_S, minus),
        ] {
            assert_eq!(run(a, b, mode), out(NAN_S, V), "{name} {a:x} {b:x}");
        }
        for value in [ONE_S | MINUS_S, minus, MIN_S | MINUS_S] {
            assert_eq!(sqrt_s(value, mode), out(NAN_S, V));
        }
        let minus = INF_D | MINUS_D;
        assert_eq!(add_d(INF_D, minus, mode), out(NAN_D, V));
        assert_eq!(sub_d(INF_D, INF_D, mode), out(NAN_D, V));
        assert_eq!(mul_d(MINUS_D, INF_D, mode), out(NAN_D, V));
        assert_eq!(div_d(0, MINUS_D, mode), out(NAN_D, V));
        assert_eq!(div_d(minus, INF_D, mode), out(NAN_D, V));
        assert_eq!(sqrt_d(minus, mode), out(NAN_D, V));
        assert_eq!(sqrt_d(ONE_D | MINUS_D, mode), out(NAN_D, V));
    }
    // It is a quiet NaN, so using it is left to software.
    assert_eq!(add_s(NAN_S, ONE_S, NEAREST).flags, E);
    assert_eq!(add_d(NAN_D, ONE_D, NEAREST).flags, E);
}

/// 8.2.4 and table 8-1.
#[test]
fn only_a_finite_number_that_is_not_zero_raises_a_division_by_zero() {
    for mode in modes() {
        assert_eq!(div_s(ONE_S, 0, mode), out(INF_S, Z));
        assert_eq!(div_s(ONE_S, MINUS_S, mode), out(INF_S | MINUS_S, Z));
        assert_eq!(div_s(ONE_S | MINUS_S, 0, mode), out(INF_S | MINUS_S, Z));
        assert_eq!(div_s(MAX_S | MINUS_S, MINUS_S, mode), out(INF_S, Z));
        assert_eq!(div_s(INF_S, 0, mode), out(INF_S, NONE));
        assert_eq!(div_s(INF_S, MINUS_S, mode), out(INF_S | MINUS_S, NONE));
        assert_eq!(div_d(MIN_D, MINUS_D, mode), out(INF_D | MINUS_D, Z));
        assert_eq!(div_d(INF_D, 0, mode), out(INF_D, NONE));
    }
}

/// IEEE 754.
#[test]
fn infinities_and_zeros_give_exact_results() {
    let minus = INF_S | MINUS_S;
    let minus_one = ONE_S | MINUS_S;
    for mode in modes() {
        for (name, run, a, b, result) in [
            ("add", add_s as Binary<u32>, INF_S, minus_one, INF_S),
            ("add", add_s, ONE_S, minus, minus),
            ("add", add_s, INF_S, INF_S, INF_S),
            ("add", add_s, 0, minus_one, minus_one),
            ("add", add_s, MAX_S, MINUS_S, MAX_S),
            ("add", add_s, MINUS_S, MINUS_S, MINUS_S),
            ("sub", sub_s, INF_S, minus, INF_S),
            ("sub", sub_s, ONE_S, INF_S, minus),
            ("sub", sub_s, 0, ONE_S, minus_one),
            ("sub", sub_s, MINUS_S, 0, MINUS_S),
            ("sub", sub_s, 0, MINUS_S, 0),
            ("mul", mul_s, INF_S, minus_one, minus),
            ("mul", mul_s, minus, minus, INF_S),
            ("mul", mul_s, 0, minus_one, MINUS_S),
            ("mul", mul_s, MINUS_S, MINUS_S, 0),
            ("div", div_s, INF_S, minus_one, minus),
            ("div", div_s, minus_one, INF_S, MINUS_S),
            ("div", div_s, 0, minus, MINUS_S),
            ("div", div_s, MINUS_S, minus_one, 0),
        ] {
            assert_eq!(run(a, b, mode), out(result, NONE), "{name} {a:x} {b:x}");
        }
        assert_eq!(sqrt_s(INF_S, mode), out(INF_S, NONE));
        assert_eq!(sqrt_s(0, mode), out(0, NONE));
        assert_eq!(sqrt_d(INF_D, mode), out(INF_D, NONE));
    }
}

/// The page of SQRT.fmt.
#[test]
fn the_square_root_of_minus_zero_is_minus_zero() {
    for mode in modes() {
        assert_eq!(sqrt_s(MINUS_S, mode), out(MINUS_S, NONE));
        assert_eq!(sqrt_d(MINUS_D, mode), out(MINUS_D, NONE));
    }
}

/// IEEE 754.
#[test]
fn what_cancels_out_is_minus_zero_only_when_rounding_down() {
    for rounding in ROUNDINGS {
        let mode = plain(rounding);
        let down = rounding == Rounding::Down;
        let (zero_s, zero_d) = if down { (MINUS_S, MINUS_D) } else { (0, 0) };
        assert_eq!(sub_s(ONE_S, ONE_S, mode), out(zero_s, NONE));
        assert_eq!(add_s(MAX_S | MINUS_S, MAX_S, mode), out(zero_s, NONE));
        assert_eq!(add_s(0, MINUS_S, mode), out(zero_s, NONE));
        assert_eq!(sub_s(MINUS_S, MINUS_S, mode), out(zero_s, NONE));
        assert_eq!(sub_d(MIN_D, MIN_D, mode), out(zero_d, NONE));
        assert_eq!(add_d(MINUS_D, 0, mode), out(zero_d, NONE));
    }
}

/// Table 8-1, and note 1 of table 8-2: both are raised, also when the overflow exception is enabled.
#[test]
fn an_overflow_gives_infinity_or_the_largest_number_and_is_always_inexact_too() {
    for mode in modes() {
        let (positive, negative) = match mode.rounding {
            Rounding::Nearest => (true, true),
            Rounding::Zero => (false, false),
            Rounding::Up => (true, false),
            Rounding::Down => (false, true),
        };
        let s = |infinite| if infinite { INF_S } else { MAX_S };
        let d = |infinite| if infinite { INF_D } else { MAX_D };
        let result = out(s(positive), OI);
        assert_eq!(add_s(MAX_S, MAX_S, mode), result);
        assert_eq!(mul_s(MAX_S, MAX_S, mode), result);
        assert_eq!(div_s(MAX_S, MIN_S, mode), result);
        assert_eq!(cvt_s_d(MAX_D, mode), result);
        let result = out(s(negative) | MINUS_S, OI);
        assert_eq!(sub_s(MAX_S | MINUS_S, MAX_S, mode), result);
        assert_eq!(cvt_s_d(MAX_D | MINUS_D, mode), result);
        assert_eq!(mul_d(MAX_D, MAX_D, mode), out(d(positive), OI));
        let result = out(d(negative) | MINUS_D, OI);
        assert_eq!(div_d(MAX_D | MINUS_D, MIN_D, mode), result);
    }
}

/// 8.2.5: what counts is the rounded result.
#[test]
fn a_result_that_rounds_to_the_largest_number_is_no_overflow() {
    // The largest number (2^128 - 2^104) plus 2^102, and plus 2^103, which is right in the middle.
    let below = 0x47EF_FFFF_E800_0000;
    let middle = 0x47EF_FFFF_F000_0000;
    for (rounding, below_result, middle_result) in [
        (Rounding::Nearest, out(MAX_S, I), out(INF_S, OI)),
        (Rounding::Zero, out(MAX_S, I), out(MAX_S, I)),
        (Rounding::Up, out(INF_S, OI), out(INF_S, OI)),
        (Rounding::Down, out(MAX_S, I), out(MAX_S, I)),
    ] {
        assert_eq!(cvt_s_d(below, plain(rounding)), below_result);
        assert_eq!(cvt_s_d(middle, plain(rounding)), middle_result);
    }
}

/// Table 7-2, and the two notes on the causes: 7.2.4 and note 2 of table 8-2.
#[test]
fn with_fs_a_denormal_result_becomes_zero_or_the_smallest_normal_number() {
    let half_s = 0x3F00_0000;
    let half_d = 0x3FE0_0000_0000_0000;
    for (rounding, positive, negative) in [
        (Rounding::Nearest, false, false),
        (Rounding::Zero, false, false),
        (Rounding::Up, true, false),
        (Rounding::Down, false, true),
    ] {
        let mode = flushing(rounding);
        // All but the last two of these are results that a denormal number could hold exactly.
        let result = out(if positive { MIN_S } else { 0 }, UI);
        assert_eq!(mul_s(MIN_S, half_s, mode), result);
        assert_eq!(sub_s(MIN_S | 1, MIN_S, mode), result);
        assert_eq!(div_s(MIN_S, 0x4000_0000, mode), result);
        assert_eq!(cvt_s_d(0x3800_0000_0000_0000, mode), result); // 2^-127
        assert_eq!(cvt_s_d(MIN_D, mode), result);
        assert_eq!(mul_s(MIN_S, MIN_S, mode), result);
        let result = out(MINUS_S | if negative { MIN_S } else { 0 }, UI);
        assert_eq!(mul_s(MIN_S | MINUS_S, half_s, mode), result);
        assert_eq!(sub_s(MIN_S, MIN_S | 1, mode), result);
        assert_eq!(cvt_s_d(MIN_D | MINUS_D, mode), result);
        let result = out(if positive { MIN_D } else { 0 }, UI);
        assert_eq!(mul_d(MIN_D, half_d, mode), result);
        assert_eq!(sub_d(MIN_D | 1, MIN_D, mode), result);
        let result = out(MINUS_D | if negative { MIN_D } else { 0 }, UI);
        assert_eq!(mul_d(MIN_D, MIN_D | MINUS_D, mode), result);
    }
}

/// 8.2.6, 8.2.7 and note 2 of table 8-2.
#[test]
fn a_denormal_result_is_left_to_software_without_fs_or_with_its_exceptions_enabled() {
    for mode in modes() {
        let flushed = mode.flush && !mode.enabled.intersects(Flags::UNDERFLOW | Flags::INEXACT);
        let flags = if flushed { UI } else { E };
        assert_eq!(mul_s(MIN_S, MIN_S, mode).flags, flags);
        assert_eq!(sub_s(MIN_S | 1, MIN_S, mode).flags, flags);
        assert_eq!(div_d(MIN_D, MAX_D, mode).flags, flags);
        assert_eq!(sub_d(MIN_D | 1, MIN_D, mode).flags, flags);
        assert_eq!(cvt_s_d(MIN_D, mode).flags, flags);
    }
}

/// 8.2.6: "The MIPS architecture detects an underflow after rounding."
#[test]
fn a_result_that_rounds_up_to_the_smallest_normal_number_is_no_underflow() {
    // 2^-126 less a quarter of the distance to the number before it, with the precision of S.
    let quarter = 0x380F_FFFF_F800_0000;
    // 2^-126 less half of it, and less all of it. The last one is exact with the precision of S.
    let half = 0x380F_FFFF_F000_0000;
    let whole = 0x380F_FFFF_E000_0000;
    let normal = out(MIN_S, I);
    for (rounding, value, result) in [
        (Rounding::Nearest, quarter, normal),
        (Rounding::Zero, quarter, out(0, UI)),
        (Rounding::Up, quarter, normal),
        (Rounding::Down, quarter, out(0, UI)),
        (Rounding::Nearest, half, normal),
        (Rounding::Zero, half, out(0, UI)),
        (Rounding::Up, half, normal),
        (Rounding::Down, half, out(0, UI)),
        (Rounding::Nearest, whole, out(0, UI)),
        (Rounding::Zero, whole, out(0, UI)),
        (Rounding::Up, whole, out(MIN_S, UI)),
        (Rounding::Down, whole, out(0, UI)),
    ] {
        let flushed = cvt_s_d(value, flushing(rounding));
        assert_eq!(flushed, result, "{rounding:?} {value:x}");
        let kept = cvt_s_d(value, plain(rounding));
        if result == normal {
            assert_eq!(kept, normal, "{rounding:?} {value:x}");
        } else {
            assert_eq!(kept.flags, E, "{rounding:?} {value:x}");
        }
    }
}

/// Table 7-3.
#[test]
fn a_tie_goes_to_the_even_number_and_the_other_modes_go_their_way() {
    // 1 and 1 + 2^-23, each with 2^-24 added.
    let half = 0x3380_0000;
    let next = ONE_S + 1;
    for (rounding, even, odd) in [
        (Rounding::Nearest, ONE_S, ONE_S + 2),
        (Rounding::Zero, ONE_S, next),
        (Rounding::Up, next, ONE_S + 2),
        (Rounding::Down, ONE_S, next),
    ] {
        let mode = plain(rounding);
        assert_eq!(add_s(ONE_S, half, mode), out(even, I));
        assert_eq!(add_s(next, half, mode), out(odd, I));
    }
    for (rounding, even) in [
        (Rounding::Nearest, ONE_S),
        (Rounding::Zero, ONE_S),
        (Rounding::Up, ONE_S),
        (Rounding::Down, next),
    ] {
        let sum = sub_s(MINUS_S | ONE_S, half, plain(rounding));
        assert_eq!(sum, out(MINUS_S | even, I));
    }
}

/// The pages of ABS.fmt and NEG.fmt.
#[test]
fn abs_and_neg_only_change_the_sign() {
    for value in [0, MIN_S, ONE_S, MAX_S, INF_S] {
        for value in [value, value | MINUS_S] {
            assert_eq!(abs_s(value), out(value & !MINUS_S, NONE));
            assert_eq!(neg_s(value), out(value ^ MINUS_S, NONE));
        }
    }
    for value in [0, MIN_D, ONE_D, MAX_D, INF_D] {
        for value in [value, value | MINUS_D] {
            assert_eq!(abs_d(value), out(value & !MINUS_D, NONE));
            assert_eq!(neg_d(value), out(value ^ MINUS_D, NONE));
        }
    }
}

/// Table 17-2: greater, less, equal and unordered, and whether that last one is invalid.
const CONDITIONS: [(&str, [bool; 4], bool); 16] = {
    const T: bool = true;
    const F: bool = false;
    [
        ("F", [F, F, F, F], false),
        ("UN", [F, F, F, T], false),
        ("EQ", [F, F, T, F], false),
        ("UEQ", [F, F, T, T], false),
        ("OLT", [F, T, F, F], false),
        ("ULT", [F, T, F, T], false),
        ("OLE", [F, T, T, F], false),
        ("ULE", [F, T, T, T], false),
        ("SF", [F, F, F, F], true),
        ("NGLE", [F, F, F, T], true),
        ("SEQ", [F, F, T, F], true),
        ("NGL", [F, F, T, T], true),
        ("LT", [F, T, F, F], true),
        ("NGE", [F, T, F, T], true),
        ("LE", [F, T, T, F], true),
        ("NGT", [F, T, T, T], true),
    ]
};

#[test]
fn each_condition_is_true_for_what_its_row_says() {
    for (condition, (name, [greater, less, equal, unordered], invalid)) in (0..).zip(CONDITIONS) {
        // In order. Denormal numbers are compared like any other (8.2.7).
        let s = [
            INF_S | MINUS_S,
            MAX_S | MINUS_S,
            ONE_S | MINUS_S,
            MIN_S | MINUS_S,
            DENORMAL_S | MINUS_S,
            1 | MINUS_S,
            0,
            1,
            DENORMAL_S,
            MIN_S,
            ONE_S,
            MAX_S,
            INF_S,
        ];
        let d = [
            INF_D | MINUS_D,
            MAX_D | MINUS_D,
            ONE_D | MINUS_D,
            MIN_D | MINUS_D,
            DENORMAL_D | MINUS_D,
            0,
            DENORMAL_D,
            MIN_D,
            ONE_D,
            MAX_D,
            INF_D,
        ];
        for i in 0..s.len() {
            for j in 0..s.len() {
                let result = [less, equal, greater][(i.cmp(&j) as i8 + 1) as usize];
                let outcome = compare_s(s[i], s[j], condition);
                assert_eq!(outcome, out(result, NONE), "{name}");
            }
        }
        for i in 0..d.len() {
            for j in 0..d.len() {
                let result = [less, equal, greater][(i.cmp(&j) as i8 + 1) as usize];
                let outcome = compare_d(d[i], d[j], condition);
                assert_eq!(outcome, out(result, NONE), "{name}");
            }
        }
        for zeros in [(0, MINUS_S), (MINUS_S, 0)] {
            let outcome = compare_s(zeros.0, zeros.1, condition);
            assert_eq!(outcome, out(equal, NONE), "{name}");
        }
        for zeros in [(0, MINUS_D), (MINUS_D, 0)] {
            let outcome = compare_d(zeros.0, zeros.1, condition);
            assert_eq!(outcome, out(equal, NONE), "{name}");
        }

        let quiet = out(unordered, if invalid { V } else { NONE });
        for sign in [0, MINUS_S] {
            for other in s.into_iter().chain([QUIET_S]) {
                assert_eq!(compare_s(QUIET_S | sign, other, condition), quiet);
                assert_eq!(compare_s(other, QUIET_S | sign, condition), quiet);
            }
        }
        for sign in [0, MINUS_D] {
            for other in d.into_iter().chain([QUIET_D]) {
                assert_eq!(compare_d(QUIET_D | sign, other, condition), quiet);
                assert_eq!(compare_d(other, QUIET_D | sign, condition), quiet);
            }
        }
    }
}

/// 8.2.3 and table 8-2. A guess, as table 17-2 has nothing on signalling NaNs.
#[test]
fn comparing_a_signalling_nan_is_invalid_with_each_condition() {
    for (condition, (name, [.., unordered], _)) in (0..).zip(CONDITIONS) {
        let result = out(unordered, V);
        for other in [0, ONE_S, 1, INF_S, QUIET_S, SIGNALING_S] {
            let outcome = compare_s(SIGNALING_S | MINUS_S, other, condition);
            assert_eq!(outcome, result, "{name}");
            let outcome = compare_s(other, SIGNALING_S, condition);
            assert_eq!(outcome, result, "{name}");
        }
        for other in [0, ONE_D, 1, INF_D, QUIET_D, SIGNALING_D] {
            let outcome = compare_d(SIGNALING_D | MINUS_D, other, condition);
            assert_eq!(outcome, result, "{name}");
            let outcome = compare_d(other, SIGNALING_D, condition);
            assert_eq!(outcome, result, "{name}");
        }
    }
}

#[test]
fn only_the_lowest_four_bits_of_the_condition_count() {
    for condition in 0..64 {
        for (a, b) in [(0, 1), (1, 1), (QUIET_S, 1)] {
            let expected = compare_s(a, b, condition & 15);
            assert_eq!(compare_s(a, b, condition), expected);
            assert_eq!(compare_s(a, b, condition | 0xFFFF_FFF0), expected);
        }
    }
}

/// Table 8-2 and 8.2.3 for NaNs. That an infinity stays one, and that a signalling NaN is invalid here, are guesses:
/// 8.2.7 has them in its list of what is left to software, for these conversions too.
#[test]
fn an_infinity_stays_one_and_a_signalling_nan_is_invalid_between_the_two_formats() {
    for mode in modes() {
        assert_eq!(cvt_s_d(INF_D, mode), out(INF_S, NONE));
        assert_eq!(cvt_s_d(INF_D | MINUS_D, mode), out(INF_S | MINUS_S, NONE));
        assert_eq!(cvt_s_d(SIGNALING_D, mode), out(NAN_S, V));
        assert_eq!(cvt_s_d(QUIET_D, mode).flags, E);
        assert_eq!(cvt_s_d(0, mode), out(0, NONE));
        assert_eq!(cvt_s_d(MINUS_D, mode), out(MINUS_S, NONE));
    }
    assert_eq!(cvt_d_s(INF_S), out(INF_D, NONE));
    assert_eq!(cvt_d_s(INF_S | MINUS_S), out(INF_D | MINUS_D, NONE));
    assert_eq!(cvt_d_s(SIGNALING_S | MINUS_S), out(NAN_D, V));
    assert_eq!(cvt_d_s(QUIET_S).flags, E);
    assert_eq!(cvt_d_s(MINUS_S), out(MINUS_D, NONE));
}

/// The restrictions in 8.2.7, and table 8-2.
#[test]
fn a_nan_or_an_infinity_to_an_integer_is_left_to_software() {
    for rounding in ROUNDINGS {
        for value in [INF_S, QUIET_S, SIGNALING_S] {
            for value in [value, value | MINUS_S] {
                assert_eq!(cvt_w_s(value, rounding).flags, E);
                assert_eq!(cvt_l_s(value, rounding).flags, E);
            }
        }
        for value in [INF_D, QUIET_D, SIGNALING_D] {
            for value in [value, value | MINUS_D] {
                assert_eq!(cvt_w_d(value, rounding).flags, E);
                assert_eq!(cvt_l_d(value, rounding).flags, E);
            }
        }
    }
}

/// The pages of the conversions: "if the rounded result is outside the range of 2^31 - 1 to -2^31".
#[test]
fn a_32_bit_integer_is_in_range_after_rounding_or_left_to_software() {
    let d = |value: f64| value.to_bits();
    let left = None;
    let most = Some((0x7FFF_FFFF, I));
    let least = Some((0x8000_0000, I));
    for (rounding, value, result) in [
        (Rounding::Nearest, 2_147_483_647.25, most),
        (Rounding::Nearest, 2_147_483_647.5, left),
        (Rounding::Zero, 2_147_483_647.75, most),
        (Rounding::Up, 2_147_483_647.25, left),
        (Rounding::Down, 2_147_483_647.75, most),
        (Rounding::Nearest, -2_147_483_648.5, least),
        (Rounding::Nearest, -2_147_483_648.75, left),
        (Rounding::Zero, -2_147_483_648.75, least),
        (Rounding::Up, -2_147_483_648.75, least),
        (Rounding::Down, -2_147_483_648.25, left),
        (Rounding::Zero, -2_147_483_648.0, Some((0x8000_0000, NONE))),
        (Rounding::Zero, 2_147_483_647.0, Some((0x7FFF_FFFF, NONE))),
        (Rounding::Zero, 2_147_483_648.0, left),
        (Rounding::Zero, -2_147_483_649.0, left),
        (Rounding::Zero, 1e300, left),
        (Rounding::Zero, -1e300, left),
    ] {
        let outcome = cvt_w_d(d(value), rounding);
        match result {
            Some((bits, flags)) => assert_eq!(outcome, out(bits, flags), "{value}"),
            None => assert_eq!(outcome.flags, E, "{value}"),
        }
    }
    let s = |value: f32| value.to_bits();
    let zero = Rounding::Zero;
    assert_eq!(cvt_w_s(s(2_147_483_520.0), zero), out(0x7FFF_FF80, NONE));
    assert_eq!(cvt_w_s(s(2_147_483_648.0), zero).flags, E);
    assert_eq!(cvt_w_s(s(-2_147_483_648.0), zero), out(0x8000_0000, NONE));
    assert_eq!(cvt_w_s(s(-2_147_483_904.0), zero).flags, E);
}

/// The pages of the conversions. -2^53 gives E, as on one console, the owner's (n64-bench/console/m2-2026-12-01.txt).
#[test]
fn a_64_bit_integer_is_less_than_2_to_the_53_in_size_or_is_left_to_software() {
    let limit = 1i64 << 53;
    let d = |value: i64| (value as f64).to_bits();
    for rounding in ROUNDINGS {
        for value in [limit - 1, 1 - limit, limit / 2, 1, -1] {
            let outcome = cvt_l_d(d(value), rounding);
            assert_eq!(outcome, out(value as u64, NONE), "{value}");
        }
        for value in [limit, -limit, limit + 2, -limit - 2, 1 << 62, i64::MIN] {
            assert_eq!(cvt_l_d(d(value), rounding).flags, E, "{value}");
        }
        assert_eq!(cvt_l_d(MAX_D, rounding).flags, E);
        let s = |value: i64| (value as f32).to_bits();
        let value = limit - (1 << 29);
        assert_eq!(cvt_l_s(s(value), rounding), out(value as u64, NONE));
        assert_eq!(cvt_l_s(s(-limit), rounding).flags, E);
        assert_eq!(cvt_l_s(s(limit), rounding).flags, E);
        assert_eq!(cvt_l_s(MAX_S | MINUS_S, rounding).flags, E);
    }
}

/// Table 7-3, as ROUND, TRUNC, CEIL and FLOOR use it.
#[test]
fn numbers_between_integers_go_where_the_rounding_mode_says() {
    for (value, results) in [
        (0.25, [0, 0, 1, 0]),
        (0.5, [0, 0, 1, 0]),
        (0.75, [1, 0, 1, 0]),
        (1.5, [2, 1, 2, 1]),
        (2.5, [2, 2, 3, 2]),
        (-0.25, [0, 0, 0, -1]),
        (-0.5, [0, 0, 0, -1]),
        (-0.75, [-1, 0, 0, -1]),
        (-1.5, [-2, -1, -1, -2]),
        (-2.5, [-2, -2, -2, -3]),
    ] {
        for (rounding, result) in ROUNDINGS.into_iter().zip(results) {
            let result: i32 = result;
            let (word, long) = (result as u32, i64::from(result) as u64);
            let (s, d) = ((value as f32).to_bits(), f64::to_bits(value));
            assert_eq!(cvt_w_s(s, rounding), out(word, I), "{value} {rounding:?}");
            assert_eq!(cvt_w_d(d, rounding), out(word, I), "{value} {rounding:?}");
            assert_eq!(cvt_l_s(s, rounding), out(long, I), "{value} {rounding:?}");
            assert_eq!(cvt_l_d(d, rounding), out(long, I), "{value} {rounding:?}");
        }
    }
    for rounding in ROUNDINGS {
        assert_eq!(cvt_w_s(MINUS_S, rounding), out(0, NONE));
        assert_eq!(cvt_l_d(MINUS_D, rounding), out(0, NONE));
        // The smallest normal numbers.
        let up = u32::from(rounding == Rounding::Up);
        assert_eq!(cvt_w_s(MIN_S, rounding), out(up, I));
        assert_eq!(cvt_w_d(MIN_D, rounding), out(up, I));
    }
}

/// 7.5.2 and B.3.3.
#[test]
fn a_64_bit_integer_is_converted_if_its_bits_63_to_55_are_the_same() {
    let limit = 1i64 << 55;
    for rounding in ROUNDINGS {
        for value in [limit, -limit - 1, i64::MAX, i64::MIN, 1 << 62] {
            assert_eq!(cvt_s_l(value as u64, rounding).flags, E, "{value}");
            assert_eq!(cvt_d_l(value as u64, rounding).flags, E, "{value}");
        }
        let power_s = S.power(55) as u32 | MINUS_S;
        let power_d = D.power(55) | MINUS_D;
        assert_eq!(cvt_s_l(-limit as u64, rounding), out(power_s, NONE));
        assert_eq!(cvt_d_l(-limit as u64, rounding), out(power_d, NONE));
        // These are 55 bits, so both formats have to round.
        let up = matches!(rounding, Rounding::Nearest | Rounding::Up);
        let largest = (limit - 1) as u64;
        let result = S.power(55) as u32 - u32::from(!up);
        assert_eq!(cvt_s_l(largest, rounding), out(result, I));
        let result = D.power(55) - u64::from(!up);
        assert_eq!(cvt_d_l(largest, rounding), out(result, I));
    }
}

#[test]
fn the_integer_zero_is_plus_zero() {
    for rounding in ROUNDINGS {
        assert_eq!(cvt_s_w(0, rounding), out(0, NONE));
        assert_eq!(cvt_s_l(0, rounding), out(0, NONE));
        assert_eq!(cvt_d_l(0, rounding), out(0, NONE));
    }
    assert_eq!(cvt_d_w(0), out(0, NONE));
}

/// B.1.5: "the cause bits of the other floating-point operation exceptions are not set".
/// And a NaN or a denormal number comes out of nothing, but for the default NaN.
#[test]
fn any_bits_give_flags_and_results_that_can_be() {
    fn check(shape: common::Shape, bits: u64, flags: Flags, default_nan: u64) {
        assert!([0, 1, 3, 5, 8, 16, 32].contains(&flags.0), "{flags:?}");
        if flags != E {
            assert!(!shape.is_denormal(bits), "{bits:x}");
            assert_eq!(shape.is_nan(bits), flags == V, "{bits:x}");
            assert!(!shape.is_nan(bits) || bits == default_nan, "{bits:x}");
        }
    }
    fn run(a: u64, b: u64, mode: Mode) {
        let (x, y) = (a as u32, b as u32);
        let s = |outcome: Outcome<u32>| check(S, outcome.bits.into(), outcome.flags, NAN_S.into());
        let d = |outcome: Outcome<u64>| check(D, outcome.bits, outcome.flags, NAN_D);
        for (_, function) in BINARY_S {
            s(function(x, y, mode));
        }
        for (_, function) in BINARY_D {
            d(function(a, b, mode));
        }
        for (_, function) in UNARY_S {
            s(function(x, mode));
        }
        for (_, function) in UNARY_D {
            d(function(a, mode));
        }
        s(cvt_s_d(a, mode));
        s(cvt_s_w(x, mode.rounding));
        s(cvt_s_l(a, mode.rounding));
        d(cvt_d_s(x));
        d(cvt_d_w(x));
        d(cvt_d_l(a, mode.rounding));
        for flags in [
            cvt_w_s(x, mode.rounding).flags,
            cvt_w_d(a, mode.rounding).flags,
            cvt_l_s(x, mode.rounding).flags,
            cvt_l_d(a, mode.rounding).flags,
        ] {
            assert!([0, 1, 32].contains(&flags.0), "{flags:?}");
        }
        for condition in 0..16 {
            assert!([0, 16].contains(&compare_s(x, y, condition).flags.0));
            assert!([0, 16].contains(&compare_d(a, b, condition).flags.0));
        }
    }
    let mut random = Random(10);
    for shape in [S, D] {
        let edges = shape.edges();
        for &a in edges.iter().step_by(3) {
            for &b in &edges {
                let mode = modes().nth(random.below(56) as usize).unwrap();
                run(a, b, mode);
            }
        }
    }
    for _ in 0..100_000 {
        let mode = modes().nth(random.below(56) as usize).unwrap();
        run(random.next(), random.next(), mode);
        run(random.any(D), random.any(D), mode);
        run(random.any(S), random.any(S), mode);
    }
}
