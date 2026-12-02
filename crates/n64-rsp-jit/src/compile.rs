//! Makes Cranelift's code for a run of steps. The scalar unit's instructions, loads and stores are machine code on the RSP's registers
//! and DMEM in memory, and all others call the interpreter. What each instruction does is the interpreter's (`n64-rsp`'s `execute`).

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlags, SigRef, Signature, Value, types};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use n64_rsp::decode::{Op, decode};
use n64_rsp::recompile::Planned;

pub(crate) const CTX_REGISTERS: i32 = 0;
pub(crate) const CTX_DMEM: i32 = 8;
pub(crate) const CTX_RSP: i32 = 16;
pub(crate) const CTX_EXECUTE: i32 = 24;
pub(crate) const CTX_STORE: i32 = 32;
pub(crate) const CTX_COPIED: i32 = 40;

const I32: types::Type = types::I32;
const I64: types::Type = types::I64;

fn flags() -> MemFlags {
    MemFlags::trusted()
}

/// The code's signature: the context and the budget, and the steps that ran.
pub(crate) fn signature(call_conv: CallConv) -> Signature {
    let mut signature = Signature::new(call_conv);
    signature.params.extend([AbiParam::new(I64), AbiParam::new(I64)]);
    signature.returns.push(AbiParam::new(I32));
    signature
}

/// What is used while the code is made.
struct Maker<'a> {
    b: FunctionBuilder<'a>,
    ctx: Value,
    registers: Value,
    dmem: Value,
    rsp: Value,
    helper: SigRef,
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
            _ => self.interpret(word),
        }
    }
}

/// Makes the code for these steps into `context`.
pub(crate) fn build(
    context: &mut Context,
    function_context: &mut FunctionBuilderContext,
    call_conv: CallConv,
    steps: &[Planned],
) {
    context.func.signature = signature(call_conv);
    let b = FunctionBuilder::new(&mut context.func, function_context);
    let mut m = Maker {
        b,
        ctx: Value::from_u32(0),
        registers: Value::from_u32(0),
        dmem: Value::from_u32(0),
        rsp: Value::from_u32(0),
        helper: SigRef::from_u32(0),
    };
    let entry = m.b.create_block();
    m.b.append_block_params_for_function_params(entry);
    m.b.switch_to_block(entry);
    let params = m.b.block_params(entry).to_vec();
    let (ctx, budget) = (params[0], params[1]);
    m.ctx = ctx;
    m.registers = m.b.ins().load(I64, flags(), ctx, CTX_REGISTERS);
    m.dmem = m.b.ins().load(I64, flags(), ctx, CTX_DMEM);
    m.rsp = m.b.ins().load(I64, flags(), ctx, CTX_RSP);
    let mut helper = Signature::new(call_conv);
    helper.params.extend([AbiParam::new(I64), AbiParam::new(I32)]);
    m.helper = m.b.import_signature(helper);
    let mut cycles = 0u64;
    for (n, step) in steps.iter().enumerate() {
        if n > 0 {
            // A further step runs only while the cycles before it are less than the budget.
            let before = m.b.ins().iconst(I64, cycles as i64);
            let done = m.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, before, budget);
            let exit = m.b.create_block();
            let next = m.b.create_block();
            m.b.ins().brif(done, exit, &[], next, &[]);
            m.b.switch_to_block(exit);
            let ran = m.b.ins().iconst(I32, n as i64);
            m.b.ins().return_(&[ran]);
            m.b.switch_to_block(next);
        }
        m.instruction(step.first);
        if let Some(second) = step.second {
            m.instruction(second);
        }
        cycles += u64::from(step.cycles);
    }
    let ran = m.b.ins().iconst(I32, steps.len() as i64);
    m.b.ins().return_(&[ran]);
    m.b.seal_all_blocks();
    m.b.finalize();
}
