// What each scalar instruction, load, store and branch does here is that of the RSP of ares
// (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/interpreter.cpp, interpreter-ipu.cpp and interpreter-scc.cpp, as n64-rsp ports it,
// written again as Cranelift's IR.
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

//! **How a unit's function is made** from its [plan](crate::plan), with `n64-jit`'s [`Emit`]. What each instruction does is the
//! interpreter's (`n64-rsp`'s `execute`, `vector` and `transfer`), written again as Cranelift's IR; what is not written here calls the
//! interpreter for that one instruction ([`calls::EXECUTE`]).
//!
//! # A node
//! - **Its head** checks the time ([`Emit::begin_block`]): if no more than [`Node::before_last`] cycles are left, a step of it would start
//!   at or after the limit, so the unit leaves there ([`Stop::Limit`]) and the interpreter runs the steps that are left, each exactly.
//!   Otherwise all of its steps run.
//! - **Its body:** the steps, with the registers that they use in Cranelift's variables ([`Cache`]): each is read from the state once, and
//!   written back once, at the node's end and before a call that reads it. The vector unit is `i16x8`.
//! - **Its end** writes back what changed, adds the count of instructions for loops that wait, and ends the block for `n64-jit`
//!   ([`Emit::end_block`]) with the node's cycles, known when compiling: it goes on in the next node of the unit, or leaves with the key of
//!   where the program goes on. **The program counter and pipeline are not written:** the key has them, and `n64-jit` gives it to the
//!   front end after the exit (`FrontEnd::place`), which puts them into their fields.
//! - **A branch back that is taken** calls the interpreter's check for loops that wait first ([`calls::ARRIVE`]), or notes the place for
//!   it where that is all that the check would do.
//! - **A jump to an address in a register** goes on in a node of the unit that starts there with the same pipeline, through a table, or
//!   leaves.

use std::mem::offset_of;

use n64_jit::ir::{
    Block, FunctionBuilder, InstBuilder, IntCC, MemFlags, Switch, Type, Value, Variable, types,
};
use n64_jit::{Emit, Error, RegionId, Stop};
use n64_rsp::decode::{Instruction, Op};
use n64_rsp::vector::Vector;
use n64_rsp::{Rsp, Scalar};

use crate::calls;
use crate::key;
use crate::plan::{End, Node, Plan, Step, Target};

/// DMEM, the only region.
pub(crate) const DMEM: RegionId = RegionId(0);

pub(crate) const I8: Type = types::I8;
pub(crate) const I16: Type = types::I16;
pub(crate) const I32: Type = types::I32;
pub(crate) const I64: Type = types::I64;
pub(crate) const I16X8: Type = types::I16X8;
pub(crate) const I32X4: Type = types::I32X4;
pub(crate) const I8X16: Type = types::I8X16;

/// The accumulators' and flags' places in [`Cache`]'s list of the vector unit's other fields.
pub(crate) const HIGH: usize = 0;
pub(crate) const MID: usize = 1;
pub(crate) const LOW: usize = 2;
pub(crate) const UNEQUAL: usize = 3;
pub(crate) const CARRY: usize = 4;
pub(crate) const GREATER: usize = 5;
pub(crate) const COMPARE: usize = 6;
pub(crate) const EXTENSION: usize = 7;

/// Where those fields are in the state.
const UNIT_OFFSETS: [usize; 8] = {
    let v = offset_of!(Rsp, vector);
    [
        v + offset_of!(Vector, high),
        v + offset_of!(Vector, mid),
        v + offset_of!(Vector, low),
        v + offset_of!(Vector, unequal),
        v + offset_of!(Vector, carry),
        v + offset_of!(Vector, greater),
        v + offset_of!(Vector, compare),
        v + offset_of!(Vector, extension),
    ]
};

/// Where a scalar register is in the state.
const fn scalar_offset(n: u32) -> usize {
    offset_of!(Rsp, scalar) + offset_of!(Scalar, r) + 4 * (n as usize & 31)
}

const SCALAR_NEXT_PC: usize = offset_of!(Rsp, scalar) + offset_of!(Scalar, next_pc);
const SCALAR_DELAY: usize = offset_of!(Rsp, scalar) + offset_of!(Scalar, delay);

/// Where a vector register is in the state.
const fn vector_offset(n: u32) -> usize {
    offset_of!(Rsp, vector) + offset_of!(Vector, r) + 16 * (n as usize & 31)
}

/// **The registers that a node holds in Cranelift's values,** and which of them it changed. It is only for the code of one node: values
/// that it holds dominate where they are used, as a node's code only splits into paths that end apart.
#[derive(Clone, Copy, Default)]
pub(crate) struct Cache {
    scalar: [Option<Value>; 32],
    scalar_dirty: u32,
    vector: [Option<Value>; 32],
    vector_dirty: u32,
    unit: [Option<Value>; 8],
    unit_dirty: u8,
    /// Cached 32-bit joined `(HIGH << 16 | MID)` lanes `[low4, high4]` (I32X4).
    /// When `acc_upper_dirty` is true, any `None` entry in `unit[MID]`/`unit[HIGH]` is extracted lazily from `acc_upper`.
    pub(crate) acc_upper: Option<[Value; 2]>,
    pub(crate) acc_upper_dirty: bool,
    /// Cached 32-bit joined `(MID << 16 | LOW)` lanes `[low4, high4]` (I32X4).
    /// When `acc_lower_dirty` is true, any `None` entry in `unit[LOW]`/`unit[MID]` is extracted lazily from `acc_lower`.
    pub(crate) acc_lower: Option<[Value; 2]>,
    pub(crate) acc_lower_dirty: bool,
    /// Instructions with `UNSEEN` that were not counted in the state yet.
    unseen: u32,
    /// Whether `Gen::copied_inv` holds `!rsp.copied` for the current node.
    has_copied: bool,
}

/// The code of one unit as it is made: the emitter, the registers that the current node holds, and three variables.
pub(crate) struct Gen<'e, 'a> {
    pub(crate) e: &'e mut Emit<'a>,
    pub(crate) c: Cache,
    /// A value of 32 bits that two paths make.
    merge: Variable,
    /// A vector register that two paths make.
    pub(crate) vmerge: Variable,
    /// Cached `!rsp.copied` within the current node (refreshed in `will_store`'s cold path).
    copied_inv: Variable,
    /// The address of the instruction that is being compiled.
    pc: u16,
}

impl<'a> Gen<'_, 'a> {
    /// The builder, for arithmetic.
    pub(crate) fn b(&mut self) -> &mut FunctionBuilder<'a> {
        self.e.builder()
    }

    /// A 32-bit constant.
    pub(crate) fn u32(&mut self, value: u32) -> Value {
        self.b().ins().iconst(I32, i64::from(value))
    }

    /// A 64-bit constant.
    pub(crate) fn u64(&mut self, value: u64) -> Value {
        self.b().ins().iconst(I64, value.cast_signed())
    }

    /// A scalar register.
    pub(crate) fn get(&mut self, n: u32) -> Value {
        let n = n & 31;
        if n == 0 {
            return self.u32(0);
        }
        if let Some(value) = self.c.scalar[n as usize] {
            return value;
        }
        let value = self.e.load_state(I32, scalar_offset(n));
        self.c.scalar[n as usize] = Some(value);
        value
    }

    /// Writes a scalar register; register 0 stays 0.
    pub(crate) fn set(&mut self, n: u32, value: Value) {
        let n = n & 31;
        if n != 0 {
            self.c.scalar[n as usize] = Some(value);
            self.c.scalar_dirty |= 1 << n;
        }
    }

    /// A vector register.
    pub(crate) fn vget(&mut self, n: u32) -> Value {
        let n = n & 31;
        if let Some(value) = self.c.vector[n as usize] {
            return value;
        }
        let value = self.e.load_state(I16X8, vector_offset(n));
        self.c.vector[n as usize] = Some(value);
        value
    }

    /// Writes a vector register.
    pub(crate) fn vset(&mut self, n: u32, value: Value) {
        let n = n & 31;
        self.c.vector[n as usize] = Some(value);
        self.c.vector_dirty |= 1 << n;
    }

    /// One of the accumulators or flags ([`HIGH`] and the others).
    pub(crate) fn uget(&mut self, field: usize) -> Value {
        if let Some(value) = self.c.unit[field] {
            return value;
        }
        if self.c.acc_upper_dirty && (field == MID || field == HIGH) {
            let [u0, u1] = self.c.acc_upper.unwrap();
            let value =
                if field == MID { self.truncate(u0, u1) } else { self.upper_halves(u0, u1) };
            self.c.unit[field] = Some(value);
            self.c.unit_dirty |= 1 << field;
            return value;
        }
        if self.c.acc_lower_dirty && (field == LOW || field == MID) {
            let [l0, l1] = self.c.acc_lower.unwrap();
            let value =
                if field == LOW { self.truncate(l0, l1) } else { self.upper_halves(l0, l1) };
            self.c.unit[field] = Some(value);
            self.c.unit_dirty |= 1 << field;
            return value;
        }
        let value = self.e.load_state(I16X8, UNIT_OFFSETS[field]);
        self.c.unit[field] = Some(value);
        value
    }

    /// Writes one of them.
    pub(crate) fn uset(&mut self, field: usize, value: Value) {
        if field == MID || field == HIGH {
            if self.c.acc_upper_dirty {
                let other = if field == MID { HIGH } else { MID };
                if self.c.unit[other].is_none() {
                    let [u0, u1] = self.c.acc_upper.unwrap();
                    let kept = if other == MID {
                        self.truncate(u0, u1)
                    } else {
                        self.upper_halves(u0, u1)
                    };
                    self.c.unit[other] = Some(kept);
                    self.c.unit_dirty |= 1 << other;
                }
                self.c.acc_upper_dirty = false;
            }
            self.c.acc_upper = None;
        }
        if field == LOW || field == MID {
            if self.c.acc_lower_dirty {
                let other = if field == LOW { MID } else { LOW };
                if self.c.unit[other].is_none() {
                    let [l0, l1] = self.c.acc_lower.unwrap();
                    let kept = if other == LOW {
                        self.truncate(l0, l1)
                    } else {
                        self.upper_halves(l0, l1)
                    };
                    self.c.unit[other] = Some(kept);
                    self.c.unit_dirty |= 1 << other;
                }
                self.c.acc_lower_dirty = false;
            }
            self.c.acc_lower = None;
        }
        self.c.unit[field] = Some(value);
        self.c.unit_dirty |= 1 << field;
    }

    /// Materializes any unsplit lazy 32-bit accumulator halves into `self.c.unit`.
    fn materialize_acc(&mut self) {
        if self.c.acc_upper_dirty {
            let [u0, u1] = self.c.acc_upper.unwrap();
            self.c.acc_upper_dirty = false;
            if self.c.unit[MID].is_none() {
                self.c.unit[MID] = Some(self.truncate(u0, u1));
                self.c.unit_dirty |= 1 << MID;
            }
            if self.c.unit[HIGH].is_none() {
                self.c.unit[HIGH] = Some(self.upper_halves(u0, u1));
                self.c.unit_dirty |= 1 << HIGH;
            }
        }
        if self.c.acc_lower_dirty {
            let [l0, l1] = self.c.acc_lower.unwrap();
            self.c.acc_lower_dirty = false;
            if self.c.unit[LOW].is_none() {
                self.c.unit[LOW] = Some(self.truncate(l0, l1));
                self.c.unit_dirty |= 1 << LOW;
            }
            if self.c.unit[MID].is_none() {
                self.c.unit[MID] = Some(self.upper_halves(l0, l1));
                self.c.unit_dirty |= 1 << MID;
            }
        }
    }

    /// Reads `(HIGH << 16 | MID)` as two `I32X4` vectors, using the cached pair if available.
    pub(crate) fn acc_upper_get(&mut self) -> [Value; 2] {
        if let Some(upper) = self.c.acc_upper {
            return upper;
        }
        let mid = self.uget(MID);
        let high = self.uget(HIGH);
        let upper = self.join(high, mid);
        self.c.acc_upper = Some(upper);
        upper
    }

    /// Sets `(HIGH << 16 | MID)` lazily without splitting until `MID`/`HIGH` is read or flushed.
    pub(crate) fn acc_upper_set(&mut self, upper: [Value; 2]) {
        if self.c.acc_lower_dirty {
            if self.c.unit[LOW].is_none() {
                let [l0, l1] = self.c.acc_lower.unwrap();
                self.c.unit[LOW] = Some(self.truncate(l0, l1));
                self.c.unit_dirty |= 1 << LOW;
            }
            self.c.acc_lower_dirty = false;
        }
        self.c.acc_lower = None;
        self.c.unit[MID] = None;
        self.c.unit[HIGH] = None;
        self.c.acc_upper = Some(upper);
        self.c.acc_upper_dirty = true;
    }

    /// Reads `(MID << 16 | LOW)` as two `I32X4` vectors, using the cached pair if available.
    pub(crate) fn acc_lower_get(&mut self) -> [Value; 2] {
        if let Some(lower) = self.c.acc_lower {
            return lower;
        }
        let low = self.uget(LOW);
        let mid = self.uget(MID);
        let lower = self.join(mid, low);
        self.c.acc_lower = Some(lower);
        lower
    }

    /// Sets `(MID << 16 | LOW)` lazily without splitting until `LOW`/`MID` is read or flushed.
    pub(crate) fn acc_lower_set(&mut self, lower: [Value; 2]) {
        if self.c.acc_upper_dirty {
            if self.c.unit[HIGH].is_none() {
                let [u0, u1] = self.c.acc_upper.unwrap();
                self.c.unit[HIGH] = Some(self.upper_halves(u0, u1));
                self.c.unit_dirty |= 1 << HIGH;
            }
            self.c.acc_upper_dirty = false;
        }
        self.c.acc_upper = None;
        self.c.unit[LOW] = None;
        self.c.unit[MID] = None;
        self.c.acc_lower = Some(lower);
        self.c.acc_lower_dirty = true;
    }

    /// Writes back all that changed. The values stay.
    pub(crate) fn flush(&mut self) {
        self.materialize_acc();
        for n in 1..32 {
            if self.c.scalar_dirty & 1 << n != 0
                && let Some(value) = self.c.scalar[n]
            {
                self.e.store_state(scalar_offset(n as u32), value);
            }
            if self.c.vector_dirty & 1 << n != 0
                && let Some(value) = self.c.vector[n]
            {
                self.e.store_state(vector_offset(n as u32), value);
            }
        }
        if self.c.vector_dirty & 1 != 0
            && let Some(value) = self.c.vector[0]
        {
            self.e.store_state(vector_offset(0), value);
        }
        for (field, &offset) in UNIT_OFFSETS.iter().enumerate() {
            if self.c.unit_dirty & 1 << field != 0
                && let Some(value) = self.c.unit[field]
            {
                self.e.store_state(offset, value);
            }
        }
        self.c.scalar_dirty = 0;
        self.c.vector_dirty = 0;
        self.c.unit_dirty = 0;
    }

    /// Writes back one scalar register if it changed. Its value stays.
    pub(crate) fn flush_scalar(&mut self, n: u32) {
        let n = n & 31;
        if self.c.scalar_dirty & 1 << n != 0
            && let Some(value) = self.c.scalar[n as usize]
        {
            self.e.store_state(scalar_offset(n), value);
        }
        self.c.scalar_dirty &= !(1 << n);
    }

    /// A vector register as the state has it now, after a call that wrote it.
    pub(crate) fn vreload(&mut self, n: u32) -> Value {
        self.e.load_state(I16X8, vector_offset(n))
    }

    /// Writes back all that changed and holds nothing, before a call that can read and write any register.
    fn forget(&mut self) {
        self.flush();
        let unseen = self.c.unseen;
        self.c = Cache { unseen, ..Cache::default() };
    }

    /// Adds the instructions with `UNSEEN` to the state's count.
    fn sync_unseen(&mut self) {
        if self.c.unseen != 0 {
            let offset = Rsp::offsets().unseen;
            let count = self.e.load_state(I32, offset);
            let unseen = i64::from(self.c.unseen);
            let count = self.b().ins().iadd_imm(count, unseen);
            self.e.store_state(offset, count);
            self.c.unseen = 0;
        }
    }

    /// The flags for a bitcast of a vector to another shape. Cranelift wants its byte order said; the host is little-endian.
    pub(crate) fn little() -> MemFlags {
        let mut flags = MemFlags::new();
        let _ = flags.set_by_name("little");
        flags
    }

    // DMEM

    /// The index of an address in DMEM, for a region.
    pub(crate) fn index(&mut self, address: Value) -> Value {
        self.b().ins().uextend(I64, address)
    }

    /// A byte of DMEM, as 32 bits without a sign. The address wraps within DMEM.
    fn load_byte(&mut self, address: Value, plus: i64) -> Value {
        let address = if plus == 0 { address } else { self.b().ins().iadd_imm(address, plus) };
        let index = self.index(address);
        let byte = self.e.load_region(DMEM, I8, index);
        self.b().ins().uextend(I32, byte)
    }

    /// `bytes` bytes of DMEM from an address on, the first one on top, as 32 bits without a sign: one access when it is aligned, and
    /// byte by byte when not.
    fn read(&mut self, address: Value, bytes: u32) -> Value {
        if bytes == 1 {
            return self.load_byte(address, 0);
        }
        let ty = if bytes == 2 { I16 } else { I32 };
        let low = self.b().ins().band_imm(address, i64::from(bytes - 1));
        let (aligned, unaligned, join) =
            (self.b().create_block(), self.b().create_block(), self.b().create_block());
        self.b().ins().brif(low, unaligned, &[], aligned, &[]);
        self.b().switch_to_block(aligned);
        let index = self.index(address);
        let value = self.e.load_region(DMEM, ty, index);
        let value = self.b().ins().bswap(value);
        let value = if ty == I32 { value } else { self.b().ins().uextend(I32, value) };
        let merge = self.merge;
        self.b().def_var(merge, value);
        self.b().ins().jump(join, &[]);
        self.b().switch_to_block(unaligned);
        let mut value = self.u32(0);
        for n in 0..bytes {
            let byte = self.load_byte(address, i64::from(n));
            let shifted = self.b().ins().ishl_imm(value, 8);
            value = self.b().ins().bor(shifted, byte);
        }
        self.b().def_var(merge, value);
        self.b().ins().jump(join, &[]);
        self.b().switch_to_block(join);
        self.b().use_var(merge)
    }

    /// Tells a mark of a store at this address, if its lines were not copied yet (`Rsp::will_store`).
    pub(crate) fn will_store(&mut self, address: Value) {
        let copied_var = self.copied_inv;
        let copied_inv = if self.c.has_copied {
            self.b().use_var(copied_var)
        } else {
            let copied = self.e.load_state(I64, Rsp::offsets().copied);
            let inv = self.b().ins().bnot(copied);
            self.b().def_var(copied_var, inv);
            self.c.has_copied = true;
            inv
        };
        // `start = address & 0xff0`, `first = start >> 6`, `second = ((start + 39) & 0xfff) >> 6`.
        // When `address & 0x20 == 0` (`start & 0x30` is `0x00` or `0x10`), `second == first` (mask 1).
        // When `address & 0x20 != 0` (`start & 0x30` is `0x20` or `0x30`), `second == (first + 1) & 63` (mask 3).
        let b = self.b();
        let first = b.ins().ushr_imm(address, 6);
        let rot = b.ins().rotr(copied_inv, first);
        let bit5 = b.ins().ushr_imm(address, 4);
        let bit5 = b.ins().band_imm(bit5, 2);
        let mask32 = b.ins().bor_imm(bit5, 1);
        let mask = b.ins().uextend(I64, mask32);
        let missing = b.ins().band(rot, mask);
        let (call, after) = (b.create_block(), b.create_block());
        b.ins().brif(missing, call, &[], after, &[]);
        b.switch_to_block(call);
        let a = self.b().ins().uextend(I64, address);
        let zero = self.u64(0);
        self.e.call(calls::STORE, a, zero, None);
        let copied = self.e.load_state(I64, Rsp::offsets().copied);
        let inv = self.b().ins().bnot(copied);
        self.b().def_var(copied_var, inv);
        self.b().ins().jump(after, &[]);
        self.b().switch_to_block(after);
    }

    /// Writes the lowest `bytes` bytes of a value to DMEM, the first one on top, after telling a mark.
    fn write(&mut self, address: Value, value: Value, bytes: u32) {
        self.will_store(address);
        if bytes == 1 {
            let index = self.index(address);
            let byte = self.b().ins().ireduce(I8, value);
            self.e.store_region(DMEM, index, byte);
            return;
        }
        let low = self.b().ins().band_imm(address, i64::from(bytes - 1));
        let (aligned, unaligned, join) =
            (self.b().create_block(), self.b().create_block(), self.b().create_block());
        self.b().ins().brif(low, unaligned, &[], aligned, &[]);
        self.b().switch_to_block(aligned);
        let index = self.index(address);
        let narrow = if bytes == 2 { self.b().ins().ireduce(I16, value) } else { value };
        let swapped = self.b().ins().bswap(narrow);
        self.e.store_region(DMEM, index, swapped);
        self.b().ins().jump(join, &[]);
        self.b().switch_to_block(unaligned);
        for n in 0..bytes {
            let at = self.b().ins().iadd_imm(address, i64::from(n));
            let index = self.index(at);
            let shifted = self.b().ins().ushr_imm(value, i64::from(8 * (bytes - 1 - n)));
            let byte = self.b().ins().ireduce(I8, shifted);
            self.e.store_region(DMEM, index, byte);
        }
        self.b().ins().jump(join, &[]);
        self.b().switch_to_block(join);
    }

    /// The interpreter does this instruction: all that changed is written back first, and nothing is held after it.
    fn interpret(&mut self, word: u32) {
        self.forget();
        self.interpret_alone(word);
    }

    /// The interpreter does this instruction, with the registers that it uses already written back; the caller knows what it changes.
    pub(crate) fn interpret_alone(&mut self, word: u32) {
        let (word, pc) = (self.u64(u64::from(word)), self.u64(u64::from(self.pc)));
        self.e.call(calls::EXECUTE, word, pc, None);
        self.c.has_copied = false;
    }

    // Instructions

    /// **One instruction that is no branch** (and not one of [`crate::plan::is_contact`]).
    fn instruction(&mut self, instruction: &Instruction) {
        let word = instruction.word;
        let (rs, rt, rd) = (word >> 21 & 31, word >> 16 & 31, word >> 11 & 31);
        let sa = i64::from(word >> 6 & 31);
        let immediate = u32::from(word as u16).cast_signed() << 16 >> 16;
        let unsigned = i64::from(word & 0xffff);
        macro_rules! three {
            ($f:ident) => {{
                let (s, t) = (self.get(rs), self.get(rt));
                let value = self.b().ins().$f(s, t);
                self.set(rd, value);
            }};
        }
        macro_rules! shift {
            ($f:ident) => {{
                let t = self.get(rt);
                let value = self.b().ins().$f(t, sa);
                self.set(rd, value);
            }};
        }
        macro_rules! shift_variable {
            ($f:ident) => {{
                let (s, t) = (self.get(rs), self.get(rt));
                let amount = self.b().ins().band_imm(s, 31);
                let value = self.b().ins().$f(t, amount);
                self.set(rd, value);
            }};
        }
        macro_rules! compare {
            ($cc:expr, $t:expr, $to:expr) => {{
                let s = self.get(rs);
                let t = $t;
                let flag = self.b().ins().icmp($cc, s, t);
                let value = self.b().ins().uextend(I32, flag);
                self.set($to, value);
            }};
        }
        macro_rules! immediate {
            ($f:ident, $value:expr) => {{
                let s = self.get(rs);
                let value = self.b().ins().$f(s, $value);
                self.set(rt, value);
            }};
        }
        macro_rules! load {
            ($bytes:literal, $signed:literal) => {{
                let s = self.get(rs);
                let address = self.b().ins().iadd_imm(s, i64::from(immediate));
                let mut value = self.read(address, $bytes);
                if $signed {
                    let shift = 32 - 8 * $bytes;
                    let up = self.b().ins().ishl_imm(value, shift);
                    value = self.b().ins().sshr_imm(up, shift);
                }
                self.set(rt, value);
            }};
        }
        macro_rules! store {
            ($bytes:literal) => {{
                let s = self.get(rs);
                let address = self.b().ins().iadd_imm(s, i64::from(immediate));
                let value = self.get(rt);
                self.write(address, value, $bytes);
            }};
        }
        match instruction.op {
            Op::Stale | Op::Nothing | Op::Vnop => {}
            Op::Sll => shift!(ishl_imm),
            Op::Srl => shift!(ushr_imm),
            Op::Sra => shift!(sshr_imm),
            Op::Sllv => shift_variable!(ishl),
            Op::Srlv => shift_variable!(ushr),
            Op::Srav => shift_variable!(sshr),
            Op::Special => {
                let s = self.get(rs);
                let amount = self.b().ins().band_imm(s, 31);
                let value = self.b().ins().ushr(s, amount);
                self.set(rd, value);
            }
            Op::Addu => three!(iadd),
            Op::Subu => three!(isub),
            Op::And => three!(band),
            Op::Or => three!(bor),
            Op::Xor => three!(bxor),
            Op::Nor => {
                let (s, t) = (self.get(rs), self.get(rt));
                let value = self.b().ins().bor(s, t);
                let value = self.b().ins().bnot(value);
                self.set(rd, value);
            }
            Op::Slt => compare!(IntCC::SignedLessThan, self.get(rt), rd),
            Op::Sltu => compare!(IntCC::UnsignedLessThan, self.get(rt), rd),
            Op::Addiu => immediate!(iadd_imm, i64::from(immediate)),
            Op::Slti => compare!(IntCC::SignedLessThan, self.u32(immediate.cast_unsigned()), rt),
            Op::Sltiu => compare!(IntCC::UnsignedLessThan, self.u32(immediate.cast_unsigned()), rt),
            Op::Andi => immediate!(band_imm, unsigned),
            Op::Ori => immediate!(bor_imm, unsigned),
            Op::Xori => immediate!(bxor_imm, unsigned),
            Op::Lui => {
                let value = self.u32((word & 0xffff) << 16);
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
            Op::Mfc0 => {
                let (register, zero) = (self.u64(u64::from(rd & 7)), self.u64(0));
                let value = self.e.call(calls::READ, register, zero, None);
                let value = self.b().ins().ireduce(I32, value);
                self.set(rt, value);
            }
            Op::Mtc0 => {
                // Only 0, 1, 5, 6 and 7 come here; 5 and 6 do nothing.
                if matches!(rd & 15, 0 | 1 | 7) {
                    let register = self.u64(u64::from(rd & 15));
                    let t = self.get(rt);
                    let value = self.b().ins().uextend(I64, t);
                    self.e.call(calls::WRITE, register, value, None);
                }
            }
            op => {
                if !self.vector(op, word) && !self.transfer(op, word) && !self.lane_move(op, word) {
                    self.interpret(word);
                }
            }
        }
    }

    /// **A branch or jump:** links, and gives whether it is taken (`None`: always) and its target if that is in a register. It reads its
    /// registers before it links, as the interpreter does.
    fn branch(&mut self, instruction: &Instruction, pc: u16) -> (Option<Value>, Option<Value>) {
        let word = instruction.word;
        let (rs, rt) = (word >> 21 & 31, word >> 16 & 31);
        let link = (u32::from(pc) + 8) & 0xfff;
        let s = self.get(rs);
        let zero = self.u32(0);
        let compare = |g: &mut Self, cc: IntCC, t: Value| g.b().ins().icmp(cc, s, t);
        match instruction.op {
            Op::J => (None, None),
            Op::Jal => {
                let link = self.u32(link);
                self.set(31, link);
                (None, None)
            }
            Op::Jr | Op::Jalr => {
                let target = self.b().ins().band_imm(s, 0xfff);
                if instruction.op == Op::Jalr {
                    let link = self.u32(link);
                    self.set(word >> 11 & 31, link);
                }
                (None, Some(target))
            }
            Op::Beq => {
                let t = self.get(rt);
                (Some(compare(self, IntCC::Equal, t)), None)
            }
            Op::Bne => {
                let t = self.get(rt);
                (Some(compare(self, IntCC::NotEqual, t)), None)
            }
            Op::Blez => (Some(compare(self, IntCC::SignedLessThanOrEqual, zero)), None),
            Op::Bgtz => (Some(compare(self, IntCC::SignedGreaterThan, zero)), None),
            Op::Bltz | Op::Bltzal => {
                let taken = compare(self, IntCC::SignedLessThan, zero);
                if instruction.op == Op::Bltzal {
                    let link = self.u32(link);
                    self.set(31, link);
                }
                (Some(taken), None)
            }
            _ => {
                let taken = compare(self, IntCC::SignedGreaterThanOrEqual, zero);
                if instruction.op == Op::Bgezal {
                    let link = self.u32(link);
                    self.set(31, link);
                }
                (Some(taken), None)
            }
        }
    }

    /// The instructions of a step that is no branch.
    fn step(&mut self, step: &Step) {
        self.pc = step.pc;
        self.instruction(&step.first);
        if let Some(second) = &step.second {
            self.pc = (step.pc + 4) & 0xfff;
            self.instruction(second);
        }
        self.c.unseen += step.unseen;
    }
}

/// What a node's end needs to know.
struct Ending<'p> {
    plan: &'p Plan,
    heads: &'p [Block],
    node: &'p Node,
    /// Shared dispatch switch block for this `JR`/`JALR` node, emitted once after its tails.
    jump_table: Option<(u64, u64, Block)>,
}

impl Ending<'_> {
    /// The head of the node at a key, if the unit has one.
    fn head(&self, key: u64) -> Option<Block> {
        self.plan.by_key.get(&key).map(|&n| self.heads[n])
    }

    /// Returns this node's single `JR`/`JALR` dispatch switch block, creating it on first use.
    fn jump_table(&mut self, b: &mut FunctionBuilder<'_>, even: u64, odd: u64) -> Block {
        if let Some((_, _, table)) = self.jump_table {
            return table;
        }
        let table = b.create_block();
        self.jump_table = Some((even, odd, table));
        table
    }
}

/// **The end of a node after its branch:** the delay slot, what changed written back, and the end of the block. `taken` is whether the
/// branch was taken, `spent` the cycles that a call already spent, and `dynamic` the target in a register.
fn tail(
    g: &mut Gen<'_, '_>,
    end: &mut Ending<'_>,
    taken: bool,
    spent: u32,
    dynamic: Option<Value>,
) {
    let node = end.node;
    let slot = node.steps[node.steps.len() - 1];
    g.pc = slot.pc;
    g.instruction(&slot.first);
    g.c.unseen += slot.unseen;
    g.flush();
    g.sync_unseen();
    let cycles = node.cycles() + u32::from(taken) - spent;
    let End::Branch { target, .. } = node.end else { return };
    if !taken {
        let Some(next) = key::encode(slot.next_pc(), &slot.after) else { return };
        if let Some(then) = end.head(next) {
            g.e.end_block(cycles, next, Some(then));
        } else if end.plan.contacts.contains(&next) {
            g.e.end_block_stop(cycles, next, Stop::Contact);
        } else {
            g.e.end_block(cycles, next, None);
        }
        return;
    }
    match (target, dynamic) {
        (Target::Known(target), _) => {
            let Some(next) = key::encode(target, &slot.after.jumped(target)) else { return };
            if let Some(then) = end.head(next) {
                g.e.end_block(cycles, next, Some(then));
            } else if end.plan.contacts.contains(&next) {
                g.e.end_block_stop(cycles, next, Stop::Contact);
            } else {
                g.e.end_block(cycles, next, None);
            }
        }
        (Target::Register, Some(target)) => {
            // The key of the target: its address, with the pipeline after a jump to an even or an odd word.
            let keys = [0, 4].map(|word| key::encode(0, &slot.after.jumped(word)));
            let [Some(even), Some(odd)] = keys else { return };
            let next = jump_key(g, target, even, odd);
            let table = end.jump_table(g.b(), even, odd);
            g.e.end_block_to(cycles, next, Some(table));
        }
        (Target::Register, None) => {}
    }
}

/// Emits the shared `JR`/`JALR` dispatch switch for one node, if it used one. `target` was computed in `taken_block` and dominates `table`.
fn emit_jump_table(g: &mut Gen<'_, '_>, end: &Ending<'_>, target: Value) {
    let Some((even, odd, table)) = end.jump_table else {
        return;
    };
    g.b().switch_to_block(table);
    let mut switch = Switch::new();
    let mut contact_block = None;
    let mut in_switch = [0u64; 16];
    for (n, other) in end.plan.nodes.iter().enumerate() {
        let pc = (other.key & key::PC_MASK) as u16;
        let expected = if pc & 4 == 0 { even } else { odd };
        if other.key == (expected | u64::from(pc)) {
            switch.set_entry(u128::from(pc), end.heads[n]);
            let w = (pc >> 2) as usize;
            in_switch[w >> 6] |= 1u64 << (w & 63);
        }
    }
    if !g.e.lockstep() {
        for &contact_key in &end.plan.contacts {
            let pc = (contact_key & key::PC_MASK) as u16;
            let expected = if pc & 4 == 0 { even } else { odd };
            let w = (pc >> 2) as usize;
            if contact_key == (expected | u64::from(pc)) && (in_switch[w >> 6] >> (w & 63)) & 1 == 0
            {
                let block = *contact_block.get_or_insert_with(|| g.b().create_block());
                switch.set_entry(u128::from(pc), block);
                in_switch[w >> 6] |= 1u64 << (w & 63);
            }
        }
        for (chunk_idx, &bits) in end.plan.imem_contacts.iter().enumerate() {
            let mut rem = bits & !in_switch[chunk_idx];
            while rem != 0 {
                let bit = rem.trailing_zeros() as usize;
                rem &= rem - 1;
                let pc = ((chunk_idx * 64 + bit) * 4) as u16;
                let block = *contact_block.get_or_insert_with(|| g.b().create_block());
                switch.set_entry(u128::from(pc), block);
            }
        }
    }
    let otherwise = g.b().create_block();
    switch.emit(g.b(), target, otherwise);
    if let Some(block) = contact_block {
        g.b().switch_to_block(block);
        let next = jump_key(g, target, even, odd);
        g.e.exit(Stop::Contact, next);
    }
    g.b().switch_to_block(otherwise);
    let next = jump_key(g, target, even, odd);
    g.e.exit(Stop::Leave, next);
}

/// The key of a jump's target in a register, from the keys of the pipelines for an even and an odd word.
fn jump_key(g: &mut Gen<'_, '_>, target: Value, even: u64, odd: u64) -> Value {
    let b = g.b();
    let target = b.ins().uextend(I64, target);
    let word = b.ins().band_imm(target, 4);
    let even = b.ins().iconst(I64, even.cast_signed());
    let odd = b.ins().iconst(I64, odd.cast_signed());
    let rest = b.ins().select(word, odd, even);
    b.ins().bor(target, rest)
}

/// **After a branch back that was taken,** the check for loops that wait, and then the end of the node. All is written back first. Where
/// the check would only note this place ([`Rsp::arrive_compiled`] says when), the code does that itself; otherwise it calls the
/// interpreter's check ([`calls::ARRIVE`]), which spends the node's cycles up to the end of the step.
fn back(g: &mut Gen<'_, '_>, end: &mut Ending<'_>, target: Value, dynamic: Option<Value>) {
    let node = end.node;
    let branch = node.steps[node.steps.len() - 2];
    let slot = node.steps[node.steps.len() - 1];
    g.flush();
    g.sync_unseen();
    let Some(key) = key::encode(slot.pc, &branch.after) else {
        tail(g, end, true, 0, dynamic);
        return;
    };
    let o = Rsp::offsets();
    let known = g.e.load_state(I8, o.wait_known);
    let pc = g.e.load_state(I16, o.wait_pc);
    let next = g.e.load_state(I16, o.wait_next_pc);
    let count = g.e.load_state(I32, o.wait_count);
    let unseen = g.e.load_state(I32, o.unseen);
    let b = g.b();
    let target16 = b.ins().ireduce(I16, target);
    let same_pc = b.ins().icmp_imm(IntCC::Equal, pc, i64::from(slot.pc));
    let same_next = b.ins().icmp(IntCC::Equal, next, target16);
    let same_count = b.ins().icmp(IntCC::Equal, count, unseen);
    let known = b.ins().icmp_imm(IntCC::NotEqual, known, 0);
    let same = b.ins().band(known, same_pc);
    let same_too = b.ins().band(same_next, same_count);
    let same = b.ins().band(same, same_too);
    let (call, note) = (b.create_block(), b.create_block());
    b.ins().brif(same, call, &[], note, &[]);
    let saved = g.c;

    g.b().switch_to_block(call);
    let key = g.u64(key);
    let pending = g.u64(u64::from(node.before_last()) << 16);
    let wide = g.b().ins().uextend(I64, target);
    let packed = g.b().ins().bor(wide, pending);
    g.e.call(calls::ARRIVE, key, packed, Some(key::NONE));
    tail(g, end, true, node.before_last(), dynamic);
    g.c = saved;

    g.b().switch_to_block(note);
    let (yes, no) = (g.b().ins().iconst(I8, 1), g.b().ins().iconst(I8, 0));
    let slot_pc = g.b().ins().iconst(I16, i64::from(slot.pc));
    g.e.store_state(o.dpc_read, no);
    g.e.store_state(o.wait_known, yes);
    g.e.store_state(o.wait_pc, slot_pc);
    g.e.store_state(o.wait_next_pc, target16);
    g.e.store_state(o.wait_count, unseen);
    g.e.store_state(o.wait_copied, no);
    g.e.store_state(o.wait_proven, no);
    tail(g, end, true, 0, dynamic);
}

/// Exits right before a contact delay slot after a branch step (`End::BranchContact`).
/// When `taken` is true, sets `scalar.next_pc = target` and `scalar.delay = true` (which `Front::place` preserves).
fn branch_contact_exit(
    g: &mut Gen<'_, '_>,
    node: &Node,
    slot_key: u64,
    slot_pc: u16,
    taken: bool,
    target: Option<Value>,
) {
    g.flush();
    g.sync_unseen();
    let cycles = node.cycles();
    if !taken {
        g.e.end_block_stop(cycles, slot_key, Stop::Contact);
        return;
    }
    let Some(target) = target else {
        g.e.end_block_stop(cycles, slot_key, Stop::Contact);
        return;
    };
    let finish_delay = |g: &mut Gen<'_, '_>, target: Value| {
        let target16 = g.b().ins().ireduce(I16, target);
        let one = g.b().ins().iconst(I8, 1);
        g.e.store_state(SCALAR_NEXT_PC, target16);
        g.e.store_state(SCALAR_DELAY, one);
        g.e.end_block_stop(cycles, slot_key, Stop::Contact);
    };
    // Backward branch check for wait loops (same semantics as `back()`, stopping at the delay slot).
    let emit_back_contact = |g: &mut Gen<'_, '_>, target: Value| {
        let o = Rsp::offsets();
        let known = g.e.load_state(I8, o.wait_known);
        let pc = g.e.load_state(I16, o.wait_pc);
        let next = g.e.load_state(I16, o.wait_next_pc);
        let count = g.e.load_state(I32, o.wait_count);
        let unseen = g.e.load_state(I32, o.unseen);
        let b = g.b();
        let target16 = b.ins().ireduce(I16, target);
        let same_pc = b.ins().icmp_imm(IntCC::Equal, pc, i64::from(slot_pc));
        let same_next = b.ins().icmp(IntCC::Equal, next, target16);
        let same_count = b.ins().icmp(IntCC::Equal, count, unseen);
        let known = b.ins().icmp_imm(IntCC::NotEqual, known, 0);
        let same = b.ins().band(known, same_pc);
        let same_too = b.ins().band(same_next, same_count);
        let same = b.ins().band(same, same_too);
        let (call, note) = (b.create_block(), b.create_block());
        b.ins().brif(same, call, &[], note, &[]);

        g.b().switch_to_block(call);
        let key_val = g.u64(slot_key);
        let pending = g.u64(u64::from(cycles) << 16);
        let wide = g.b().ins().uextend(I64, target);
        let packed = g.b().ins().bor(wide, pending);
        g.e.call(calls::ARRIVE, key_val, packed, Some(key::NONE));
        let one = g.b().ins().iconst(I8, 1);
        g.e.store_state(SCALAR_DELAY, one);
        let stop = if g.e.lockstep() { Stop::Leave } else { Stop::Contact };
        g.e.exit_at(stop, key::NONE);

        g.b().switch_to_block(note);
        let (yes, no) = (g.b().ins().iconst(I8, 1), g.b().ins().iconst(I8, 0));
        let slot_pc_val = g.b().ins().iconst(I16, i64::from(slot_pc));
        g.e.store_state(o.dpc_read, no);
        g.e.store_state(o.wait_known, yes);
        g.e.store_state(o.wait_pc, slot_pc_val);
        g.e.store_state(o.wait_next_pc, target16);
        g.e.store_state(o.wait_count, unseen);
        g.e.store_state(o.wait_copied, no);
        g.e.store_state(o.wait_proven, no);
        finish_delay(g, target);
    };
    match node.end {
        End::BranchContact { target: Target::Known(to), .. } if to < slot_pc => {
            emit_back_contact(g, target);
        }
        End::BranchContact { target: Target::Known(_), .. } => {
            finish_delay(g, target);
        }
        End::BranchContact { target: Target::Register, .. } => {
            let backwards =
                g.b().ins().icmp_imm(IntCC::UnsignedLessThan, target, i64::from(slot_pc));
            let (check, plain) = (g.b().create_block(), g.b().create_block());
            g.b().ins().brif(backwards, check, &[], plain, &[]);
            g.b().switch_to_block(check);
            emit_back_contact(g, target);
            g.b().switch_to_block(plain);
            finish_delay(g, target);
        }
        _ => finish_delay(g, target),
    }
}

/// **One node,** at its head.
fn node(g: &mut Gen<'_, '_>, plan: &Plan, heads: &[Block], n: usize) {
    let node = &plan.nodes[n];
    let mut end = Ending { plan, heads, node, jump_table: None };
    g.b().switch_to_block(heads[n]);
    // A step of the node would start at or after the limit: the interpreter runs the rest, step by step.
    g.e.begin_block(node.before_last() + 1, node.key);
    g.c = Cache::default();
    match node.end {
        End::Fall(next) => {
            for step in &node.steps {
                g.step(step);
            }
            g.flush();
            g.sync_unseen();
            let then = end.head(next);
            g.e.end_block(node.cycles(), next, then);
        }
        End::Contact(next) => {
            for step in &node.steps {
                g.step(step);
            }
            g.flush();
            g.sync_unseen();
            g.e.end_block_stop(node.cycles(), next, Stop::Contact);
        }
        End::BranchContact { target, slot_pc, .. } => {
            let steps = node.steps.len();
            for step in &node.steps[..steps - 1] {
                g.step(step);
            }
            let step = node.steps[steps - 1];
            let Some(slot_key) = key::encode(slot_pc, &step.after) else {
                g.e.exit_at(Stop::Fallback, node.key);
                return;
            };
            let mut taken = None;
            let mut dynamic = None;
            for (k, instruction) in
                [Some(step.first), step.second].into_iter().flatten().enumerate()
            {
                let pc = (step.pc + 4 * k as u16) & 0xfff;
                if instruction.op == step.branch().map_or(Op::Stale, |(branch, _)| branch.op)
                    && Some(pc) == step.branch().map(|(_, at)| at)
                {
                    (taken, dynamic) = g.branch(&instruction, pc);
                } else {
                    g.pc = pc;
                    g.instruction(&instruction);
                }
            }
            g.c.unseen += step.unseen;
            let saved = g.c;
            let taken_block = g.b().create_block();
            let not_taken_block = match taken {
                Some(taken) => {
                    let not_taken_block = g.b().create_block();
                    g.b().ins().brif(taken, taken_block, &[], not_taken_block, &[]);
                    Some(not_taken_block)
                }
                None => {
                    g.b().ins().jump(taken_block, &[]);
                    None
                }
            };
            g.b().switch_to_block(taken_block);
            let target_val = match (target, dynamic) {
                (Target::Known(to), _) => Some(g.u32(u32::from(to))),
                (Target::Register, Some(to)) => Some(to),
                (Target::Register, None) => None,
            };
            branch_contact_exit(g, node, slot_key, slot_pc, true, target_val);
            g.c = saved;
            if let Some(not_taken_block) = not_taken_block {
                g.b().switch_to_block(not_taken_block);
                branch_contact_exit(g, node, slot_key, slot_pc, false, None);
            }
        }
        End::Branch { target, .. } => {
            let steps = node.steps.len();
            for step in &node.steps[..steps - 2] {
                g.step(step);
            }
            let step = node.steps[steps - 2];
            let slot = node.steps[steps - 1];
            let mut taken = None;
            let mut dynamic = None;
            for (k, instruction) in
                [Some(step.first), step.second].into_iter().flatten().enumerate()
            {
                let pc = (step.pc + 4 * k as u16) & 0xfff;
                if instruction.op == step.branch().map_or(Op::Stale, |(branch, _)| branch.op)
                    && Some(pc) == step.branch().map(|(_, at)| at)
                {
                    (taken, dynamic) = g.branch(&instruction, pc);
                } else {
                    g.pc = pc;
                    g.instruction(&instruction);
                }
            }
            g.c.unseen += step.unseen;
            let saved = g.c;
            // The taken way.
            let taken_block = g.b().create_block();
            let not_taken_block = match taken {
                Some(taken) => {
                    let not_taken_block = g.b().create_block();
                    g.b().ins().brif(taken, taken_block, &[], not_taken_block, &[]);
                    Some(not_taken_block)
                }
                None => {
                    g.b().ins().jump(taken_block, &[]);
                    None
                }
            };
            g.b().switch_to_block(taken_block);
            match (target, dynamic) {
                (Target::Known(to), _) if to < slot.pc => {
                    let to = g.u32(u32::from(to));
                    back(g, &mut end, to, None);
                }
                (Target::Known(_), _) => tail(g, &mut end, true, 0, None),
                (Target::Register, Some(to)) => {
                    let backwards =
                        g.b().ins().icmp_imm(IntCC::UnsignedLessThan, to, i64::from(slot.pc));
                    let (check, plain) = (g.b().create_block(), g.b().create_block());
                    g.b().ins().brif(backwards, check, &[], plain, &[]);
                    g.b().switch_to_block(check);
                    back(g, &mut end, to, Some(to));
                    g.c = saved;
                    g.b().switch_to_block(plain);
                    tail(g, &mut end, true, 0, Some(to));
                    emit_jump_table(g, &end, to);
                }
                // A jump in a register always has its target.
                (Target::Register, None) => g.e.exit_at(Stop::Fallback, node.key),
            }
            g.c = saved;
            if let Some(not_taken_block) = not_taken_block {
                g.b().switch_to_block(not_taken_block);
                tail(g, &mut end, false, 0, None);
            }
        }
    }
}

/// **Makes a unit's function** from its plan, with one entry for each key of `entries`. An entry that has no node is the interpreter's
/// ([`Stop::Fallback`]).
///
/// # Errors
/// None of its own: `n64-jit` checks the IR.
pub fn unit(plan: &Plan, entries: &[u64], emit: &mut Emit<'_>) -> Result<(), Error> {
    let heads: Vec<Block> = plan.nodes.iter().map(|_| emit.builder().create_block()).collect();
    let blocks = emit.entries().to_vec();
    for (&block, &key) in blocks.iter().zip(entries) {
        emit.builder().switch_to_block(block);
        match plan.by_key.get(&key) {
            Some(&n) => {
                emit.builder().ins().jump(heads[n], &[]);
            }
            // The interpreter runs a key without a node.
            None => emit.exit_at(Stop::Fallback, key),
        }
    }
    let merge = emit.builder().declare_var(I32);
    let vmerge = emit.builder().declare_var(I16X8);
    let copied_inv = emit.builder().declare_var(I64);
    let mut g = Gen { e: emit, c: Cache::default(), merge, vmerge, copied_inv, pc: 0 };
    for n in 0..plan.nodes.len() {
        node(&mut g, plan, &heads, n);
    }
    Ok(())
}
