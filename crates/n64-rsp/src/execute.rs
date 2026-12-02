// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/interpreter.cpp, interpreter-ipu.cpp and interpreter-vpu.cpp (what each instruction
// does).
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
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, as one function that gets a
// decoded instruction and gives the address of a jump.

//! What each instruction does. How instructions are fetched, paired and timed is in
//! [`crate::run`], so that a recompiler can use what is here for any instruction that it does
//! not translate.

use crate::decode::{Instruction, Op};
use crate::transfer::{self as t, read, write};
use crate::vector::{INVERSE_ROOT, RECIPROCAL};
use crate::{Bus, Rsp};

/// Reads this many bytes, with the first one at the top.
#[inline(always)]
fn read_number<const BYTES: u32>(dmem: &t::Memory, address: u32) -> u32 {
    (0..BYTES).fold(0, |value, n| value << 8 | u32::from(read(dmem, address.wrapping_add(n))))
}

/// Writes this many of a number's lowest bytes.
#[inline(always)]
fn write_number<const BYTES: u32>(dmem: &mut t::Memory, address: u32, value: u32) {
    for n in 0..BYTES {
        write(dmem, address.wrapping_add(n), (value >> (8 * (BYTES - 1 - n))) as u8);
    }
}

impl Rsp {
    /// Does what an instruction does, but for its time and for going on to the next one. `at` is the
    /// time of its step. If it is a jump or a branch that is taken, it gives the address to go to
    /// after the delay slot. [`Scalar::pc`](crate::Scalar::pc) has to be the instruction's own.
    #[inline(always)]
    pub fn execute<B: Bus + ?Sized>(
        &mut self,
        instruction: &Instruction,
        at: u64,
        bus: &mut B,
    ) -> Option<u16> {
        self.execute_word(instruction.op, instruction.word, at, bus)
    }

    /// The same, with only what [`Rsp::execute`] uses of a decoded instruction: what it is, and its opcode. The vector unit's
    /// calculations, loads and stores are in functions of their own, so that this one stays small.
    #[inline]
    pub(crate) fn execute_word<B: Bus + ?Sized>(
        &mut self,
        op: Op,
        word: u32,
        at: u64,
        bus: &mut B,
    ) -> Option<u16> {
        let kind = op as u8;
        if kind >= Op::Vmulf as u8 {
            self.calculate(op, word);
            return None;
        }
        if kind >= Op::Lbv as u8 {
            self.transfer(op, word);
            return None;
        }
        let rs = (word >> 21 & 31) as usize;
        let rt = (word >> 16 & 31) as usize;
        let rd = (word >> 11 & 31) as usize;
        let sa = word >> 6 & 31;
        let unsigned = word & 0xffff;
        let immediate = i32::from((word as u16).cast_signed());
        let pc = u32::from(self.scalar.pc);
        let relative = || pc.wrapping_add(4).wrapping_add((immediate << 2).cast_unsigned());
        let link = (pc + 8) & 0xfff;
        let (s, t_) = (self.scalar.r[rs], self.scalar.r[rt]);
        let address = s.wrapping_add(immediate.cast_unsigned());
        if matches!(op, Op::Sb | Op::Sh | Op::Sw) {
            self.will_store(address);
        }
        let r = &mut self.scalar.r;
        let dmem = &mut *self.dmem;
        let mut target = None;

        match op {
            Op::Sll => r[rd] = t_ << sa,
            Op::Srl => r[rd] = t_ >> sa,
            Op::Sra => r[rd] = (t_.cast_signed() >> sa).cast_unsigned(),
            Op::Sllv => r[rd] = t_ << (s & 31),
            Op::Srlv => r[rd] = t_ >> (s & 31),
            Op::Srav => r[rd] = (t_.cast_signed() >> (s & 31)).cast_unsigned(),
            Op::Special => r[rd] = s >> (s & 31),
            Op::Addu => r[rd] = s.wrapping_add(t_),
            Op::Subu => r[rd] = s.wrapping_sub(t_),
            Op::And => r[rd] = s & t_,
            Op::Or => r[rd] = s | t_,
            Op::Xor => r[rd] = s ^ t_,
            Op::Nor => r[rd] = !(s | t_),
            Op::Slt => r[rd] = u32::from(s.cast_signed() < t_.cast_signed()),
            Op::Sltu => r[rd] = u32::from(s < t_),
            Op::Addiu => r[rt] = address,
            Op::Slti => r[rt] = u32::from(s.cast_signed() < immediate),
            Op::Sltiu => r[rt] = u32::from(s < immediate.cast_unsigned()),
            Op::Andi => r[rt] = s & unsigned,
            Op::Ori => r[rt] = s | unsigned,
            Op::Xori => r[rt] = s ^ unsigned,
            Op::Lui => r[rt] = unsigned << 16,

            Op::J => target = Some(word << 2),
            Op::Jal => {
                r[31] = link;
                target = Some(word << 2);
            }
            Op::Jr => target = Some(s),
            Op::Jalr => {
                r[rd] = link;
                target = Some(s);
            }
            Op::Beq => target = (s == t_).then(relative),
            Op::Bne => target = (s != t_).then(relative),
            Op::Blez => target = (s.cast_signed() <= 0).then(relative),
            Op::Bgtz => target = (s.cast_signed() > 0).then(relative),
            Op::Bltz => target = (s.cast_signed() < 0).then(relative),
            Op::Bgez => target = (s.cast_signed() >= 0).then(relative),
            Op::Bltzal => {
                r[31] = link;
                target = (s.cast_signed() < 0).then(relative);
            }
            Op::Bgezal => {
                r[31] = link;
                target = (s.cast_signed() >= 0).then(relative);
            }
            Op::Break => self.halt_by_break(at, bus),

            Op::Lb => {
                r[rt] = i32::from(read(dmem, address).cast_signed()).cast_unsigned();
            }
            Op::Lbu => r[rt] = u32::from(read(dmem, address)),
            Op::Lh => {
                let value = read_number::<2>(dmem, address) as u16;
                r[rt] = i32::from(value.cast_signed()).cast_unsigned();
            }
            Op::Lhu => r[rt] = read_number::<2>(dmem, address),
            Op::Lw => r[rt] = read_number::<4>(dmem, address),
            Op::Sb => write_number::<1>(dmem, address, t_),
            Op::Sh => write_number::<2>(dmem, address, t_),
            Op::Sw => write_number::<4>(dmem, address, t_),

            Op::Mfc0 => self.scalar.r[rt] = self.read_cop0(at, rd as u8, bus),
            Op::Mtc0 => self.write_cop0(at, rd as u8, t_, bus),
            Op::Mfc2 | Op::Mtc2 | Op::Cfc2 | Op::Ctc2 => self.move2(op, word),
            _ => {}
        }
        self.scalar.r[0] = 0;
        target.map(|address| (address & 0xfff) as u16)
    }

    /// MFC2, MTC2, CFC2 and CTC2.
    #[inline(never)]
    fn move2(&mut self, op: Op, word: u32) {
        let rt = (word >> 16 & 31) as usize;
        let rd = (word >> 11 & 31) as usize;
        let low = (word >> 7 & 15) as usize;
        let (r, vector) = (&mut self.scalar.r, &mut self.vector);
        match op {
            Op::Mfc2 => r[rt] = vector.bytes(rd, low),
            Op::Mtc2 => vector.set_bytes(rd, low, r[rt]),
            Op::Cfc2 => r[rt] = vector.control(rd),
            _ => vector.set_control(rd, r[rt]),
        }
        self.scalar.r[0] = 0;
    }

    /// A load or store of the vector unit.
    #[inline(never)]
    fn transfer(&mut self, op: Op, word: u32) {
        let rt = (word >> 16 & 31) as usize;
        let low = word >> 7 & 15;
        // Seven bits with their sign.
        let offset = (word << 25).cast_signed() >> 25;
        let s = self.scalar.r[(word >> 21 & 31) as usize];
        if op as u8 >= Op::Sbv as u8 {
            // The offset counts in units of the size, as below.
            let shift = match op {
                Op::Sbv => 0,
                Op::Ssv => 1,
                Op::Slv => 2,
                Op::Sdv | Op::Spv | Op::Suv => 3,
                _ => 4,
            };
            self.will_store(s.wrapping_add((offset << shift).cast_unsigned()));
        }
        let (vector, dmem) = (&mut self.vector, &mut *self.dmem);

        // The offset counts in units of its size.
        macro_rules! load {
            ($f:expr, $shift:literal) => {
                $f(&mut vector.r[rt], dmem, s.wrapping_add((offset << $shift).cast_unsigned()), low)
            };
        }
        macro_rules! store {
            ($f:expr, $shift:literal) => {
                $f(&vector.r[rt], dmem, s.wrapping_add((offset << $shift).cast_unsigned()), low)
            };
        }
        match op {
            Op::Lbv => load!(t::load_bytes::<1>, 0),
            Op::Lsv => load!(t::load_bytes::<2>, 1),
            Op::Llv => load!(t::load_bytes::<4>, 2),
            Op::Ldv => load!(t::load_bytes::<8>, 3),
            Op::Lqv => load!(t::lqv, 4),
            Op::Lrv => load!(t::lrv, 4),
            Op::Lpv => load!(t::load_packed::<1, 8>, 3),
            Op::Luv => load!(t::load_packed::<1, 7>, 3),
            Op::Lhv => load!(t::load_packed::<2, 7>, 4),
            Op::Lfv => load!(t::lfv, 4),
            Op::Ltv => {
                let address = s.wrapping_add((offset << 4).cast_unsigned());
                t::ltv(&mut vector.r, rt, dmem, address, low);
            }
            Op::Sbv => store!(t::store_bytes::<1>, 0),
            Op::Ssv => store!(t::store_bytes::<2>, 1),
            Op::Slv => store!(t::store_bytes::<4>, 2),
            Op::Sdv => store!(t::store_bytes::<8>, 3),
            Op::Sqv => store!(t::sqv, 4),
            Op::Srv => store!(t::srv, 4),
            Op::Spv => store!(t::store_packed::<false>, 3),
            Op::Suv => store!(t::store_packed::<true>, 3),
            Op::Shv => store!(t::shv, 4),
            Op::Sfv => store!(t::sfv, 4),
            Op::Swv => store!(t::swv, 4),
            Op::Stv => {
                let address = s.wrapping_add((offset << 4).cast_unsigned());
                t::stv(&vector.r, rt, dmem, address, low);
            }
            _ => {}
        }
    }

    /// A calculation of the vector unit.
    #[inline(never)]
    fn calculate(&mut self, op: Op, word: u32) {
        let rt = (word >> 16 & 31) as usize;
        let rd = (word >> 11 & 31) as usize;
        // VT is RT, and VS is RD.
        let vd = (word >> 6 & 31) as usize;
        let high = word >> 21 & 15;
        let vector = &mut self.vector;

        macro_rules! vector {
            ($f:ident) => {{
                let (vs, vt) = (vector.r[rd], vector.r[rt].select(high));
                vector.r[vd] = vector.$f(&vs, &vt);
            }};
        }
        macro_rules! logic {
            ($f:expr) => {{
                let (vs, vt) = (vector.r[rd], vector.r[rt].select(high));
                vector.r[vd] = vector.logic(&vs, &vt, $f);
            }};
        }
        macro_rules! divide {
            ($low:literal, $f:ident) => {{
                let vt = vector.r[rt];
                vector.divide(vd, rd, &vt, high, $low, $f);
            }};
        }
        match op {
            Op::Vmulf => vector!(vmulf),
            Op::Vmulu => vector!(vmulu),
            Op::Vmulq => vector!(vmulq),
            Op::Vmudl => vector!(vmudl),
            Op::Vmudm => vector!(vmudm),
            Op::Vmudn => vector!(vmudn),
            Op::Vmudh => vector!(vmudh),
            Op::Vmacf => vector!(vmacf),
            Op::Vmacu => vector!(vmacu),
            Op::Vmadl => vector!(vmadl),
            Op::Vmadm => vector!(vmadm),
            Op::Vmadn => vector!(vmadn),
            Op::Vmadh => vector!(vmadh),
            Op::Vadd => vector!(vadd),
            Op::Vsub => vector!(vsub),
            Op::Vabs => vector!(vabs),
            Op::Vaddc => vector!(vaddc),
            Op::Vsubc => vector!(vsubc),
            Op::Vlt => vector!(vlt),
            Op::Veq => vector!(veq),
            Op::Vne => vector!(vne),
            Op::Vge => vector!(vge),
            Op::Vcl => vector!(vcl),
            Op::Vch => vector!(vch),
            Op::Vcr => vector!(vcr),
            Op::Vmrg => vector!(vmrg),
            Op::Vzero => vector!(vzero),
            Op::Vand => logic!(|s, t| s & t),
            Op::Vnand => logic!(|s, t| !(s & t)),
            Op::Vor => logic!(|s, t| s | t),
            Op::Vnor => logic!(|s, t| !(s | t)),
            Op::Vxor => logic!(|s, t| s ^ t),
            Op::Vnxor => logic!(|s, t| !(s ^ t)),
            Op::Vmacq => vector.r[vd] = vector.vmacq(),
            Op::Vrndp => {
                let vt = vector.r[rt].select(high);
                vector.r[vd] = vector.vrndp(rd & 1 != 0, &vt);
            }
            Op::Vrndn => {
                let vt = vector.r[rt].select(high);
                vector.r[vd] = vector.vrndn(rd & 1 != 0, &vt);
            }
            Op::Vsar => vector.r[vd] = vector.vsar(high),
            Op::Vmov => {
                let vt = vector.r[rt].select(high);
                vector.vmov(vd, rd, &vt);
            }
            Op::Vrcp => divide!(false, RECIPROCAL),
            Op::Vrcpl => divide!(true, RECIPROCAL),
            Op::Vrsq => divide!(false, INVERSE_ROOT),
            Op::Vrsql => divide!(true, INVERSE_ROOT),
            Op::Vrcph => {
                let vt = vector.r[rt];
                vector.divide_high(vd, rd, &vt, high);
            }
            // VNOP, and in this function nothing else.
            _ => {}
        }
    }
}
