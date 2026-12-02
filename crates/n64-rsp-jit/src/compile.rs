//! Makes Cranelift's code for a run of steps. The scalar unit's instructions, loads and stores are machine code on the RSP's registers
//! and DMEM in memory, and all others call the interpreter. What each instruction does is the interpreter's (`n64-rsp`'s `execute`).

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, ConstantData, Endianness, InstBuilder, JumpTableData, MemFlags, SigRef, Signature,
    Value, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use n64_rsp::decode::{Op, decode};
use n64_rsp::pipeline::Pipeline;
use n64_rsp::recompile::{End, Node};

pub(crate) const CTX_REGISTERS: i32 = 0;
pub(crate) const CTX_DMEM: i32 = 8;
pub(crate) const CTX_RSP: i32 = 16;
pub(crate) const CTX_EXECUTE: i32 = 24;
pub(crate) const CTX_STORE: i32 = 32;
pub(crate) const CTX_COPIED: i32 = 40;
pub(crate) const CTX_VECTOR: i32 = 48;
pub(crate) const CTX_ARRIVE: i32 = 56;
pub(crate) const CTX_ELAPSED: i32 = 64;
pub(crate) const CTX_UNSEEN: i32 = 72;
pub(crate) const CTX_TARGET: i32 = 76;
pub(crate) const CTX_TABLE: i32 = 80;
pub(crate) const CTX_REGION: i32 = 88;

const I16X8: types::Type = types::I16X8;
const I32X4: types::Type = types::I32X4;
const I8X16: types::Type = types::I8X16;

/// Offsets in [`n64_rsp::vector::Vector`].
const R: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, r) as i32;
const HIGH: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, high) as i32;
const MID: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, mid) as i32;
const LOW: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, low) as i32;
const UNEQUAL: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, unequal) as i32;
const CARRY: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, carry) as i32;
const GREATER: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, greater) as i32;
const COMPARE: i32 = std::mem::offset_of!(n64_rsp::vector::Vector, compare) as i32;

const _: () = assert!(std::mem::size_of::<n64_rsp::vector::Lanes>() == 16);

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

const I32: types::Type = types::I32;
const I64: types::Type = types::I64;

fn flags() -> MemFlags {
    MemFlags::trusted()
}

/// The code's signature: the context and the budget, and the steps that ran.
pub(crate) fn signature() -> Signature {
    let mut signature = Signature::new(CallConv::Tail);
    signature.params.extend([
        AbiParam::new(I64),
        AbiParam::new(I64),
        AbiParam::new(I32),
        AbiParam::new(I64),
        AbiParam::new(I32),
    ]);
    signature.returns.push(AbiParam::new(I32));
    signature
}

/// The trampoline's signature, which Rust calls: the context, the budget, the entry and the code.
pub(crate) fn trampoline_signature(call_conv: CallConv) -> Signature {
    let mut signature = Signature::new(call_conv);
    signature.params.extend([
        AbiParam::new(I64),
        AbiParam::new(I64),
        AbiParam::new(I32),
        AbiParam::new(I64),
    ]);
    signature.returns.push(AbiParam::new(I32));
    signature
}

/// Makes the trampoline, which calls code of a region from Rust's calling convention.
pub(crate) fn build_trampoline(
    context: &mut Context,
    function_context: &mut FunctionBuilderContext,
    call_conv: CallConv,
) {
    context.func.signature = trampoline_signature(call_conv);
    let mut b = FunctionBuilder::new(&mut context.func, function_context);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let params = b.block_params(entry).to_vec();
    let region = b.import_signature(signature());
    let zero64 = b.ins().iconst(I64, 0);
    let zero32 = b.ins().iconst(I32, 0);
    let call = b.ins().call_indirect(
        region,
        params[3],
        &[params[0], params[1], params[2], zero64, zero32],
    );
    let exit = b.inst_results(call)[0];
    b.ins().return_(&[exit]);
    b.seal_all_blocks();
    b.finalize();
}

/// An entry of the table by address that compiled code chains through (`lib.rs`'s `Slot`): the pipeline's number, the entry, the code.
pub(crate) const SLOT_ID: i32 = 0;
pub(crate) const SLOT_ENTRY: i32 = 4;
pub(crate) const SLOT_CODE: i32 = 8;
pub(crate) const SLOT_SIZE: i64 = 16;

/// What is used while the code is made.
struct Maker<'a> {
    b: FunctionBuilder<'a>,
    ctx: Value,
    registers: Value,
    dmem: Value,
    rsp: Value,
    vector: Value,
    helper: SigRef,
    region_signature: SigRef,
    budget: Value,
}

impl Maker<'_> {
    fn get(&mut self, number: u32) -> Value {
        if number == 0 {
            self.b.ins().iconst(I32, 0)
        } else {
            self.b.ins().load(I32, flags(), self.registers, (number * 4) as i32)
        }
    }

    fn set(&mut self, number: u32, value: Value) {
        if number != 0 {
            self.b.ins().store(flags(), value, self.registers, (number * 4) as i32);
        }
    }

    /// The host address of a byte of DMEM: the address wraps at 4 KB.
    fn byte_address(&mut self, address: Value, offset: i64) -> Value {
        let address = self.b.ins().iadd_imm(address, offset);
        let address = self.b.ins().band_imm(address, 0xfff);
        let address = self.b.ins().uextend(I64, address);
        self.b.ins().iadd(self.dmem, address)
    }

    /// `bytes` bytes from an address on, the first one on top.
    fn read(&mut self, address: Value, bytes: i64) -> Value {
        let mut value = self.b.ins().iconst(I32, 0);
        for n in 0..bytes {
            let at = self.byte_address(address, n);
            let byte = self.b.ins().uload8(I32, flags(), at, 0);
            let shifted = self.b.ins().ishl_imm(value, 8);
            value = self.b.ins().bor(shifted, byte);
        }
        value
    }

    /// Writes the lowest `bytes` bytes of a value, the first one on top, after telling a mark.
    fn write(&mut self, address: Value, value: Value, bytes: i64) {
        // As `Rsp::will_store`: the lines of the 40 bytes from the address's multiple of 16 on.
        let start = self.b.ins().band_imm(address, 0xff0);
        let first = self.b.ins().ushr_imm(start, 6);
        let end = self.b.ins().iadd_imm(start, 39);
        let end = self.b.ins().band_imm(end, 0xfff);
        let second = self.b.ins().ushr_imm(end, 6);
        let one = self.b.ins().iconst(I64, 1);
        let first = self.b.ins().uextend(I64, first);
        let second = self.b.ins().uextend(I64, second);
        let first = self.b.ins().ishl(one, first);
        let second = self.b.ins().ishl(one, second);
        let lines = self.b.ins().bor(first, second);
        let copied_at = self.b.ins().load(I64, flags(), self.ctx, CTX_COPIED);
        let copied = self.b.ins().load(I64, flags(), copied_at, 0);
        let have = self.b.ins().band(copied, lines);
        let missing = self.b.ins().icmp(IntCC::NotEqual, have, lines);
        let call = self.b.create_block();
        let after = self.b.create_block();
        self.b.ins().brif(missing, call, &[], after, &[]);
        self.b.switch_to_block(call);
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_STORE);
        self.b.ins().call_indirect(self.helper, function, &[self.rsp, address]);
        self.b.ins().jump(after, &[]);
        self.b.switch_to_block(after);
        for n in 0..bytes {
            let at = self.byte_address(address, n);
            let byte = self.b.ins().ushr_imm(value, 8 * (bytes - 1 - n));
            self.b.ins().istore8(flags(), byte, at, 0);
        }
    }

    /// The interpreter does this one.
    fn interpret(&mut self, word: u32) {
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_EXECUTE);
        let word = self.b.ins().iconst(I32, i64::from(word));
        self.b.ins().call_indirect(self.helper, function, &[self.rsp, word]);
    }

    fn lanes_flags() -> MemFlags {
        MemFlags::trusted()
    }

    fn little() -> MemFlags {
        MemFlags::new().with_endianness(Endianness::Little)
    }

    fn load_lanes(&mut self, offset: i32) -> Value {
        self.b.ins().load(I16X8, Self::lanes_flags(), self.vector, offset)
    }

    fn store_lanes(&mut self, offset: i32, value: Value) {
        self.b.ins().store(Self::lanes_flags(), value, self.vector, offset);
    }

    fn zero(&mut self, ty: types::Type) -> Value {
        let constant = self.b.func.dfg.constants.insert(ConstantData::from(vec![0u8; 16]));
        self.b.ins().vconst(ty, constant)
    }

    fn cast(&mut self, ty: types::Type, value: Value) -> Value {
        if self.b.func.dfg.value_type(value) == ty {
            value
        } else {
            self.b.ins().bitcast(ty, Self::little(), value)
        }
    }

    /// Bytes from two vectors (0 to 15 from the first, 16 to 31 from the second).
    fn shuffle(&mut self, a: Value, b: Value, bytes: [u8; 16], ty: types::Type) -> Value {
        let a = self.cast(I8X16, a);
        let b = self.cast(I8X16, b);
        let mask = self.b.func.dfg.immediates.push(ConstantData::from(bytes.to_vec()));
        let shuffled = self.b.ins().shuffle(a, b, mask);
        self.cast(ty, shuffled)
    }

    /// The lanes of 16 bits that an element field selects.
    fn select(&mut self, value: Value, element: u32) -> Value {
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
            Sign::Signed => (self.b.ins().swiden_low(value), self.b.ins().swiden_high(value)),
            Sign::Unsigned => (self.b.ins().uwiden_low(value), self.b.ins().uwiden_high(value)),
        }
    }

    /// The lowest 16 bits of each lane of two vectors of 32 bits, as one of 16.
    fn truncate(&mut self, low: Value, high: Value) -> Value {
        self.shuffle(low, high, [0, 1, 4, 5, 8, 9, 12, 13, 16, 17, 20, 21, 24, 25, 28, 29], I16X8)
    }

    /// The upper 16 bits of each lane.
    fn upper_halves(&mut self, low: Value, high: Value) -> Value {
        self.shuffle(low, high, [2, 3, 6, 7, 10, 11, 14, 15, 18, 19, 22, 23, 26, 27, 30, 31], I16X8)
    }

    /// Lanes of 32 bits made of a vector of upper halves and one of lower halves.
    fn join(&mut self, upper: Value, lower: Value) -> (Value, Value) {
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
        (low, high)
    }

    /// The accumulators' upper 32 bits.
    fn upper(&mut self, high: Value, mid: Value) -> [Value; 2] {
        let (low, high) = self.join(high, mid);
        [low, high]
    }

    /// 0 or all ones in each lane of 16 bits, from such lanes of 32.
    fn narrow_mask(&mut self, low: Value, high: Value) -> Value {
        self.truncate(low, high)
    }

    fn sshr32(&mut self, value: Value, amount: i64) -> Value {
        let amount = self.b.ins().iconst(I32, amount);
        self.b.ins().sshr(value, amount)
    }

    fn ishl32(&mut self, value: Value, amount: i64) -> Value {
        let amount = self.b.ins().iconst(I32, amount);
        self.b.ins().ishl(value, amount)
    }

    /// Multiplies and does what the multiplications of the vector unit do with the accumulators (`n64-rsp`'s `Vector`): `doubled` is twice
    /// the product, and `round` adds 0x4000 to the product before. `Accumulate::Add` adds the product to the 48 bits of each accumulator.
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
        let (s_low, s_high) = self.widen(vs, s);
        let (t_low, t_high) = self.widen(vt, t);
        let mut products = [self.b.ins().imul(s_low, t_low), self.b.ins().imul(s_high, t_high)];
        if round {
            let rounding = self.b.ins().iconst(I32, 0x4000);
            let rounding = self.b.ins().splat(I32X4, rounding);
            products = products.map(|product| self.b.ins().iadd(product, rounding));
        }
        // The 48 bits as the lower 32 and the sign in the upper 16.
        let lower32 =
            if doubled { products.map(|product| self.ishl32(product, 1)) } else { products };
        let sign = products.map(|product| self.sshr32(product, 31));
        let sign = self.narrow_mask(sign[0], sign[1]);
        let (low, mid, high) = match accumulate {
            Accumulate::Set => {
                let low = self.truncate(lower32[0], lower32[1]);
                let mid = self.upper_halves(lower32[0], lower32[1]);
                (low, mid, sign)
            }
            Accumulate::Add => {
                let (old_low, old_mid, old_high) =
                    (self.load_lanes(LOW), self.load_lanes(MID), self.load_lanes(HIGH));
                let old = self.join(old_mid, old_low);
                let sums =
                    [self.b.ins().iadd(old.0, lower32[0]), self.b.ins().iadd(old.1, lower32[1])];
                let carries = [
                    self.b.ins().icmp(IntCC::UnsignedLessThan, sums[0], old.0),
                    self.b.ins().icmp(IntCC::UnsignedLessThan, sums[1], old.1),
                ];
                let carry = self.narrow_mask(carries[0], carries[1]);
                let low = self.truncate(sums[0], sums[1]);
                let mid = self.upper_halves(sums[0], sums[1]);
                let high = self.b.ins().iadd(old_high, sign);
                let high = self.b.ins().isub(high, carry);
                (low, mid, high)
            }
        };
        self.store_lanes(LOW, low);
        self.store_lanes(MID, mid);
        self.store_lanes(HIGH, high);
        self.result(low, mid, high, out)
    }

    /// The result from the accumulators.
    fn result(&mut self, low: Value, mid: Value, high: Value, out: Out) -> Value {
        match out {
            Out::Low => low,
            Out::Mid => mid,
            Out::ClampMid => {
                let upper = self.upper(high, mid);
                self.b.ins().snarrow(upper[0], upper[1])
            }
            Out::ClampLow => {
                let upper = self.upper(high, mid);
                let fits = [0, 1].map(|n| {
                    let up = self.ishl32(upper[n], 16);
                    let back = self.sshr32(up, 16);
                    self.b.ins().icmp(IntCC::Equal, back, upper[n])
                });
                let fits = self.narrow_mask(fits[0], fits[1]);
                let negative = [0, 1].map(|n| self.sshr32(upper[n], 31));
                let negative = self.narrow_mask(negative[0], negative[1]);
                let instead = self.b.ins().bnot(negative);
                self.b.ins().bitselect(fits, low, instead)
            }
            Out::ClampUnsigned => {
                let upper = self.upper(high, mid);
                let limit = self.b.ins().iconst(I32, 0x7fff);
                let limit = self.b.ins().splat(I32X4, limit);
                let over =
                    [0, 1].map(|n| self.b.ins().icmp(IntCC::SignedGreaterThan, upper[n], limit));
                let over = self.narrow_mask(over[0], over[1]);
                let negative = [0, 1].map(|n| self.sshr32(upper[n], 31));
                let negative = self.narrow_mask(negative[0], negative[1]);
                let ones = self.b.ins().bor(mid, over);
                self.b.ins().band_not(ones, negative)
            }
        }
    }

    /// The products of the lanes as lanes of 32 bits, with these signs.
    fn products(&mut self, s: Value, t: Value, s_sign: Sign, t_sign: Sign) -> [Value; 2] {
        let (s_low, s_high) = self.widen(s, s_sign);
        let (t_low, t_high) = self.widen(t, t_sign);
        [self.b.ins().imul(s_low, t_low), self.b.ins().imul(s_high, t_high)]
    }

    /// A sum or difference with the carry, as VADD and VSUB do.
    fn add_with_carry(&mut self, vs: Value, vt: Value, subtract: bool) -> Value {
        let carry = self.load_lanes(CARRY);
        let (s, t, c) = (
            self.widen(vs, Sign::Signed),
            self.widen(vt, Sign::Signed),
            self.widen(carry, Sign::Signed),
        );
        let sums = [(s.0, t.0, c.0), (s.1, t.1, c.1)].map(|(s, t, c)| {
            if subtract {
                let difference = self.b.ins().isub(s, t);
                self.b.ins().iadd(difference, c)
            } else {
                let sum = self.b.ins().iadd(s, t);
                self.b.ins().isub(sum, c)
            }
        });
        let low = self.truncate(sums[0], sums[1]);
        self.store_lanes(LOW, low);
        let zero = self.zero(I16X8);
        self.store_lanes(CARRY, zero);
        self.store_lanes(UNEQUAL, zero);
        self.b.ins().snarrow(sums[0], sums[1])
    }

    /// A calculation of the vector unit as machine code, or `false` if it has none.
    fn vector(&mut self, op: Op, word: u32) -> bool {
        let (vt, vs, vd) = (word >> 16 & 31, word >> 11 & 31, word >> 6 & 31);
        let element = word >> 21 & 15;
        use Accumulate::{Add, Set};
        use Sign::{Signed as S, Unsigned as U};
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
        );
        if !native {
            return false;
        }
        let s = self.load_lanes(R + 16 * vs as i32);
        let t = self.load_lanes(R + 16 * vt as i32);
        let t = self.select(t, element);
        let result = match op {
            Op::Vmudl => {
                let products = self.products(s, t, Sign::Unsigned, Sign::Unsigned);
                let low = self.upper_halves(products[0], products[1]);
                let zero = self.zero(I16X8);
                self.store_lanes(LOW, low);
                self.store_lanes(MID, zero);
                self.store_lanes(HIGH, zero);
                low
            }
            Op::Vmadl => {
                // The product's upper half without a sign, added at the bottom of the accumulators.
                let products = self.products(s, t, Sign::Unsigned, Sign::Unsigned);
                let product = self.upper_halves(products[0], products[1]);
                let (old_low, old_mid, old_high) =
                    (self.load_lanes(LOW), self.load_lanes(MID), self.load_lanes(HIGH));
                let old = self.join(old_mid, old_low);
                let added = self.widen(product, Sign::Unsigned);
                let sums = [self.b.ins().iadd(old.0, added.0), self.b.ins().iadd(old.1, added.1)];
                let carries = [
                    self.b.ins().icmp(IntCC::UnsignedLessThan, sums[0], old.0),
                    self.b.ins().icmp(IntCC::UnsignedLessThan, sums[1], old.1),
                ];
                let carry = self.narrow_mask(carries[0], carries[1]);
                let low = self.truncate(sums[0], sums[1]);
                let mid = self.upper_halves(sums[0], sums[1]);
                let high = self.b.ins().isub(old_high, carry);
                self.store_lanes(LOW, low);
                self.store_lanes(MID, mid);
                self.store_lanes(HIGH, high);
                self.result(low, mid, high, Out::ClampLow)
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
                let products = self.products(s, t, Sign::Signed, Sign::Signed);
                let mid = self.truncate(products[0], products[1]);
                let high = self.upper_halves(products[0], products[1]);
                let zero = self.zero(I16X8);
                self.store_lanes(LOW, zero);
                self.store_lanes(MID, mid);
                self.store_lanes(HIGH, high);
                self.result(zero, mid, high, Out::ClampMid)
            }
            Op::Vmadh => {
                // The product is added to the upper 32 bits.
                let (s32, t32) = (self.widen(s, Sign::Signed), self.widen(t, Sign::Signed));
                let products = [self.b.ins().imul(s32.0, t32.0), self.b.ins().imul(s32.1, t32.1)];
                let (old_mid, old_high) = (self.load_lanes(MID), self.load_lanes(HIGH));
                let upper = self.upper(old_high, old_mid);
                let sums = [
                    self.b.ins().iadd(upper[0], products[0]),
                    self.b.ins().iadd(upper[1], products[1]),
                ];
                let mid = self.truncate(sums[0], sums[1]);
                let high = self.upper_halves(sums[0], sums[1]);
                self.store_lanes(MID, mid);
                self.store_lanes(HIGH, high);
                self.b.ins().snarrow(sums[0], sums[1])
            }
            Op::Vadd => self.add_with_carry(s, t, false),
            Op::Vsub => self.add_with_carry(s, t, true),
            Op::Vaddc => {
                let sum = self.b.ins().iadd(s, t);
                let carry = self.b.ins().icmp(IntCC::UnsignedLessThan, sum, s);
                let zero = self.zero(I16X8);
                self.store_lanes(LOW, sum);
                self.store_lanes(CARRY, carry);
                self.store_lanes(UNEQUAL, zero);
                sum
            }
            Op::Vsubc => {
                let difference = self.b.ins().isub(s, t);
                let carry = self.b.ins().icmp(IntCC::UnsignedLessThan, s, t);
                let unequal = self.b.ins().icmp(IntCC::NotEqual, s, t);
                self.store_lanes(LOW, difference);
                self.store_lanes(CARRY, carry);
                self.store_lanes(UNEQUAL, unequal);
                difference
            }
            Op::Vand | Op::Vnand | Op::Vor | Op::Vnor | Op::Vxor | Op::Vnxor => {
                let value = match op {
                    Op::Vand | Op::Vnand => self.b.ins().band(s, t),
                    Op::Vor | Op::Vnor => self.b.ins().bor(s, t),
                    _ => self.b.ins().bxor(s, t),
                };
                let value = if matches!(op, Op::Vnand | Op::Vnor | Op::Vnxor) {
                    self.b.ins().bnot(value)
                } else {
                    value
                };
                self.store_lanes(LOW, value);
                value
            }
            Op::Vmrg => {
                let compare = self.load_lanes(COMPARE);
                let value = self.b.ins().bitselect(compare, s, t);
                let zero = self.zero(I16X8);
                self.store_lanes(LOW, value);
                self.store_lanes(CARRY, zero);
                self.store_lanes(UNEQUAL, zero);
                value
            }
            Op::Vsar => match element {
                8 => self.load_lanes(HIGH),
                9 => self.load_lanes(MID),
                10 => self.load_lanes(LOW),
                _ => self.zero(I16X8),
            },
            Op::Vlt | Op::Veq | Op::Vne | Op::Vge => {
                let (carry, unequal) = (self.load_lanes(CARRY), self.load_lanes(UNEQUAL));
                let equal = self.b.ins().icmp(IntCC::Equal, s, t);
                let compare = match op {
                    Op::Vlt => {
                        let less = self.b.ins().icmp(IntCC::SignedLessThan, s, t);
                        let both = self.b.ins().band(carry, unequal);
                        let both = self.b.ins().band(equal, both);
                        self.b.ins().bor(less, both)
                    }
                    Op::Veq => self.b.ins().band_not(equal, unequal),
                    Op::Vne => {
                        let different = self.b.ins().bnot(equal);
                        self.b.ins().bor(different, unequal)
                    }
                    _ => {
                        let greater = self.b.ins().icmp(IntCC::SignedGreaterThan, s, t);
                        let both = self.b.ins().band(carry, unequal);
                        let not_both = self.b.ins().band_not(equal, both);
                        self.b.ins().bor(greater, not_both)
                    }
                };
                let value = self.b.ins().bitselect(compare, s, t);
                let zero = self.zero(I16X8);
                self.store_lanes(COMPARE, compare);
                self.store_lanes(LOW, value);
                self.store_lanes(GREATER, zero);
                self.store_lanes(CARRY, zero);
                self.store_lanes(UNEQUAL, zero);
                value
            }
            _ => unreachable!("only the ones above"),
        };
        self.store_lanes(R + 16 * vd as i32, result);
        true
    }

    /// One instruction.
    fn instruction(&mut self, word: u32) {
        let op = decode(word).op;
        let (rs, rt, rd) = (word >> 21 & 31, word >> 16 & 31, word >> 11 & 31);
        let sa = i64::from(word >> 6 & 31);
        let immediate = i64::from(word as u16 as i16);
        let unsigned = i64::from(word & 0xffff);
        macro_rules! three {
            ($f:ident) => {{
                let (s, t) = (self.get(rs), self.get(rt));
                let value = self.b.ins().$f(s, t);
                self.set(rd, value);
            }};
        }
        macro_rules! shift {
            ($f:ident) => {{
                let t = self.get(rt);
                let value = self.b.ins().$f(t, sa);
                self.set(rd, value);
            }};
        }
        macro_rules! shift_variable {
            ($f:ident) => {{
                let (s, t) = (self.get(rs), self.get(rt));
                let amount = self.b.ins().band_imm(s, 31);
                let value = self.b.ins().$f(t, amount);
                self.set(rd, value);
            }};
        }
        macro_rules! compare {
            ($cc:expr, $rhs:expr, $to:expr) => {{
                let s = self.get(rs);
                let t = $rhs;
                let flag = self.b.ins().icmp($cc, s, t);
                let value = self.b.ins().uextend(I32, flag);
                self.set($to, value);
            }};
        }
        macro_rules! immediate {
            ($f:ident, $value:expr) => {{
                let s = self.get(rs);
                let value = self.b.ins().$f(s, $value);
                self.set(rt, value);
            }};
        }
        macro_rules! load {
            ($bytes:literal, $signed:literal) => {{
                let s = self.get(rs);
                let address = self.b.ins().iadd_imm(s, immediate);
                let mut value = self.read(address, $bytes);
                if $signed {
                    let shift = 32 - 8 * $bytes;
                    let up = self.b.ins().ishl_imm(value, shift);
                    value = self.b.ins().sshr_imm(up, shift);
                }
                self.set(rt, value);
            }};
        }
        macro_rules! store {
            ($bytes:literal) => {{
                let s = self.get(rs);
                let address = self.b.ins().iadd_imm(s, immediate);
                let value = self.get(rt);
                self.write(address, value, $bytes);
            }};
        }
        match op {
            Op::Stale | Op::Nothing | Op::Vnop => {}
            Op::Sll => shift!(ishl_imm),
            Op::Srl => shift!(ushr_imm),
            Op::Sra => shift!(sshr_imm),
            Op::Sllv => shift_variable!(ishl),
            Op::Srlv => shift_variable!(ushr),
            Op::Srav => shift_variable!(sshr),
            Op::Special => {
                let s = self.get(rs);
                let amount = self.b.ins().band_imm(s, 31);
                let value = self.b.ins().ushr(s, amount);
                self.set(rd, value);
            }
            Op::Addu => three!(iadd),
            Op::Subu => three!(isub),
            Op::And => three!(band),
            Op::Or => three!(bor),
            Op::Xor => three!(bxor),
            Op::Nor => {
                let (s, t) = (self.get(rs), self.get(rt));
                let value = self.b.ins().bor(s, t);
                let value = self.b.ins().bnot(value);
                self.set(rd, value);
            }
            Op::Slt => compare!(IntCC::SignedLessThan, self.get(rt), rd),
            Op::Sltu => compare!(IntCC::UnsignedLessThan, self.get(rt), rd),
            Op::Addiu => immediate!(iadd_imm, immediate),
            Op::Slti => compare!(IntCC::SignedLessThan, self.b.ins().iconst(I32, immediate), rt),
            Op::Sltiu => compare!(IntCC::UnsignedLessThan, self.b.ins().iconst(I32, immediate), rt),
            Op::Andi => immediate!(band_imm, unsigned),
            Op::Ori => immediate!(bor_imm, unsigned),
            Op::Xori => immediate!(bxor_imm, unsigned),
            Op::Lui => {
                let value = self.b.ins().iconst(I32, unsigned << 16);
                self.set(rt, value);
            }
            Op::Lb => load!(1, true),
            Op::Lbu => load!(1, false),
            Op::Lh => load!(2, true),
            Op::Lhu => load!(2, false),
            Op::Lw => load!(4, false),
            Op::Sb => store!(1),
            Op::Sh => store!(2),
            Op::Sw => store!(4),
            _ => {
                if !self.vector(op, word) {
                    self.interpret(word);
                }
            }
        }
    }
}

/// Where compiled code leaves, and what the RSP's state is then, but for the time and the count of instructions for loops that wait.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Exit {
    /// Before a step that is no delay slot.
    Before { pc: u16, pipeline: Pipeline },
    /// After a branch, before its delay slot. `target` is `None` for a jump to an address in a register, whose target is in the context.
    AfterBranch { slot: u16, pipeline: Pipeline, taken: bool, target: Option<u16> },
    /// After a delay slot. `pc` as `target` above.
    AfterSlot { pc: Option<u16>, pipeline: Pipeline, taken: bool },
}

/// What a branch instruction does in the code: its target, whether it is taken (a value of type I8), and the target if it is in a register.
struct Branch {
    taken: Value,
    target: Option<u16>,
    dynamic: Option<Value>,
}

impl Maker<'_> {
    /// The branch of a step, if it has one, as machine code: links, and whether it is taken.
    fn branch(&mut self, word: u32, pc: u16) -> Option<Branch> {
        let op = decode(word).op;
        let rs = word >> 21 & 31;
        let rt = word >> 16 & 31;
        let link = i64::from((u32::from(pc) + 8) & 0xfff);
        let relative = ((u32::from(pc) + 4).wrapping_add((word as u16 as i16 as i32 as u32) << 2)
            & 0xfff) as u16;
        let always = |m: &mut Self| m.b.ins().iconst(types::I8, 1);
        let compare = |m: &mut Self, cc: IntCC, rhs: Option<u32>| {
            let s = m.get(rs);
            let t = match rhs {
                Some(register) => m.get(register),
                None => m.b.ins().iconst(I32, 0),
            };
            m.b.ins().icmp(cc, s, t)
        };
        Some(match op {
            Op::J | Op::Jal => {
                if op == Op::Jal {
                    let value = self.b.ins().iconst(I32, link);
                    self.set(31, value);
                }
                Branch {
                    taken: always(self),
                    target: Some((word << 2 & 0xfff) as u16),
                    dynamic: None,
                }
            }
            Op::Jr | Op::Jalr => {
                let s = self.get(rs);
                let target = self.b.ins().band_imm(s, 0xfff);
                if op == Op::Jalr {
                    let value = self.b.ins().iconst(I32, link);
                    self.set(word >> 11 & 31, value);
                }
                Branch { taken: always(self), target: None, dynamic: Some(target) }
            }
            Op::Beq => Branch {
                taken: compare(self, IntCC::Equal, Some(rt)),
                target: Some(relative),
                dynamic: None,
            },
            Op::Bne => Branch {
                taken: compare(self, IntCC::NotEqual, Some(rt)),
                target: Some(relative),
                dynamic: None,
            },
            Op::Blez => Branch {
                taken: compare(self, IntCC::SignedLessThanOrEqual, None),
                target: Some(relative),
                dynamic: None,
            },
            Op::Bgtz => Branch {
                taken: compare(self, IntCC::SignedGreaterThan, None),
                target: Some(relative),
                dynamic: None,
            },
            Op::Bltz | Op::Bltzal => {
                let taken = compare(self, IntCC::SignedLessThan, None);
                if op == Op::Bltzal {
                    let value = self.b.ins().iconst(I32, link);
                    self.set(31, value);
                }
                Branch { taken, target: Some(relative), dynamic: None }
            }
            Op::Bgez | Op::Bgezal => {
                let taken = compare(self, IntCC::SignedGreaterThanOrEqual, None);
                if op == Op::Bgezal {
                    let value = self.b.ins().iconst(I32, link);
                    self.set(31, value);
                }
                Branch { taken, target: Some(relative), dynamic: None }
            }
            _ => return None,
        })
    }

    /// Leaves with this exit.
    fn leave(&mut self, exit: u32, vars: &Vars, dynamic: Option<Value>) {
        let elapsed = self.b.use_var(vars.elapsed);
        let unseen = self.b.use_var(vars.unseen);
        self.b.ins().store(flags(), elapsed, self.ctx, CTX_ELAPSED);
        self.b.ins().store(flags(), unseen, self.ctx, CTX_UNSEEN);
        if let Some(target) = dynamic {
            self.b.ins().store(flags(), target, self.ctx, CTX_TARGET);
        }
        let exit = self.b.ins().iconst(I32, i64::from(exit));
        self.b.ins().return_(&[exit]);
    }

    /// Goes on in other code that the table has for this address and pipeline, if the budget is not used up, or leaves.
    /// `pipelines` are the pipeline's numbers for a target at an even and an odd word (the same without a jump).
    fn chain(
        &mut self,
        exit: u32,
        vars: &Vars,
        pc: Value,
        pipelines: [u32; 2],
        dynamic: Option<Value>,
    ) {
        let elapsed = self.b.use_var(vars.elapsed);
        let unseen = self.b.use_var(vars.unseen);
        let done = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, elapsed, self.budget);
        let out = self.b.create_block();
        let look = self.b.create_block();
        self.b.ins().brif(done, out, &[], look, &[]);
        self.b.switch_to_block(look);
        let table = self.b.ins().load(I64, flags(), self.ctx, CTX_TABLE);
        let index = self.b.ins().ushr_imm(pc, 2);
        let index = self.b.ins().band_imm(index, 1023);
        let index = self.b.ins().uextend(I64, index);
        let offset = self.b.ins().imul_imm(index, SLOT_SIZE);
        let slot = self.b.ins().iadd(table, offset);
        let id = self.b.ins().load(I32, flags(), slot, SLOT_ID);
        let wanted = if pipelines[0] == pipelines[1] {
            self.b.ins().iconst(I32, i64::from(pipelines[0]))
        } else {
            let odd = self.b.ins().band_imm(pc, 4);
            let even_id = self.b.ins().iconst(I32, i64::from(pipelines[0]));
            let odd_id = self.b.ins().iconst(I32, i64::from(pipelines[1]));
            self.b.ins().select(odd, odd_id, even_id)
        };
        let same = self.b.ins().icmp(IntCC::Equal, id, wanted);
        let go = self.b.create_block();
        self.b.ins().brif(same, go, &[], out, &[]);
        self.b.switch_to_block(go);
        let entry = self.b.ins().load(I32, flags(), slot, SLOT_ENTRY);
        let code = self.b.ins().load(I64, flags(), slot, SLOT_CODE);
        self.b.ins().return_call_indirect(
            self.region_signature,
            code,
            &[self.ctx, self.budget, entry, elapsed, unseen],
        );
        self.b.switch_to_block(out);
        self.leave(exit, vars, dynamic);
    }

    /// Leaves if the budget is used up. Gives the block after, where the code goes on.
    fn check(
        &mut self,
        vars: &Vars,
        budget: Value,
        exit: u32,
        dynamic: Option<Value>,
    ) -> cranelift_codegen::ir::Block {
        let elapsed = self.b.use_var(vars.elapsed);
        let done = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, elapsed, budget);
        let out = self.b.create_block();
        let on = self.b.create_block();
        self.b.ins().brif(done, out, &[], on, &[]);
        self.b.switch_to_block(out);
        self.leave(exit, vars, dynamic);
        self.b.switch_to_block(on);
        on
    }

    fn add_time(&mut self, vars: &Vars, cycles: Value) {
        let elapsed = self.b.use_var(vars.elapsed);
        let elapsed = self.b.ins().iadd(elapsed, cycles);
        self.b.def_var(vars.elapsed, elapsed);
    }
}

/// The variables of the code.
struct Vars {
    elapsed: Variable,
    unseen: Variable,
}

/// Makes the code for a region into `context`, and gives its exits and its entries: where the code can start, by number, with the
/// pipeline there. Each place where it can leave before a step is one.
pub(crate) fn build(
    context: &mut Context,
    function_context: &mut FunctionBuilderContext,
    call_conv: CallConv,
    nodes: &[Node],
    region: u32,
    ids: &mut dyn FnMut(&Pipeline) -> u32,
) -> (Vec<Exit>, Vec<(u16, Pipeline)>) {
    context.func.signature = signature();
    let b = FunctionBuilder::new(&mut context.func, function_context);
    let mut m = Maker {
        b,
        ctx: Value::from_u32(0),
        registers: Value::from_u32(0),
        dmem: Value::from_u32(0),
        rsp: Value::from_u32(0),
        vector: Value::from_u32(0),
        helper: SigRef::from_u32(0),
        region_signature: SigRef::from_u32(0),
        budget: Value::from_u32(0),
    };
    let mut exits = Vec::new();
    let exit = |exits: &mut Vec<Exit>, e: Exit| {
        exits.push(e);
        (exits.len() - 1) as u32
    };
    let entry = m.b.create_block();
    m.b.append_block_params_for_function_params(entry);
    m.b.switch_to_block(entry);
    let params = m.b.block_params(entry).to_vec();
    let (ctx, budget, start, elapsed_in, unseen_in) =
        (params[0], params[1], params[2], params[3], params[4]);
    m.budget = budget;
    m.region_signature = m.b.import_signature(signature());
    let region_number = m.b.ins().iconst(I32, i64::from(region));
    m.b.ins().store(flags(), region_number, ctx, CTX_REGION);
    m.ctx = ctx;
    m.registers = m.b.ins().load(I64, flags(), ctx, CTX_REGISTERS);
    m.dmem = m.b.ins().load(I64, flags(), ctx, CTX_DMEM);
    m.rsp = m.b.ins().load(I64, flags(), ctx, CTX_RSP);
    m.vector = m.b.ins().load(I64, flags(), ctx, CTX_VECTOR);
    let mut helper = Signature::new(call_conv);
    helper.params.extend([AbiParam::new(I64), AbiParam::new(I32)]);
    m.helper = m.b.import_signature(helper);
    let mut arrive = Signature::new(call_conv);
    arrive.params.extend([AbiParam::new(I64), AbiParam::new(I32)]);
    arrive.returns.push(AbiParam::new(I64));
    let arrive = m.b.import_signature(arrive);
    let vars = Vars { elapsed: m.b.declare_var(I64), unseen: m.b.declare_var(I32) };
    let zero32 = m.b.ins().iconst(I32, 0);
    m.b.def_var(vars.elapsed, elapsed_in);
    m.b.def_var(vars.unseen, unseen_in);
    // Each node has a block that checks the budget first, and one for its first step, which the entry jumps to.
    let checked: Vec<_> = nodes.iter().map(|_| m.b.create_block()).collect();
    let bodies: Vec<_> = nodes.iter().map(|_| m.b.create_block()).collect();
    let dispatch = m.b.create_block();
    m.b.ins().jump(dispatch, &[]);
    let mut entries: Vec<(u16, Pipeline, cranelift_codegen::ir::Block)> = Vec::new();
    for (k, node) in nodes.iter().enumerate() {
        m.b.switch_to_block(checked[k]);
        let before = exit(&mut exits, Exit::Before { pc: node.pc, pipeline: node.entry });
        m.check(&vars, budget, before, None);
        m.b.ins().jump(bodies[k], &[]);
        m.b.switch_to_block(bodies[k]);
        entries.push((node.pc, node.entry, bodies[k]));
        let branching = matches!(node.end, End::Branch { .. });
        // The steps before the branch's, and the branch's.
        let plain = match node.end {
            End::Branch { delay: true, .. } => node.steps.len() - 2,
            End::Branch { delay: false, .. } => node.steps.len() - 1,
            _ => node.steps.len(),
        };
        for (i, step) in node.steps[..plain].iter().enumerate() {
            if i > 0 {
                let pipeline = node.steps[i - 1].after;
                let before = exit(&mut exits, Exit::Before { pc: step.pc, pipeline });
                let on = m.check(&vars, budget, before, None);
                entries.push((step.pc, pipeline, on));
            }
            m.instruction(step.first);
            if let Some(second) = step.second {
                m.instruction(second);
            }
            let cycles = m.b.ins().iconst(I64, i64::from(step.cycles));
            m.add_time(&vars, cycles);
            if step.unseen != 0 {
                let unseen = m.b.use_var(vars.unseen);
                let unseen = m.b.ins().iadd_imm(unseen, i64::from(step.unseen));
                m.b.def_var(vars.unseen, unseen);
            }
        }
        if !branching {
            match node.end {
                End::Fall(next) => {
                    m.b.ins().jump(checked[next], &[]);
                }
                _ => {
                    let (pc, pipeline) = node.steps.last().map_or((node.pc, node.entry), |last| {
                        (
                            ((u32::from(last.pc) + if last.second.is_some() { 8 } else { 4 })
                                & 0xfff) as u16,
                            last.after,
                        )
                    });
                    let leave = exit(&mut exits, Exit::Before { pc, pipeline });
                    let id = ids(&pipeline);
                    let pc_value = m.b.ins().iconst(I32, i64::from(pc));
                    m.chain(leave, &vars, pc_value, [id, id], None);
                }
            }
            continue;
        }
        let End::Branch { delay, taken: taken_node, not_taken: not_taken_node } = node.end else {
            unreachable!()
        };
        // The branch's step.
        let step = node.steps[plain];
        if plain > 0 {
            let pipeline = node.steps[plain - 1].after;
            let before = exit(&mut exits, Exit::Before { pc: step.pc, pipeline });
            let on = m.check(&vars, budget, before, None);
            entries.push((step.pc, pipeline, on));
        }
        let mut branch = None;
        for (n, word) in [Some(step.first), step.second].into_iter().flatten().enumerate() {
            let pc = ((u32::from(step.pc) + 4 * n as u32) & 0xfff) as u16;
            match m.branch(word, pc) {
                Some(found) => branch = Some(found),
                None => m.instruction(word),
            }
        }
        let branch = branch.expect("a step that ends a node with a branch has one");
        let cycles = m.b.ins().iconst(I64, i64::from(step.cycles));
        m.add_time(&vars, cycles);
        if step.unseen != 0 {
            let unseen = m.b.use_var(vars.unseen);
            let unseen = m.b.ins().iadd_imm(unseen, i64::from(step.unseen));
            m.b.def_var(vars.unseen, unseen);
        }
        let slot_pc =
            ((u32::from(step.pc) + if step.second.is_some() { 8 } else { 4 }) & 0xfff) as u16;
        let after_taken = exit(
            &mut exits,
            Exit::AfterBranch {
                slot: slot_pc,
                pipeline: step.after,
                taken: true,
                target: branch.target,
            },
        );
        let after_not_taken = exit(
            &mut exits,
            Exit::AfterBranch {
                slot: slot_pc,
                pipeline: step.after,
                taken: false,
                target: branch.target,
            },
        );
        // A branch back that is taken: what the interpreter does for loops that wait.
        let backward = match (branch.target, branch.dynamic) {
            (Some(target), _) => {
                if target < slot_pc {
                    Some(branch.taken)
                } else {
                    None
                }
            }
            (None, Some(target)) => {
                let slot = m.b.ins().iconst(I32, i64::from(slot_pc));
                Some(m.b.ins().icmp(IntCC::UnsignedLessThan, target, slot))
            }
            _ => None,
        };
        if let Some(backward) = backward {
            let call = m.b.create_block();
            let on = m.b.create_block();
            m.b.ins().brif(backward, call, &[], on, &[]);
            m.b.switch_to_block(call);
            let elapsed = m.b.use_var(vars.elapsed);
            let unseen = m.b.use_var(vars.unseen);
            m.b.ins().store(flags(), elapsed, ctx, CTX_ELAPSED);
            m.b.ins().store(flags(), unseen, ctx, CTX_UNSEEN);
            if let Some(target) = branch.dynamic {
                m.b.ins().store(flags(), target, ctx, CTX_TARGET);
            }
            let function = m.b.ins().load(I64, flags(), ctx, CTX_ARRIVE);
            let id = m.b.ins().iconst(I32, i64::from(after_taken));
            let call_inst = m.b.ins().call_indirect(arrive, function, &[ctx, id]);
            let elapsed = m.b.inst_results(call_inst)[0];
            m.b.def_var(vars.elapsed, elapsed);
            m.b.def_var(vars.unseen, zero32);
            m.b.ins().jump(on, &[]);
            m.b.switch_to_block(on);
        }
        if !delay {
            let out_taken = m.b.create_block();
            let out_not = m.b.create_block();
            m.b.ins().brif(branch.taken, out_taken, &[], out_not, &[]);
            m.b.switch_to_block(out_taken);
            m.leave(after_taken, &vars, branch.dynamic);
            m.b.switch_to_block(out_not);
            m.leave(after_not_taken, &vars, branch.dynamic);
            continue;
        }
        // The budget, before the delay slot.
        let elapsed = m.b.use_var(vars.elapsed);
        let done = m.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, elapsed, budget);
        let out = m.b.create_block();
        let slot = m.b.create_block();
        m.b.ins().brif(done, out, &[], slot, &[]);
        m.b.switch_to_block(out);
        let out_taken = m.b.create_block();
        let out_not = m.b.create_block();
        m.b.ins().brif(branch.taken, out_taken, &[], out_not, &[]);
        m.b.switch_to_block(out_taken);
        m.leave(after_taken, &vars, branch.dynamic);
        m.b.switch_to_block(out_not);
        m.leave(after_not_taken, &vars, branch.dynamic);
        // The delay slot.
        m.b.switch_to_block(slot);
        let slot_step = node.steps[plain + 1];
        m.instruction(slot_step.first);
        let taken = m.b.ins().uextend(I64, branch.taken);
        let cycles = m.b.ins().iadd_imm(taken, i64::from(slot_step.cycles));
        m.add_time(&vars, cycles);
        if slot_step.unseen != 0 {
            let unseen = m.b.use_var(vars.unseen);
            let unseen = m.b.ins().iadd_imm(unseen, i64::from(slot_step.unseen));
            m.b.def_var(vars.unseen, unseen);
        }
        let go_taken = m.b.create_block();
        let go_not = m.b.create_block();
        m.b.ins().brif(branch.taken, go_taken, &[], go_not, &[]);
        let after_slot = ((u32::from(slot_step.pc) + 4) & 0xfff) as u16;
        m.b.switch_to_block(go_taken);
        match taken_node {
            Some(next) => {
                m.b.ins().jump(checked[next], &[]);
            }
            None => {
                let leave = exit(
                    &mut exits,
                    Exit::AfterSlot { pc: branch.target, pipeline: slot_step.after, taken: true },
                );
                let pc_value = match (branch.target, branch.dynamic) {
                    (Some(target), _) => m.b.ins().iconst(I32, i64::from(target)),
                    (None, Some(dynamic)) => dynamic,
                    _ => unreachable!("a branch has a target"),
                };
                let pipelines = [ids(&slot_step.after.jumped(0)), ids(&slot_step.after.jumped(4))];
                m.chain(leave, &vars, pc_value, pipelines, branch.dynamic);
            }
        }
        m.b.switch_to_block(go_not);
        match not_taken_node {
            Some(next) => {
                m.b.ins().jump(checked[next], &[]);
            }
            None => {
                let leave = exit(
                    &mut exits,
                    Exit::AfterSlot {
                        pc: Some(after_slot),
                        pipeline: slot_step.after,
                        taken: false,
                    },
                );
                let id = ids(&slot_step.after);
                let pc_value = m.b.ins().iconst(I32, i64::from(after_slot));
                m.chain(leave, &vars, pc_value, [id, id], None);
            }
        }
    }
    // Where the code starts: its entry, by number.
    m.b.switch_to_block(dispatch);
    let calls: Vec<_> =
        entries.iter().map(|&(_, _, block)| m.b.func.dfg.block_call(block, &[])).collect();
    let default = m.b.func.dfg.block_call(bodies[0], &[]);
    let table = m.b.create_jump_table(JumpTableData::new(default, &calls));
    m.b.ins().br_table(start, table);
    m.b.seal_all_blocks();
    m.b.finalize();
    (exits, entries.into_iter().map(|(pc, pipeline, _)| (pc, pipeline)).collect())
}
