//! The vector unit's calculations, moves and divisions.

mod common;

use common::*;
use n64_rsp::vector::{INVERSE_ROOT, Lanes, RECIPROCAL, Vector};

/// The accumulator of a lane as a number of 48 bits with a sign.
fn accumulator(vector: &Vector, n: usize) -> i64 {
    let [high, mid, low] =
        [&vector.high, &vector.mid, &vector.low].map(|part| i64::from(part.0[n]));
    (high << 32 | mid << 16 | low) << 16 >> 16
}

/// The lowest 48 bits with a sign.
fn wrap(value: i64) -> i64 {
    value << 16 >> 16
}

/// The same multiplications with one large number for each lane, and not in parts.
#[test]
fn multiplications_are_the_same_as_with_accumulators_of_48_bits() {
    type F = fn(&mut Vector, &Lanes, &Lanes) -> Lanes;
    /// What is put into the accumulator or added, from two lanes.
    type G = fn(u16, u16) -> i64;
    #[derive(Clone, Copy)]
    enum Give {
        Mid,
        Low,
        Unsigned,
    }
    fn s16(lane: u16) -> i64 {
        i64::from(lane.cast_signed())
    }
    fn u16_(lane: u16) -> i64 {
        i64::from(lane)
    }
    let all: [(&str, F, bool, G, Give); 12] = [
        ("vmulf", Vector::vmulf, false, |s, t| s16(s) * s16(t) * 2 + 0x8000, Give::Mid),
        ("vmulu", Vector::vmulu, false, |s, t| s16(s) * s16(t) * 2 + 0x8000, Give::Unsigned),
        ("vmudl", Vector::vmudl, false, |s, t| (u16_(s) * u16_(t)) >> 16, Give::Low),
        ("vmudm", Vector::vmudm, false, |s, t| s16(s) * u16_(t), Give::Mid),
        ("vmudn", Vector::vmudn, false, |s, t| u16_(s) * s16(t), Give::Low),
        ("vmudh", Vector::vmudh, false, |s, t| (s16(s) * s16(t)) << 16, Give::Mid),
        ("vmacf", Vector::vmacf, true, |s, t| s16(s) * s16(t) * 2, Give::Mid),
        ("vmacu", Vector::vmacu, true, |s, t| s16(s) * s16(t) * 2, Give::Unsigned),
        ("vmadl", Vector::vmadl, true, |s, t| (u16_(s) * u16_(t)) >> 16, Give::Low),
        ("vmadm", Vector::vmadm, true, |s, t| s16(s) * u16_(t), Give::Mid),
        ("vmadn", Vector::vmadn, true, |s, t| u16_(s) * s16(t), Give::Low),
        ("vmadh", Vector::vmadh, true, |s, t| (s16(s) * s16(t)) << 16, Give::Mid),
    ];
    let mut random = Random::new(1);
    for (name, f, adds, product, give) in all {
        for round in 0..20_000 {
            let (vs, vt) = (random.lanes(), random.lanes());
            let mut vector = Vector::default();
            for part in [&mut vector.high, &mut vector.mid, &mut vector.low] {
                part.0 = random.lanes();
            }
            if round % 2 == 0 {
                vector.high.0 = core::array::from_fn(|_| [0, 0xffff][random.below(2) as usize]);
            }
            let before = vector.clone();
            let result = f(&mut vector, &Lanes(vs), &Lanes(vt));
            for n in 0..8 {
                let start = if adds { accumulator(&before, n) } else { 0 };
                let expected = wrap(start + product(vs[n], vt[n]));
                let shown = format!("{name} {vs:x?} {vt:x?} {n}");
                assert_eq!(accumulator(&vector, n), expected, "{shown}");
                let upper = expected >> 16;
                let value = match give {
                    Give::Mid => upper.clamp(-0x8000, 0x7fff) as u16,
                    Give::Low if upper < -0x8000 => 0,
                    Give::Low if upper > 0x7fff => 0xffff,
                    Give::Low => expected as u16,
                    Give::Unsigned if upper < 0 => 0,
                    Give::Unsigned if upper > 0x7fff => 0xffff,
                    Give::Unsigned => upper as u16,
                };
                // VMUDN and VMUDL give the lowest bits as they are, which is the same here.
                assert_eq!(result.0[n], value, "{shown}");
            }
        }
    }
}

#[test]
fn the_largest_product_of_fractions_is_clamped() {
    let mut vector = Vector::default();
    let least = Lanes([0x8000; 8]);
    assert_eq!(vector.vmulf(&least, &least).0, [0x7fff; 8]);
    assert_eq!((vector.high.0, vector.mid.0, vector.low.0), ([0; 8], [0x8000; 8], [0x8000; 8]));
    assert_eq!(vector.vmulu(&least, &least).0, [0xffff; 8]);
    assert_eq!(vector.vmacf(&least, &least).0, [0x7fff; 8]);
    assert_eq!((vector.high.0, vector.mid.0, vector.low.0), ([1; 8], [0; 8], [0x8000; 8]));
}

#[test]
fn additions_use_the_carry_and_clear_it() {
    let mut vector = Vector::default();
    // The low halves first, then the high ones: 0x7fff_ffff + 1, 1 + 1, and 0 - 1.
    let (low, high) = (Lanes([0xffff, 1, 0, 0, 0, 0, 0, 0]), Lanes([0x7fff, 0, 0, 0, 0, 0, 0, 0]));
    let one = Lanes([1; 8]);
    assert_eq!(vector.vaddc(&low, &one).0, [0, 2, 1, 1, 1, 1, 1, 1]);
    assert_eq!(vector.control(0), 1);
    // The result is clamped, and the accumulator is not.
    assert_eq!(vector.vadd(&high, &Lanes::ZERO).0, [0x7fff, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(vector.low.0, [0x8000, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(vector.control(0), 0);
    assert_eq!(vector.vsubc(&low, &one).0[..3], [0xfffe, 0, 0xffff]);
    // "Not equal" in the upper half, for all but lane 1. The carry is set for those that were 0.
    assert_eq!(vector.control(0), 0xffff_fdfc);
    assert_eq!(vector.vsub(&high, &Lanes::ZERO).0[..3], [0x7fff, 0, 0xffff]);
    assert_eq!(vector.control(0), 0);
}

#[test]
fn vabs_takes_the_sign_of_the_first_operand() {
    let mut vector = Vector::default();
    let vs = Lanes([5, 0xfffb, 0, 0xffff, 1, 0, 0x8000, 0x7fff]);
    let vt = Lanes([7, 7, 7, 0x8000, 0x8000, 0x8000, 0xffff, 0xffff]);
    let result = [7, 0xfff9, 0, 0x7fff, 0x8000, 0, 1, 0xffff];
    assert_eq!(vector.vabs(&vs, &vt).0, result);
    assert_eq!(vector.low.0, [7, 0xfff9, 0, 0x8000, 0x8000, 0, 1, 0xffff]);
}

#[test]
fn comparisons_of_two_halves_continue_the_one_before() {
    // Numbers of 32 bits: VSUBC on the low halves, and a comparison of the high ones.
    let mut random = Random::new(2);
    for _ in 0..20_000 {
        let s: [u32; 8] =
            core::array::from_fn(|_| (random.next() % 3) << 16 | u32::from(random.lane()));
        let t: [u32; 8] =
            core::array::from_fn(|_| (random.next() % 3) << 16 | u32::from(random.lane()));
        let low = |of: [u32; 8]| Lanes(of.map(|value| value as u16));
        let high = |of: [u32; 8]| Lanes(of.map(|value| (value >> 16) as u16));
        type F = fn(&mut Vector, &Lanes, &Lanes) -> Lanes;
        type Compare = fn(&u32, &u32) -> bool;
        let all: [(F, Compare); 4] = [
            (Vector::vlt, u32::lt),
            (Vector::vge, u32::ge),
            (Vector::veq, u32::eq),
            (Vector::vne, u32::ne),
        ];
        for (f, compare) in all {
            let mut vector = Vector::default();
            vector.vsubc(&low(s), &low(t));
            let chosen = f(&mut vector, &high(s), &high(t));
            let expected: u32 = (0..8).map(|n| u32::from(compare(&s[n], &t[n])) << n).sum();
            assert_eq!(vector.control(1), expected, "{s:x?} {t:x?}");
            for n in 0..8 {
                let from = if compare(&s[n], &t[n]) { s[n] } else { t[n] };
                assert_eq!(chosen.0[n], (from >> 16) as u16);
            }
            assert_eq!(
                vector.vmrg(&low(s), &low(t)).0[0],
                if expected & 1 != 0 { s[0] } else { t[0] } as u16
            );
        }
    }
}

#[test]
fn vch_and_vcl_clip_numbers_of_32_bits_between_a_limit_and_its_negative() {
    let mut random = Random::new(3);
    for round in 0..50_000 {
        let limit: [i32; 8] =
            core::array::from_fn(|_| (random.next() >> (1 + random.below(30))) as i32);
        let value: [i32; 8] = core::array::from_fn(|n| match round % 3 {
            0 => random.next() as i32,
            1 => limit[n].wrapping_add(random.below(3) as i32 - 1),
            _ => (-limit[n]).wrapping_add(random.below(3) as i32 - 1),
        });
        let low = |of: [i32; 8]| Lanes(of.map(|value| value as u16));
        let high = |of: [i32; 8]| Lanes(of.map(|value| (value >> 16) as u16));
        let mut vector = Vector::default();
        let upper = vector.vch(&high(value), &high(limit));
        let lower = vector.vcl(&low(value), &low(limit));
        // The upper half is chosen again, after the lower halves were compared.
        let _ = upper;
        let chosen = vector.compare.0.map(|lane| lane != 0);
        let greater = vector.greater.0.map(|lane| lane != 0);
        for n in 0..8 {
            let shown = format!("{:x} and {:x}", value[n], limit[n]);
            let (v, l) = (i64::from(value[n]), i64::from(limit[n]));
            if v >= 0 {
                assert_eq!(greater[n], v >= l, "{shown}");
                assert_eq!(lower.0[n], if v >= l { limit[n] } else { value[n] } as u16, "{shown}");
            } else {
                // Two's complement in two halves: the carry between them is in the rule.
                let below = v <= -l;
                assert_eq!(chosen[n], below, "{shown}");
                assert_eq!(lower.0[n], if below { -limit[n] } else { value[n] } as u16, "{shown}");
            }
        }
        assert_eq!((vector.control(0), vector.control(2)), (0, 0));
    }
}

#[test]
fn vcr_clips_with_ones_complement() {
    let mut vector = Vector::default();
    let vs = Lanes([5, 10, 11, 0xfff6, 0xfff5, 0xfff4, 3, 0]);
    let vt = Lanes([10, 10, 10, 10, 10, 10, 0xfffc, 0]);
    let result = vector.vcr(&vs, &vt);
    assert_eq!(result.0, [5, 10, 10, 0xfff6, 0xfff5, 0xfff5, 3, 0]);
}

#[test]
fn the_element_selects_lanes_of_the_last_operand() {
    let lanes = Lanes([0, 1, 2, 3, 4, 5, 6, 7]);
    let expected = [
        [0, 1, 2, 3, 4, 5, 6, 7],
        [0, 1, 2, 3, 4, 5, 6, 7],
        [0, 0, 2, 2, 4, 4, 6, 6],
        [1, 1, 3, 3, 5, 5, 7, 7],
        [0, 0, 0, 0, 4, 4, 4, 4],
        [1, 1, 1, 1, 5, 5, 5, 5],
        [2, 2, 2, 2, 6, 6, 6, 6],
        [3, 3, 3, 3, 7, 7, 7, 7],
    ];
    for element in 0..16 {
        let expected = expected.get(element).copied().unwrap_or([element as u16 & 7; 8]);
        assert_eq!(lanes.select(element as u32).0, expected, "element {element}");
    }
}

#[test]
fn a_division_of_32_bits_takes_three_instructions() {
    let mut vector = Vector::default();
    // 1 / 3.0, with 16 bits after the point in the input, and 2 bits fewer before it in the result.
    let mut divide = |high: u16, low: u16, f| {
        vector.r[1].0 = [high, low, 0, 0, 0, 0, 0, 0];
        let vt = vector.r[1];
        vector.divide_high(2, 0, &vt, 0);
        vector.divide(2, 1, &vt, 1, true, f);
        vector.divide_high(2, 0, &Lanes::ZERO, 0);
        u32::from(vector.r[2].0[0]) << 16 | u32::from(vector.r[2].0[1])
    };
    let third = f64::from(divide(3, 0, RECIPROCAL)) * 2.0 / 65536.0;
    assert!((third - 1.0 / 3.0).abs() < 1.0 / 512.0, "{third}");
    let root = f64::from(divide(4, 0, INVERSE_ROOT)) / 256.0 / 65536.0 * 2.0;
    assert!((root - 1.0 / 2.0).abs() < 1.0 / 256.0, "{root}");
    assert_eq!(divide(0, 0, RECIPROCAL), 0x7fff_ffff);
    // Without the upper half, the lower one is a number with a sign.
    let vt = Lanes([0xffff; 8]);
    assert!(!vector.divide_double || vector.divide_in == 0);
    vector.divide_double = false;
    vector.divide(2, 1, &vt, 0, true, RECIPROCAL);
    assert_eq!(vector.divide_out, (RECIPROCAL(-1) >> 16) as u16);
}

#[test]
fn moves_use_bytes_and_controls_are_extended_with_their_sign() {
    let (rsp, _) = run(&[
        ori(1, 0, 0x8234),
        move2(4, 1, 5, 3),  // mtc2 to bytes 3 and 4
        move2(4, 1, 5, 15), // only byte 15: nothing wraps
        move2(0, 2, 5, 3),  // mfc2
        move2(0, 3, 5, 15), // bytes 15 and 0
        move2(6, 1, 0, 0),  // ctc2 to VCO
        move2(2, 4, 0, 0),
        move2(6, 1, 2, 0), // VCE has only eight bits
        move2(2, 5, 2, 0),
        move2(2, 6, 3, 0),
        vector(0x33, 6, 2, 5, 9), // vmov: lane 1 to all, and then lane 2 of that
        BREAK,
    ]);
    assert_eq!(rsp.vector.r[5].0, [0, 0x0082, 0x3400, 0, 0, 0, 0, 0x0082]);
    assert_eq!(rsp.scalar.r[2..7], [0xffff_8234, 0xffff_8200, 0xffff_8234, 0x34, 0x34]);
    assert_eq!(rsp.vector.r[6].0, [0, 0, 0x82, 0, 0, 0, 0, 0]);
    assert_eq!(rsp.vector.low.0, [0x82; 8]);
}

#[test]
fn vsar_reads_each_part_of_the_accumulators() {
    let (rsp, _) = run(&[
        ori(1, 0, 0x1234),
        move2(4, 1, 1, 0),
        vector(0x05, 2, 1, 1, 8), // vmudm
        vector(0x0f, 2, 1, 1, 8), // vmadh
        vector(0x1d, 3, 0, 0, 8),
        vector(0x1d, 4, 0, 0, 9),
        vector(0x1d, 5, 0, 0, 10),
        vector(0x1d, 6, 0, 0, 11),
        BREAK,
    ]);
    let square = 0x1234_i64 * 0x1234;
    let sum = square + (square << 16);
    let parts = [3, 4, 5, 6].map(|r: usize| rsp.vector.r[r].0[0]);
    assert_eq!(parts, [(sum >> 32) as u16, (sum >> 16) as u16, sum as u16, 0]);
}

#[test]
fn vector_opcodes_without_an_instruction_give_zero_and_leave_the_sum() {
    let mut vector = Vector::default();
    let (vs, vt) = (Lanes([0xffff; 8]), Lanes([2; 8]));
    assert_eq!(vector.vzero(&vs, &vt), Lanes::ZERO);
    assert_eq!(vector.low.0, [1; 8]);
}

#[test]
fn logic_is_done_on_all_bits() {
    let (a, b) = (0x0ff0, 0x3333);
    let program = |op| {
        run(&[
            ori(1, 0, 0x0ff0),
            ori(2, 0, 0x3333),
            move2(4, 1, 1, 0),
            move2(4, 2, 2, 0),
            vector(op, 3, 1, 2, 0),
            BREAK,
        ])
        .0
        .vector
        .r[3]
            .0[0]
    };
    let results = [0x28, 0x29, 0x2a, 0x2b, 0x2c, 0x2d].map(program);
    assert_eq!(results, [a & b, !(a & b), a | b, !(a | b), a ^ b, !(a ^ b)]);
}
