// What each load and store of the vector unit does here is that of the RSP of ares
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
//! **The vector unit's common loads and stores in compiled code,** with the same results as `n64-rsp`'s `transfer` (the interpreter's,
//! which is the reference). Where the address is a multiple of the size, DMEM is read or written at once, and the element field (known
//! when compiling) picks the register's bytes with one shuffle. Elsewhere the interpreter does the instruction
//! ([`crate::calls::EXECUTE`]). The lockstep tests compare both ways with the interpreter.

use std::mem::offset_of;

use n64_jit::ir::types::I64X2;
use n64_jit::ir::{InstBuilder, IntCC, Value};
use n64_rsp::Rsp;
use n64_rsp::decode::Op;
use n64_rsp::vector::Vector;

use crate::build::{DMEM, Gen, I8, I8X16, I16, I16X8, I32, I32X4, I64, LOW};

/// The size of an instruction's access in bytes as a power of two (its offset counts in units of it), and whether it stores.
fn kind(op: Op) -> Option<(u32, bool)> {
    Some(match op {
        Op::Lbv => (0, false),
        Op::Lsv => (1, false),
        Op::Llv => (2, false),
        Op::Ldv | Op::Lpv | Op::Luv => (3, false),
        Op::Lqv | Op::Lrv => (4, false),
        Op::Sbv => (0, true),
        Op::Ssv => (1, true),
        Op::Slv => (2, true),
        Op::Sdv => (3, true),
        Op::Sqv | Op::Srv => (4, true),
        _ => return None,
    })
}

impl Gen<'_, '_> {
    /// **A load or store of the vector unit,** if it is one that is compiled: `false` for the others, which the caller leaves to the
    /// interpreter.
    pub(crate) fn transfer(&mut self, op: Op, word: u32) -> bool {
        let Some((shift, store)) = kind(op) else { return false };
        let e = word >> 7 & 15;
        // LPV and LUV take bytes around the address when the element is not 0.
        if matches!(op, Op::Lpv | Op::Luv) && e != 0 {
            return false;
        }
        let (rs, rt) = (word >> 21 & 31, word >> 16 & 31);
        // Seven bits with their sign, in units of the size.
        let offset = ((word << 25).cast_signed() >> 25) << shift;
        let s = self.get(rs);
        let address = self.b().ins().iadd_imm(s, i64::from(offset));
        if store {
            self.will_store(address);
        }
        // Loads of bytes from the address on are compiled in one way for any address.
        if matches!(op, Op::Lbv | Op::Lsv | Op::Llv | Op::Ldv | Op::Lqv | Op::Lrv) {
            let old = self.vget(rt);
            let value = self.load_anywhere(op, old, address, 1 << shift, e);
            self.vset(rt, value);
            return true;
        }
        let size = 1u32 << shift;
        if store {
            let value = self.vget(rt);
            if size == 1 {
                let bytes = self.cast(I8X16, value);
                let byte = self.b().ins().extractlane(bytes, (e ^ 1) as u8);
                let index = self.index(address);
                self.e.store_region(DMEM, index, byte);
                return true;
            }
            let low = self.b().ins().band_imm(address, i64::from(size - 1));
            let (fast, slow, join) =
                (self.b().create_block(), self.b().create_block(), self.b().create_block());
            if op == Op::Srv {
                // Nothing before an address that is a multiple of 16.
                self.b().ins().brif(low, slow, &[], fast, &[]);
                self.b().switch_to_block(fast);
                self.b().ins().jump(join, &[]);
                self.b().switch_to_block(slow);
                self.store_unaligned_quad(op, value, address, low, e);
                self.b().ins().jump(join, &[]);
                self.b().switch_to_block(join);
                return true;
            }
            let mask = core::array::from_fn(|n| ((e + n as u32) & 15 ^ 1) as u8);
            let rot = self.shuffle(value, value, mask, I8X16);
            self.b().ins().brif(low, slow, &[], fast, &[]);
            self.b().switch_to_block(fast);
            self.store_aligned_bytes(rot, address, size);
            self.b().ins().jump(join, &[]);
            self.b().switch_to_block(slow);
            if op == Op::Sqv {
                self.store_unaligned_quad_rot(op, rot, address, low);
            } else {
                for n in 0..size {
                    let byte = self.b().ins().extractlane(rot, n as u8);
                    let at = if n == 0 {
                        address
                    } else {
                        self.b().ins().iadd_imm(address, i64::from(n))
                    };
                    let index = self.index(at);
                    self.e.store_region(DMEM, index, byte);
                }
            }
            self.b().ins().jump(join, &[]);
            self.b().switch_to_block(join);
            return true;
        }
        // LPV and LUV with `e == 0`: aligned 8-byte fast path, interpreter fallback only when unaligned.
        let low = self.b().ins().band_imm(address, i64::from(size - 1));
        let (fast, slow, join) =
            (self.b().create_block(), self.b().create_block(), self.b().create_block());
        self.b().ins().brif(low, slow, &[], fast, &[]);
        let merge = self.vmerge;

        self.b().switch_to_block(fast);
        let value = self.load_aligned(op, address);
        self.b().def_var(merge, value);
        self.b().ins().jump(join, &[]);

        self.b().switch_to_block(slow);
        let saved = self.c;
        self.flush_scalar(rs);
        self.interpret_alone(word);
        let value = self.vreload(rt);
        self.b().def_var(merge, value);
        self.c = saved;
        self.b().ins().jump(join, &[]);

        self.b().switch_to_block(join);
        let value = self.b().use_var(merge);
        self.vset(rt, value);
        true
    }

    /// The register after LPV or LUV of element 0 from an address that is a multiple of 8.
    fn load_aligned(&mut self, op: Op, address: Value) -> Value {
        let index = self.index(address);
        let bytes = self.e.load_region(DMEM, I64, index);
        let vector = self.b().ins().scalar_to_vector(I64X2, bytes);
        let vector = self.cast(I8X16, vector);
        let lanes = self.b().ins().uwiden_low(vector);
        let shift = if op == Op::Lpv { 8 } else { 7 };
        self.b().ins().ishl_imm(lanes, shift)
    }

    /// **LBV, LSV, LLV, LDV, LQV and LRV at any address,** from the 16 bytes of DMEM that the address is in, and the next 16 (after which
    /// DMEM wraps) for those of 2 to 8 bytes: the bytes are picked directly into register byte order (`q = p ^ 1`) with the address's
    /// lowest four bits, known only when running. A byte whose index is 16 or more is 0 in a swizzle.
    fn load_anywhere(&mut self, op: Op, old: Value, address: Value, size: u32, e: u32) -> Value {
        let index = self.index(address);
        let block = self.e.load_region(DMEM, I8X16, index);
        let low = self.b().ins().band_imm(address, 15);
        let low = self.b().ins().ireduce(I8, low);
        let low = self.b().ins().splat(I8X16, low);
        // Byte `q` of the register (memory byte `p = q ^ 1`) comes from byte `low + base[q]` of the 16 bytes that the address is in,
        // where that is below 16 (and for 2 to 8 bytes, from the next 16 where it is 16 or more).
        let end = (e + size).min(16);
        let base: [u8; 16] = core::array::from_fn(|q| {
            let p = (q as u32) ^ 1;
            match op {
                // Bytes e to e + size (up to 16) of the register; 0x80 never comes below 16 or 32.
                Op::Lqv | Op::Lrv if p < e => 0x80,
                Op::Lqv => (p - e) as u8,
                // The bytes before the address, which are 16 before those of LQV.
                Op::Lrv => (p - e).wrapping_sub(16) as u8,
                _ if (e..end).contains(&p) => (p - e) as u8,
                _ => 0x80,
            }
        });
        let base = self.bytes(base);
        let at = self.b().ins().iadd(low, base);
        if size <= 8 {
            let loaded = if size == 1 {
                // A single byte never crosses the 16-byte block boundary.
                self.b().ins().swizzle(block, at)
            } else {
                let first = self.b().ins().swizzle(block, at);
                let next = self.b().ins().iadd_imm(address, 16);
                let next = self.index(next);
                let next = self.e.load_region(DMEM, I8X16, next);
                let back = self.bytes([0xf0; 16]);
                let at = self.b().ins().iadd(at, back);
                let second = self.b().ins().swizzle(next, at);
                self.b().ins().bor(first, second)
            };
            // `loaded` is already in register byte order and 0 outside `(e..end)`.
            let keep: [u8; 16] = core::array::from_fn(|q| {
                let p = (q as u32) ^ 1;
                if (e..end).contains(&p) { 0x00 } else { 0xff }
            });
            let keep = self.bytes(keep);
            let old_bytes = self.cast(I8X16, old);
            let kept = self.b().ins().band(old_bytes, keep);
            let merged = self.b().ins().bor(kept, loaded);
            self.cast(I16X8, merged)
        } else {
            // LQV ends before the next multiple of 16, and LRV starts at it; `loaded` is already in register byte order.
            let loaded = self.b().ins().swizzle(block, at);
            let sixteen = self.bytes([16; 16]);
            let from_memory =
                self.b().ins().icmp(n64_jit::ir::IntCC::UnsignedLessThan, at, sixteen);
            let old_bytes = self.cast(I8X16, old);
            let merged = self.b().ins().bitselect(from_memory, loaded, old_bytes);
            self.cast(I16X8, merged)
        }
    }

    /// Sixteen bytes as a constant.
    fn bytes(&mut self, bytes: [u8; 16]) -> Value {
        let constant = self.b().func.dfg.constants.insert(bytes.to_vec().into());
        self.b().ins().vconst(I8X16, constant)
    }

    /// Stores `size` bytes (2, 4, 8, or 16) from the start of `rot` (already rotated into memory byte order)
    /// to an address that is a multiple of `size`.
    fn store_aligned_bytes(&mut self, rot: Value, address: Value, size: u32) {
        let index = self.index(address);
        let value = match size {
            16 => rot,
            _ => {
                let vector = match size {
                    2 => I16X8,
                    4 => I32X4,
                    _ => I64X2,
                };
                let lanes = self.cast(vector, rot);
                self.b().ins().extractlane(lanes, 0)
            }
        };
        self.e.store_region(DMEM, index, value);
    }

    /// Stores unaligned SQV/SRV from register `value` rotated by `e` into the 16-byte DMEM block containing `address`.
    fn store_unaligned_quad(&mut self, op: Op, value: Value, address: Value, low: Value, e: u32) {
        let mask = core::array::from_fn(|n| ((e + n as u32) & 15 ^ 1) as u8);
        let rot = self.shuffle(value, value, mask, I8X16);
        self.store_unaligned_quad_rot(op, rot, address, low);
    }

    /// Stores unaligned SQV (`address .. next 16B`) or SRV (`base 16B .. address`) from pre-rotated `rot`.
    fn store_unaligned_quad_rot(&mut self, op: Op, rot: Value, address: Value, low: Value) {
        let index = self.index(address);
        let block = self.e.load_region(DMEM, I8X16, index);
        let low8 = self.b().ins().ireduce(I8, low);
        let low_vec = self.b().ins().splat(I8X16, low8);
        let base = if op == Op::Sqv {
            self.bytes(core::array::from_fn(|d| d as u8))
        } else {
            self.bytes(core::array::from_fn(|d| (16 + d) as u8))
        };
        let idx = self.b().ins().isub(base, low_vec);
        let shifted = self.b().ins().swizzle(rot, idx);
        let sixteen = self.bytes([16; 16]);
        let from_reg = self.b().ins().icmp(IntCC::UnsignedLessThan, idx, sixteen);
        let merged = self.b().ins().bitselect(from_reg, shifted, block);
        self.e.store_region(DMEM, index, merged);
    }
}

impl Gen<'_, '_> {
    /// **Moves of one lane:** MFC2 and MTC2 at an even byte (a whole lane), VMOV and VRCPH (VRSQH), as `n64-rsp`'s `move2`, `vmov` and
    /// `divide_high` do them. `false` for the others.
    pub(crate) fn lane_move(&mut self, op: Op, word: u32) -> bool {
        let (rt, rd, vd) = (word >> 16 & 31, word >> 11 & 31, word >> 6 & 31);
        match op {
            Op::Mfc2 | Op::Mtc2 => {
                let byte = word >> 7 & 15;
                if byte & 1 != 0 {
                    return false;
                }
                let lane = (byte / 2) as u8;
                if op == Op::Mfc2 {
                    let vs = self.vget(rd);
                    let value = self.b().ins().extractlane(vs, lane);
                    let value = self.b().ins().sextend(I32, value);
                    self.set(rt, value);
                } else {
                    let t = self.get(rt);
                    let value = self.b().ins().ireduce(I16, t);
                    let vs = self.vget(rd);
                    let vs = self.b().ins().insertlane(vs, value, lane);
                    self.vset(rd, vs);
                }
            }
            Op::Vmov | Op::Vrcph => {
                // VS's field is the lane of VD.
                let lane = (rd & 7) as u8;
                let element = word >> 21 & 15;
                let t = self.vget(rt);
                let selected = self.select(t, element);
                self.uset(LOW, selected);
                let value = if op == Op::Vmov {
                    self.b().ins().extractlane(selected, lane)
                } else {
                    let input = self.b().ins().extractlane(t, (element & 7) as u8);
                    self.e.store_state(DIVIDE_IN, input);
                    let one = self.b().ins().iconst(I8, 1);
                    self.e.store_state(DIVIDE_DOUBLE, one);
                    self.e.load_state(I16, DIVIDE_OUT)
                };
                let d = self.vget(vd);
                let d = self.b().ins().insertlane(d, value, lane);
                self.vset(vd, d);
            }
            _ => return false,
        }
        true
    }
}

/// Where the division's fields are in the state.
const DIVIDE_IN: usize = offset_of!(Rsp, vector) + offset_of!(Vector, divide_in);
const DIVIDE_OUT: usize = offset_of!(Rsp, vector) + offset_of!(Vector, divide_out);
const DIVIDE_DOUBLE: usize = offset_of!(Rsp, vector) + offset_of!(Vector, divide_double);
