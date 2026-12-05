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
use n64_jit::ir::{InstBuilder, Value};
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
        // Held from before the two ways, so that it is there after them.
        let old = self.vget(rt);
        // Loads that are compiled at any address, too.
        let anywhere = op == Op::Ldv || matches!(op, Op::Lqv | Op::Lrv) && e == 0;
        if !anywhere {
            // The interpreter's way reads these from the state.
            self.flush_scalar(rs);
            self.flush_vector(rt);
        }
        let size = 1u32 << shift;
        let (fast, slow, join) =
            (self.b().create_block(), self.b().create_block(), self.b().create_block());
        if size == 1 {
            self.b().ins().jump(fast, &[]);
        } else {
            let low = self.b().ins().band_imm(address, i64::from(size - 1));
            self.b().ins().brif(low, slow, &[], fast, &[]);
        }
        let merge = self.vmerge;

        self.b().switch_to_block(fast);
        if store {
            self.store_aligned(op, old, address, size, e);
        } else {
            let value = self.load_aligned(op, old, address, size, e);
            self.b().def_var(merge, value);
        }
        self.b().ins().jump(join, &[]);

        self.b().switch_to_block(slow);
        if anywhere {
            let value = self.load_anywhere(op, old, address, e);
            self.b().def_var(merge, value);
        } else {
            self.interpret_alone(word);
        }
        if !store && !anywhere {
            let value = self.vreload(rt);
            self.b().def_var(merge, value);
        }
        self.b().ins().jump(join, &[]);

        self.b().switch_to_block(join);
        if !store {
            let value = self.b().use_var(merge);
            self.vset(rt, value);
        }
        true
    }

    /// The register after a load from an address that is a multiple of the size.
    fn load_aligned(&mut self, op: Op, old: Value, address: Value, size: u32, e: u32) -> Value {
        let index = self.index(address);
        match op {
            // Nothing before an address that is a multiple of 16.
            Op::Lrv => old,
            Op::Lpv | Op::Luv => {
                let bytes = self.e.load_region(DMEM, I64, index);
                let vector = self.b().ins().scalar_to_vector(I64X2, bytes);
                let vector = self.cast(I8X16, vector);
                let lanes = self.b().ins().uwiden_low(vector);
                let shift = if op == Op::Lpv { 8 } else { 7 };
                self.b().ins().ishl_imm(lanes, shift)
            }
            _ => {
                let loaded = match size {
                    16 => self.e.load_region(DMEM, I8X16, index),
                    _ => {
                        let (ty, vector) = match size {
                            // Cranelift has no vector from a byte: it is in a lane of 32 bits.
                            1 => (I8, I32X4),
                            2 => (I16, I16X8),
                            4 => (I32, I32X4),
                            _ => (I64, I64X2),
                        };
                        let mut value = self.e.load_region(DMEM, ty, index);
                        if ty == I8 {
                            value = self.b().ins().uextend(I32, value);
                        }
                        self.b().ins().scalar_to_vector(vector, value)
                    }
                };
                // Byte q of the host's lanes is byte q ^ 1 in memory order; bytes e to e + size (up to 16) come from DMEM.
                let end = (e + size).min(16);
                let mask = core::array::from_fn(|q| {
                    let p = q as u32 ^ 1;
                    if (e..end).contains(&p) { (16 + p - e) as u8 } else { q as u8 }
                });
                self.shuffle(old, loaded, mask, I16X8)
            }
        }
    }

    /// **LDV at any address, and LQV and LRV with element 0,** from the 16 bytes of DMEM that the address is in (and the next 16 for LDV,
    /// after which DMEM wraps): the bytes are picked with the address's lowest four bits, known only when running. A byte whose index is 16
    /// or more is 0 in a swizzle.
    fn load_anywhere(&mut self, op: Op, old: Value, address: Value, e: u32) -> Value {
        let index = self.index(address);
        let block = self.e.load_region(DMEM, I8X16, index);
        let low = self.b().ins().band_imm(address, 15);
        let low = self.b().ins().ireduce(I8, low);
        let low = self.b().ins().splat(I8X16, low);
        // Byte p of the register in memory order comes from byte `low + base[p]` of the bytes from the 16 that the address is in.
        let base: [u8; 16] = match op {
            // Bytes e to e + 8 (up to 16) of the register; 0x80 never comes below 16.
            Op::Ldv => core::array::from_fn(|p| {
                let p = p as u32;
                if (e..(e + 8).min(16)).contains(&p) { (p - e) as u8 } else { 0x80 }
            }),
            Op::Lqv => core::array::from_fn(|p| p as u8),
            // The bytes before the address, which are 16 before those of LQV.
            _ => core::array::from_fn(|p| (p as u8).wrapping_sub(16)),
        };
        let base = self.bytes(base);
        let at = self.b().ins().iadd(low, base);
        let swapped: [u8; 16] = core::array::from_fn(|q| q as u8 ^ 1);
        if op == Op::Ldv {
            let first = self.b().ins().swizzle(block, at);
            let next = self.b().ins().iadd_imm(address, 16);
            let next = self.index(next);
            let next = self.e.load_region(DMEM, I8X16, next);
            let back = self.bytes([0xf0; 16]);
            let at = self.b().ins().iadd(at, back);
            let second = self.b().ins().swizzle(next, at);
            let loaded = self.b().ins().bor(first, second);
            let end = (e + 8).min(16);
            let mask = core::array::from_fn(|q| {
                let p = q as u32 ^ 1;
                if (e..end).contains(&p) { (16 + p) as u8 } else { q as u8 }
            });
            self.shuffle(old, loaded, mask, I16X8)
        } else {
            let loaded = self.b().ins().swizzle(block, at);
            let sixteen = self.bytes([16; 16]);
            let from_memory =
                self.b().ins().icmp(n64_jit::ir::IntCC::UnsignedLessThan, at, sixteen);
            let old = self.shuffle(old, old, swapped, I8X16);
            let new = self.b().ins().bitselect(from_memory, loaded, old);
            self.shuffle(new, new, swapped, I16X8)
        }
    }

    /// Sixteen bytes as a constant.
    fn bytes(&mut self, bytes: [u8; 16]) -> Value {
        let constant = self.b().func.dfg.constants.insert(bytes.to_vec().into());
        self.b().ins().vconst(I8X16, constant)
    }

    /// Stores to an address that is a multiple of the size: `size` bytes of the register in memory order from byte `e` on, which wraps
    /// after byte 15.
    fn store_aligned(&mut self, op: Op, value: Value, address: Value, size: u32, e: u32) {
        // Nothing before an address that is a multiple of 16.
        if op == Op::Srv {
            return;
        }
        let mask = core::array::from_fn(|n| ((e + n as u32) & 15 ^ 1) as u8);
        let bytes = self.shuffle(value, value, mask, I8X16);
        let index = self.index(address);
        let value = match size {
            16 => bytes,
            _ => {
                let vector = match size {
                    1 | 4 => I32X4,
                    2 => I16X8,
                    _ => I64X2,
                };
                let lanes = self.cast(vector, bytes);
                let value = self.b().ins().extractlane(lanes, 0);
                if size == 1 { self.b().ins().ireduce(I8, value) } else { value }
            }
        };
        self.e.store_region(DMEM, index, value);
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
