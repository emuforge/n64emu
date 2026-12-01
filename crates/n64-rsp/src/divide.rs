// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/interpreter-vpu.cpp and rsp.cpp (the divisions, and the formulas of their tables).
//
// Copyright (c) 2004-2025 ares team, Near et al
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, the tables are made when the
// crate is compiled, with another search for the roots, and both functions share what they have in
// common.

//! The reciprocal and the inverse square root. Their tables are computed from a formula when
//! the crate is compiled, as the base computes them when its console is turned on.

/// The mantissas of `1 / x`, for x from 1 to 2 in 512 steps. The leading 1 is not in them.
const RECIPROCALS: [u16; 512] = {
    let mut table = [0xffff; 512];
    let mut index = 1;
    while index < 512 {
        let quotient = (1u64 << 34) / (index as u64 + 512);
        table[index] = ((quotient + 1) >> 8) as u16;
        index += 1;
    }
    table
};

/// The mantissas of `1 / sqrt(x)`, in 256 steps. Those for odd powers of two are at odd places.
const INVERSE_ROOTS: [u16; 512] = {
    let mut table = [0; 512];
    let mut index = 0;
    while index < 512 {
        let a = (index as u64 + 512) >> (index & 1);
        // The largest b that is less than 1 / sqrt(a), bit by bit. At the start, it is 1 << 17.
        let mut b = 1u64 << 17;
        let mut bit = 1u64 << 17;
        while bit > 0 {
            let next = b + bit;
            if a * next * next < 1 << 44 {
                b = next;
            }
            bit >>= 1;
        }
        table[index] = (b >> 1) as u16;
        index += 1;
    }
    table
};

/// What both have in common: zero, the one input with a result of its own, and the sign. `f`
/// gets a positive number and how many zeros it starts with.
#[inline(always)]
fn divide(input: i32, f: impl Fn(u32, u32) -> i32) -> i32 {
    let sign = input >> 31;
    let mut value = input ^ sign;
    if input > -0x8000 {
        value -= sign;
    }
    if value == 0 {
        0x7fff_ffff
    } else if input == -0x8000 {
        0xffff_0000_u32.cast_signed()
    } else {
        let value = value.cast_unsigned();
        f(value, value.leading_zeros()) ^ sign
    }
}

/// The nine bits after the leading 1.
#[inline(always)]
fn index(value: u32, zeros: u32) -> usize {
    ((value << zeros & 0x7fc0_0000) >> 22) as usize
}

/// A table's mantissa with its leading 1, shifted to the top.
#[inline(always)]
fn top(mantissa: u16) -> i32 {
    (0x10000 | i32::from(mantissa)) << 14
}

/// What VRCP gives for a number of 32 bits.
pub fn reciprocal(input: i32) -> i32 {
    divide(input, |value, zeros| top(RECIPROCALS[index(value, zeros)]) >> (31 - zeros))
}

/// What VRSQ gives.
pub fn inverse_root(input: i32) -> i32 {
    divide(input, |value, zeros| {
        let index = index(value, zeros) & 0x1fe | zeros as usize & 1;
        top(INVERSE_ROOTS[index]) >> ((31 - zeros) >> 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the formulas are for, and the same search in single steps.
    #[test]
    fn the_tables_are_the_largest_numbers_below_the_exact_result() {
        for index in 0..512u64 {
            let a = (index + 512) >> (index & 1);
            let mut b = 1u64 << 17;
            while a * (b + 1) * (b + 1) < 1 << 44 {
                b += 1;
            }
            assert_eq!(INVERSE_ROOTS[index as usize], (b >> 1) as u16, "root {index}");
        }
        for (index, &mantissa) in RECIPROCALS.iter().enumerate() {
            let exact = (1 << 26) as f64 / (index as f64 + 512.0);
            let found = (0x10000 + u32::from(mantissa)) as f64;
            assert!((found - exact).abs() <= 1.0, "reciprocal {index}: {found} for {exact}");
        }
    }

    #[test]
    fn inputs_with_results_of_their_own_have_them() {
        for f in [reciprocal, inverse_root] {
            assert_eq!(f(0), 0x7fff_ffff);
            assert_eq!(f(-0x8000), 0xffff_0000_u32.cast_signed());
        }
        assert_eq!(reciprocal(1), 0x7fff_c000);
        assert_eq!(reciprocal(-1), !0x7fff_c000);
        // Both ends of 32 bits.
        assert_eq!(reciprocal(i32::MIN), !(0x10000 << 14 >> 30));
        assert_eq!(inverse_root(i32::MAX), top(INVERSE_ROOTS[0x1fe | 1]) >> 15);
    }
}
