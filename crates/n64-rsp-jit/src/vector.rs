// What each calculation of the vector unit does here is that of the RSP of ares
// (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/interpreter-vpu.cpp, as n64-rsp ports it, written again as Cranelift's IR.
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
// What emuforge changed is under MPL-2.0 (COPYING): how the code is made, kept and run is our own.

//! **The vector unit's common calculations as `i16x8` SIMD,** with the same results as `n64-rsp`'s `vector` (the interpreter's, which
//! is the reference): its multiplications with the 48-bit accumulators, additions with the carry, logic, merges, comparisons and VSAR.
//! The others call the interpreter ([`crate::calls::EXECUTE`]). The lockstep tests compare each with the interpreter.

use n64_jit::ir::{InstBuilder, IntCC, Type, Value};
use n64_rsp::decode::Op;

use crate::build::{
    CARRY, COMPARE, EXTENSION, GREATER, Gen, HIGH, I8X16, I16X8, I32, I32X4, LOW, MID, UNEQUAL,
};

/// How the products' halves are taken: with a sign, or without.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    Signed,
    Unsigned,
}

/// What a multiplication does with the accumulators.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Accumulate {
    Set,
    Add,
}

/// Which part of the accumulators is the result.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Out {
    Low,
    Mid,
    ClampLow,
    ClampMid,
    ClampUnsigned,
}

/// A vector of all ones.
fn self_ones(g: &mut Gen<'_, '_>) -> Value {
    let constant = g.b().func.dfg.constants.insert(vec![0xffu8; 16].into());
    g.b().ins().vconst(I16X8, constant)
}

impl Gen<'_, '_> {
    /// A vector of zeros.
    fn zero(&mut self, ty: Type) -> Value {
        let constant = self.b().func.dfg.constants.insert(vec![0u8; 16].into());
        self.b().ins().vconst(ty, constant)
    }

    /// The same bits as another vector type.
    pub(crate) fn cast(&mut self, ty: Type, value: Value) -> Value {
        if self.b().func.dfg.value_type(value) == ty {
            value
        } else {
            self.b().ins().bitcast(ty, Self::little(), value)
        }
    }

    /// Bytes from two vectors (0 to 15 from the first, 16 to 31 from the second).
    pub(crate) fn shuffle(&mut self, a: Value, b: Value, bytes: [u8; 16], ty: Type) -> Value {
        let a = self.cast(I8X16, a);
        let b = self.cast(I8X16, b);
        let mask = self.b().func.dfg.immediates.push(bytes.to_vec().into());
        let shuffled = self.b().ins().shuffle(a, b, mask);
        self.cast(ty, shuffled)
    }

    /// The lanes that an element field selects (`Lanes::select`).
    pub(crate) fn select(&mut self, value: Value, element: u32) -> Value {
        let lanes: [u8; 8] = match element & 15 {
            0 | 1 => return value,
            2 => [0, 0, 2, 2, 4, 4, 6, 6],
            3 => [1, 1, 3, 3, 5, 5, 7, 7],
            4 => [0, 0, 0, 0, 4, 4, 4, 4],
            5 => [1, 1, 1, 1, 5, 5, 5, 5],
            6 => [2, 2, 2, 2, 6, 6, 6, 6],
            7 => [3, 3, 3, 3, 7, 7, 7, 7],
            one => [(one & 7) as u8; 8],
        };
        let bytes = core::array::from_fn(|n| lanes[n / 2] * 2 + (n % 2) as u8);
        self.shuffle(value, value, bytes, I16X8)
    }

    /// Two vectors of 32 bits from one of 16, with a sign or without.
    fn widen(&mut self, value: Value, sign: Sign) -> (Value, Value) {
        match sign {
            Sign::Signed => (self.b().ins().swiden_low(value), self.b().ins().swiden_high(value)),
            Sign::Unsigned => (self.b().ins().uwiden_low(value), self.b().ins().uwiden_high(value)),
        }
    }

    /// The lowest 16 bits of each lane of two vectors of 32 bits, as one of 16.
    pub(crate) fn truncate(&mut self, low: Value, high: Value) -> Value {
        self.shuffle(low, high, [0, 1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21, 24, 25, 28, 29], I16X8)
    }

    /// The upper 16 bits of each lane.
    pub(crate) fn upper_halves(&mut self, low: Value, high: Value) -> Value {
        self.shuffle(low, high, [2, 3, 6, 7, 10, 11, 14, 15, 18, 19, 22, 23, 26, 27, 30, 31], I16X8)
    }

    /// Lanes of 32 bits made of a vector of upper halves and one of lower halves.
    pub(crate) fn join(&mut self, upper: Value, lower: Value) -> [Value; 2] {
        let low = self.shuffle(
            lower,
            upper,
            [0, 1, 16, 17, 2, 3, 18, 19, 4, 5, 20, 21, 6, 7, 22, 23],
            I32X4,
        );
        let high = self.shuffle(
            lower,
            upper,
            [8, 9, 24, 25, 10, 11, 26, 27, 12, 13, 28, 29, 14, 15, 30, 31],
            I32X4,
        );
        [low, high]
    }

    fn sshr32(&mut self, value: Value, amount: i64) -> Value {
        let amount = self.b().ins().iconst(I32, amount);
        self.b().ins().sshr(value, amount)
    }

    fn ishl32(&mut self, value: Value, amount: i64) -> Value {
        let amount = self.b().ins().iconst(I32, amount);
        self.b().ins().ishl(value, amount)
    }

    /// The products of the lanes as lanes of 32 bits, with these signs.
    fn products(&mut self, s: Value, t: Value, s_sign: Sign, t_sign: Sign) -> [Value; 2] {
        let (s_low, s_high) = self.widen(s, s_sign);
        let (t_low, t_high) = self.widen(t, t_sign);
        [self.b().ins().imul(s_low, t_low), self.b().ins().imul(s_high, t_high)]
    }

    /// Multiplies and does what the multiplications do with the accumulators: `doubled` is twice the product, and `round` adds 0x4000 to
    /// the product first. [`Accumulate::Add`] adds it to the 48 bits of each accumulator.
    #[allow(clippy::too_many_arguments, reason = "one place for all of them")]
    fn multiply(
        &mut self,
        vs: Value,
        vt: Value,
        s: Sign,
        t: Sign,
        doubled: bool,
        round: bool,
        accumulate: Accumulate,
        out: Out,
    ) -> Value {
        let mut products = self.products(vs, vt, s, t);
        if round {
            let rounding = self.b().ins().iconst(I32, 0x4000);
            let rounding = self.b().ins().splat(I32X4, rounding);
            products = products.map(|product| self.b().ins().iadd(product, rounding));
        }
        // The 48 bits as the lower 32 and the sign in the upper 16.
        let lower32 =
            if doubled { products.map(|product| self.ishl32(product, 1)) } else { products };
        let sign = products.map(|product| self.sshr32(product, 31));
        // Each sign lane is 0 or -1, so `snarrow` narrows to `i16x8` in one instruction.
        let sign = self.b().ins().snarrow(sign[0], sign[1]);
        let (new_lower, high) = match accumulate {
            Accumulate::Set => (lower32, sign),
            Accumulate::Add => {
                let old = self.acc_lower_get();
                let old_high = self.uget(HIGH);
                let sums = [
                    self.b().ins().iadd(old[0], lower32[0]),
                    self.b().ins().iadd(old[1], lower32[1]),
                ];
                let carries = [
                    self.b().ins().icmp(IntCC::UnsignedLessThan, sums[0], old[0]),
                    self.b().ins().icmp(IntCC::UnsignedLessThan, sums[1], old[1]),
                ];
                let carry = self.b().ins().snarrow(carries[0], carries[1]);
                let high = self.b().ins().iadd(old_high, sign);
                let high = self.b().ins().isub(high, carry);
                (sums, high)
            }
        };
        self.acc_lower_set(new_lower);
        self.uset(HIGH, high);
        self.result_from_acc(high, out)
    }

    /// Computes the clamped/unclamped result directly in 16-bit `i16x8` SIMD without re-joining `high:mid`,
    /// reading only the accumulator halves (`LOW` and/or `MID`) that `out` actually needs.
    fn result_from_acc(&mut self, high: Value, out: Out) -> Value {
        match out {
            Out::Low => self.uget(LOW),
            Out::Mid => self.uget(MID),
            Out::ClampMid => {
                let mid = self.uget(MID);
                let fifteen = self.b().ins().iconst(I32, 15);
                let mid_sign = self.b().ins().sshr(mid, fifteen);
                let fits = self.b().ins().icmp(IntCC::Equal, high, mid_sign);
                let high_sign = self.b().ins().sshr(high, fifteen);
                let max_pos = self.b().ins().iconst(n64_jit::ir::types::I16, 0x7fff);
                let max_pos = self.b().ins().splat(I16X8, max_pos);
                let clamped = self.b().ins().bxor(high_sign, max_pos);
                self.b().ins().bitselect(fits, mid, clamped)
            }
            Out::ClampLow => {
                let low = self.uget(LOW);
                let mid = self.uget(MID);
                let fifteen = self.b().ins().iconst(I32, 15);
                let mid_sign = self.b().ins().sshr(mid, fifteen);
                let fits = self.b().ins().icmp(IntCC::Equal, high, mid_sign);
                let negative = self.b().ins().sshr(high, fifteen);
                let instead = self.b().ins().bnot(negative);
                self.b().ins().bitselect(fits, low, instead)
            }
            Out::ClampUnsigned => {
                let mid = self.uget(MID);
                let zero = self.zero(I16X8);
                let high_nz = self.b().ins().icmp(IntCC::NotEqual, high, zero);
                let mid_neg = self.b().ins().icmp(IntCC::SignedLessThan, mid, zero);
                let over = self.b().ins().bor(high_nz, mid_neg);
                let ones = self.b().ins().bor(mid, over);
                let negative = self.b().ins().icmp(IntCC::SignedLessThan, high, zero);
                self.b().ins().band_not(ones, negative)
            }
        }
    }

    /// A sum or difference with the carry, as VADD and VSUB do.
    fn add_with_carry(&mut self, vs: Value, vt: Value, subtract: bool) -> Value {
        let carry = self.uget(CARRY);
        let (s, t, c) = (
            self.widen(vs, Sign::Signed),
            self.widen(vt, Sign::Signed),
            self.widen(carry, Sign::Signed),
        );
        let sums = [(s.0, t.0, c.0), (s.1, t.1, c.1)].map(|(s, t, c)| {
            if subtract {
                let difference = self.b().ins().isub(s, t);
                self.b().ins().iadd(difference, c)
            } else {
                let sum = self.b().ins().iadd(s, t);
                self.b().ins().isub(sum, c)
            }
        });
        let low = self.truncate(sums[0], sums[1]);
        self.uset(LOW, low);
        let zero = self.zero(I16X8);
        self.uset(CARRY, zero);
        self.uset(UNEQUAL, zero);
        self.b().ins().snarrow(sums[0], sums[1])
    }

    /// **VCH, VCL and VCR,** as `n64-rsp`'s `vch`, `vcl` and `vcr`, lane by lane in SIMD: the result, with the accumulator's low part and
    /// the flags set.
    fn clip(&mut self, op: Op, s: Value, t: Value) -> Value {
        let zero = self.zero(I16X8);
        let pick =
            |g: &mut Self, mask: Value, yes: Value, no: Value| g.b().ins().bitselect(mask, yes, no);
        let (low, less, greater) = if op == Op::Vcl {
            let (opposite, unequal) = (self.uget(CARRY), self.uget(UNEQUAL));
            let (extension, compare, old_greater) =
                (self.uget(EXTENSION), self.uget(COMPARE), self.uget(GREATER));
            let sum = self.b().ins().iadd(s, t);
            let no_carry = self.b().ins().icmp(IntCC::UnsignedGreaterThanOrEqual, sum, s);
            let is_zero = self.b().ins().icmp(IntCC::Equal, sum, zero);
            let either = self.b().ins().bor(is_zero, no_carry);
            let both = self.b().ins().band(is_zero, no_carry);
            let less = pick(self, extension, either, both);
            let only_opposite = self.b().ins().band_not(opposite, unequal);
            let less = pick(self, only_opposite, less, compare);
            let any = self.b().ins().bor(opposite, unequal);
            let at_least = self.b().ins().icmp(IntCC::UnsignedGreaterThanOrEqual, s, t);
            let greater = pick(self, any, old_greater, at_least);
            let flipped = self.b().ins().bxor(t, opposite);
            let negated = self.b().ins().isub(flipped, opposite);
            let chosen = pick(self, opposite, less, greater);
            let low = pick(self, chosen, negated, s);
            for field in [CARRY, UNEQUAL, EXTENSION] {
                self.uset(field, zero);
            }
            (low, less, greater)
        } else {
            let either_sign = self.b().ins().bxor(s, t);
            let opposite = self.b().ins().icmp(IntCC::SignedLessThan, either_sign, zero);
            let negative = self.b().ins().icmp(IntCC::SignedLessThan, t, zero);
            if op == Op::Vch {
                let flipped = self.b().ins().bxor(t, opposite);
                let negated = self.b().ins().isub(flipped, opposite);
                let difference = self.b().ins().isub(s, negated);
                let at_most = self.b().ins().icmp(IntCC::SignedLessThanOrEqual, difference, zero);
                let at_least =
                    self.b().ins().icmp(IntCC::SignedGreaterThanOrEqual, difference, zero);
                let less = pick(self, opposite, at_most, negative);
                let greater = pick(self, opposite, negative, at_least);
                let all = self_ones(self);
                let ones = self.b().ins().icmp(IntCC::Equal, difference, all);
                let extension = self.b().ins().band(ones, opposite);
                let nonzero = self.b().ins().icmp(IntCC::NotEqual, difference, zero);
                let unequal = self.b().ins().band_not(nonzero, extension);
                let chosen = pick(self, opposite, less, greater);
                let low = pick(self, chosen, negated, s);
                self.uset(CARRY, opposite);
                self.uset(UNEQUAL, unequal);
                self.uset(EXTENSION, extension);
                (low, less, greater)
            } else {
                // The sum is only used where the signs are opposite, where it cannot overflow.
                let sum = self.b().ins().iadd(s, t);
                let below = self.b().ins().icmp(IntCC::SignedLessThan, sum, zero);
                let at_least = self.b().ins().icmp(IntCC::SignedGreaterThanOrEqual, s, t);
                let less = pick(self, opposite, below, negative);
                let greater = pick(self, opposite, negative, at_least);
                let flipped = self.b().ins().bxor(t, opposite);
                let chosen = pick(self, opposite, less, greater);
                let low = pick(self, chosen, flipped, s);
                for field in [CARRY, UNEQUAL, EXTENSION] {
                    self.uset(field, zero);
                }
                (low, less, greater)
            }
        };
        self.uset(LOW, low);
        self.uset(COMPARE, less);
        self.uset(GREATER, greater);
        low
    }

    /// **A calculation of the vector unit as SIMD,** or `false` if it has none here.
    pub(crate) fn vector(&mut self, op: Op, word: u32) -> bool {
        use Accumulate::{Add, Set};
        use Sign::{Signed as S, Unsigned as U};
        let (vt, vs, vd) = (word >> 16 & 31, word >> 11 & 31, word >> 6 & 31);
        let element = word >> 21 & 15;
        let native = matches!(
            op,
            Op::Vmudl
                | Op::Vmudm
                | Op::Vmudn
                | Op::Vmudh
                | Op::Vmadl
                | Op::Vmadm
                | Op::Vmadn
                | Op::Vmadh
                | Op::Vmulf
                | Op::Vmulu
                | Op::Vmacf
                | Op::Vmacu
                | Op::Vadd
                | Op::Vsub
                | Op::Vaddc
                | Op::Vsubc
                | Op::Vand
                | Op::Vnand
                | Op::Vor
                | Op::Vnor
                | Op::Vxor
                | Op::Vnxor
                | Op::Vmrg
                | Op::Vsar
                | Op::Vlt
                | Op::Veq
                | Op::Vne
                | Op::Vge
                | Op::Vabs
                | Op::Vch
                | Op::Vcl
                | Op::Vcr
        );
        if !native {
            return false;
        }
        let s = self.vget(vs);
        let t = self.vget(vt);
        let t = self.select(t, element);
        let result = match op {
            Op::Vmudl => {
                let products = self.products(s, t, U, U);
                let low = self.upper_halves(products[0], products[1]);
                let zero = self.zero(I16X8);
                self.uset(LOW, low);
                self.uset(MID, zero);
                self.uset(HIGH, zero);
                low
            }
            Op::Vmadl => {
                // The product's upper half without a sign, added at the bottom of the accumulators.
                let products = self.products(s, t, U, U);
                let product = self.upper_halves(products[0], products[1]);
                let old = self.acc_lower_get();
                let old_high = self.uget(HIGH);
                let added = self.widen(product, U);
                let sums =
                    [self.b().ins().iadd(old[0], added.0), self.b().ins().iadd(old[1], added.1)];
                let carries = [
                    self.b().ins().icmp(IntCC::UnsignedLessThan, sums[0], old[0]),
                    self.b().ins().icmp(IntCC::UnsignedLessThan, sums[1], old[1]),
                ];
                let carry = self.b().ins().snarrow(carries[0], carries[1]);
                let high = self.b().ins().isub(old_high, carry);
                self.acc_lower_set(sums);
                self.uset(HIGH, high);
                self.result_from_acc(high, Out::ClampLow)
            }
            Op::Vmudm => self.multiply(s, t, S, U, false, false, Set, Out::Mid),
            Op::Vmadm => self.multiply(s, t, S, U, false, false, Add, Out::ClampMid),
            Op::Vmudn => self.multiply(s, t, U, S, false, false, Set, Out::Low),
            Op::Vmadn => self.multiply(s, t, U, S, false, false, Add, Out::ClampLow),
            Op::Vmulf => self.multiply(s, t, S, S, true, true, Set, Out::ClampMid),
            Op::Vmulu => self.multiply(s, t, S, S, true, true, Set, Out::ClampUnsigned),
            Op::Vmacf => self.multiply(s, t, S, S, true, false, Add, Out::ClampMid),
            Op::Vmacu => self.multiply(s, t, S, S, true, false, Add, Out::ClampUnsigned),
            Op::Vmudh => {
                let products = self.products(s, t, S, S);
                let zero = self.zero(I16X8);
                self.acc_upper_set(products);
                self.uset(LOW, zero);
                self.b().ins().snarrow(products[0], products[1])
            }
            Op::Vmadh => {
                // The product is added to the upper 32 bits.
                let products = self.products(s, t, S, S);
                let upper = self.acc_upper_get();
                let sums = [
                    self.b().ins().iadd(upper[0], products[0]),
                    self.b().ins().iadd(upper[1], products[1]),
                ];
                self.acc_upper_set(sums);
                self.b().ins().snarrow(sums[0], sums[1])
            }
            Op::Vabs => {
                let zero = self.zero(I16X8);
                let negative = self.b().ins().icmp(IntCC::SignedLessThan, s, zero);
                let nonzero = self.b().ins().icmp(IntCC::NotEqual, s, zero);
                let kept = self.b().ins().band(t, nonzero);
                let flipped = self.b().ins().bxor(kept, negative);
                // Less -1 where negative: wrapping into the accumulator, and clamped in the result.
                let low = self.b().ins().isub(flipped, negative);
                self.uset(LOW, low);
                self.b().ins().ssub_sat(flipped, negative)
            }
            Op::Vch | Op::Vcl | Op::Vcr => self.clip(op, s, t),
            Op::Vadd => self.add_with_carry(s, t, false),
            Op::Vsub => self.add_with_carry(s, t, true),
            Op::Vaddc => {
                let sum = self.b().ins().iadd(s, t);
                let carry = self.b().ins().icmp(IntCC::UnsignedLessThan, sum, s);
                let zero = self.zero(I16X8);
                self.uset(LOW, sum);
                self.uset(CARRY, carry);
                self.uset(UNEQUAL, zero);
                sum
            }
            Op::Vsubc => {
                let difference = self.b().ins().isub(s, t);
                let carry = self.b().ins().icmp(IntCC::UnsignedLessThan, s, t);
                let unequal = self.b().ins().icmp(IntCC::NotEqual, s, t);
                self.uset(LOW, difference);
                self.uset(CARRY, carry);
                self.uset(UNEQUAL, unequal);
                difference
            }
            Op::Vand | Op::Vnand | Op::Vor | Op::Vnor | Op::Vxor | Op::Vnxor => {
                let value = match op {
                    Op::Vand | Op::Vnand => self.b().ins().band(s, t),
                    Op::Vor | Op::Vnor => self.b().ins().bor(s, t),
                    _ => self.b().ins().bxor(s, t),
                };
                let value = if matches!(op, Op::Vnand | Op::Vnor | Op::Vnxor) {
                    self.b().ins().bnot(value)
                } else {
                    value
                };
                self.uset(LOW, value);
                value
            }
            Op::Vmrg => {
                let compare = self.uget(COMPARE);
                let value = self.b().ins().bitselect(compare, s, t);
                let zero = self.zero(I16X8);
                self.uset(LOW, value);
                self.uset(CARRY, zero);
                self.uset(UNEQUAL, zero);
                value
            }
            Op::Vsar => match element {
                8 => self.uget(HIGH),
                9 => self.uget(MID),
                10 => self.uget(LOW),
                _ => self.zero(I16X8),
            },
            _ => {
                // VLT, VEQ, VNE and VGE.
                let (carry, unequal) = (self.uget(CARRY), self.uget(UNEQUAL));
                let equal = self.b().ins().icmp(IntCC::Equal, s, t);
                let compare = match op {
                    Op::Vlt => {
                        let less = self.b().ins().icmp(IntCC::SignedLessThan, s, t);
                        let both = self.b().ins().band(carry, unequal);
                        let both = self.b().ins().band(equal, both);
                        self.b().ins().bor(less, both)
                    }
                    Op::Veq => self.b().ins().band_not(equal, unequal),
                    Op::Vne => {
                        let different = self.b().ins().bnot(equal);
                        self.b().ins().bor(different, unequal)
                    }
                    _ => {
                        let greater = self.b().ins().icmp(IntCC::SignedGreaterThan, s, t);
                        let both = self.b().ins().band(carry, unequal);
                        let not_both = self.b().ins().band_not(equal, both);
                        self.b().ins().bor(greater, not_both)
                    }
                };
                let value = self.b().ins().bitselect(compare, s, t);
                let zero = self.zero(I16X8);
                self.uset(COMPARE, compare);
                self.uset(LOW, value);
                self.uset(GREATER, zero);
                self.uset(CARRY, zero);
                self.uset(UNEQUAL, zero);
                value
            }
        };
        self.vset(vd, result);
        true
    }
}
