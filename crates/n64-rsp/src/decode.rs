// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/decoder.cpp, interpreter.cpp and rsp.hpp (what each opcode is and uses, and what
// can run beside what).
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
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, and one decoder gives both what
// an instruction does and what it uses. The opcodes for debugging in emulators (emux) are left
// out.

//! What each instruction is, and what it uses. This is all that the timing needs, and the
//! same for any way to run the instructions.

/// The instructions. [`Rsp::execute`](crate::Rsp::execute) says what they do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
#[allow(missing_docs, reason = "they have the names of the instructions")]
pub enum Op {
    /// Not decoded yet. It is never run.
    #[default]
    Stale,
    /// Nothing happens. This is for opcodes without an instruction.
    Nothing,
    /// The opcodes without an instruction among those that work on registers (SPECIAL).
    Special,
    Sll,
    Srl,
    Sra,
    Sllv,
    Srlv,
    Srav,
    Jr,
    Jalr,
    Break,
    Addu,
    Subu,
    And,
    Or,
    Xor,
    Nor,
    Slt,
    Sltu,
    Bltz,
    Bgez,
    Bltzal,
    Bgezal,
    J,
    Jal,
    Beq,
    Bne,
    Blez,
    Bgtz,
    Addiu,
    Slti,
    Sltiu,
    Andi,
    Ori,
    Xori,
    Lui,
    Lb,
    Lh,
    /// LW and LWU.
    Lw,
    Lbu,
    Lhu,
    Sb,
    Sh,
    Sw,
    Mfc0,
    Mtc0,
    Mfc2,
    Cfc2,
    Mtc2,
    Ctc2,
    Lbv,
    Lsv,
    Llv,
    Ldv,
    Lqv,
    Lrv,
    Lpv,
    Luv,
    Lhv,
    Lfv,
    Ltv,
    Sbv,
    Ssv,
    Slv,
    Sdv,
    Sqv,
    Srv,
    Spv,
    Suv,
    Shv,
    Sfv,
    Swv,
    Stv,
    Vmulf,
    Vmulu,
    Vrndp,
    Vmulq,
    Vmudl,
    Vmudm,
    Vmudn,
    Vmudh,
    Vmacf,
    Vmacu,
    Vrndn,
    Vmacq,
    Vmadl,
    Vmadm,
    Vmadn,
    Vmadh,
    Vadd,
    Vsub,
    Vabs,
    Vaddc,
    Vsubc,
    Vsar,
    Vlt,
    Veq,
    Vne,
    Vge,
    Vcl,
    Vch,
    Vcr,
    Vmrg,
    Vand,
    Vnand,
    Vor,
    Vnor,
    Vxor,
    Vnxor,
    Vrcp,
    Vrcpl,
    /// VRCPH and VRSQH, which do the same.
    Vrcph,
    Vmov,
    Vrsq,
    Vrsql,
    /// VNOP and VNULL.
    Vnop,
    /// The vector opcodes without an instruction.
    Vzero,
}

/// It reads from DMEM, or it is a move that is timed in the same way.
pub const LOAD: u8 = 1;
/// It writes to DMEM, or it is a move that is timed in the same way.
pub const STORE: u8 = 2;
/// A branch, a jump or BREAK.
pub const BRANCH: u8 = 4;
/// It is for the vector unit. All others are for the scalar unit.
pub const VECTOR: u8 = 8;
/// VNOP, MTC2 and LTV: only these disagree about registers that VNOP only seems to use.
pub const VNOP_GROUP: u8 = 16;
/// It changes what a loop that waits does not compare, or it uses the [`Bus`](crate::Bus): DMEM, the vector unit's
/// state, the RSP's registers, or anything outside. Our own, for passing loops that wait.
pub const UNSEEN: u8 = 32;

/// An instruction with what it uses. Each bit of a set is a register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Instruction {
    /// What it does.
    pub op: Op,
    /// [`LOAD`] and the others.
    pub flags: u8,
    /// The control registers that it reads: bit 0 is VCO, bit 1 VCC, and bit 2 VCE. Only CFC2 and CTC2
    /// with number 3 have bit 3.
    pub control_read: u8,
    /// The control registers that it writes.
    pub control_written: u8,
    /// Its opcode.
    pub word: u32,
    /// The scalar registers that it reads.
    pub read: u32,
    /// The scalar registers whose new value cannot be used at once. Register 0 is never one.
    pub written: u32,
    /// The vector registers that it reads.
    pub vector_read: u32,
    /// The vector registers that it writes.
    pub vector_written: u32,
    /// A vector register that it does not use, but that stops it from running beside the one before.
    pub vector_seeming: u32,
}

impl Instruction {
    /// Whether it has any of these flags.
    #[inline(always)]
    pub fn has(&self, flags: u8) -> bool {
        self.flags & flags != 0
    }

    /// Whether another one can run beside this one, after it in the program: one is for the
    /// scalar unit, and the other for the vector unit. The second may not read or write any vector
    /// or control register that the first one writes.
    #[inline(always)]
    pub fn pairs_with(&self, next: &Self) -> bool {
        // Those that VNOP seems to use only count after MTC2 and LTV.
        let seeming = (self.flags | !next.flags) & VNOP_GROUP != 0;
        (self.flags ^ next.flags) & VECTOR != 0
            && self.vector_written & (next.vector_read | next.vector_written) == 0
            && self.control_written & (next.control_read | next.control_written) == 0
            && !(seeming && self.vector_written & next.vector_seeming != 0)
    }
}

/// One register as a set.
const fn bit(register: u32) -> u32 {
    1 << (register & 31)
}

/// The eight registers that LTV and STV use.
const fn group(register: u32) -> u32 {
    0xff << (register & 0x18)
}

/// Finds out what an instruction is.
pub fn decode(word: u32) -> Instruction {
    let mut instruction = decode_word(word);
    if crate::wait::is_unseen(&instruction) {
        instruction.flags |= UNSEEN;
    }
    instruction
}

/// What an instruction is, without [`UNSEEN`].
fn decode_word(word: u32) -> Instruction {
    let rs = bit(word >> 21);
    let rt = bit(word >> 16);
    let none = Instruction { word, ..Instruction::default() };
    // Only what loads can keep a later instruction waiting for a scalar register. The result of any
    // other one can be used at once.
    let scalar = |op, read| Instruction { op, read, ..none };
    let branch = |op, read| Instruction { op, read, flags: BRANCH, ..none };
    let load = |op| Instruction { op, read: rs, written: rt & !1, flags: LOAD, ..none };
    let store = |op| Instruction { op, read: rs | rt, flags: STORE, ..none };
    match word >> 26 {
        0x00 => match word & 0x3f {
            0x00 => scalar(Op::Sll, rt),
            0x02 => scalar(Op::Srl, rt),
            0x03 => scalar(Op::Sra, rt),
            0x04 => scalar(Op::Sllv, rt | rs),
            0x06 => scalar(Op::Srlv, rt | rs),
            0x07 => scalar(Op::Srav, rt | rs),
            0x08 => branch(Op::Jr, rs),
            0x09 => branch(Op::Jalr, rs),
            0x0d => branch(Op::Break, 0),
            0x20 | 0x21 => scalar(Op::Addu, rs | rt),
            0x22 | 0x23 => scalar(Op::Subu, rs | rt),
            0x24 => scalar(Op::And, rs | rt),
            0x25 => scalar(Op::Or, rs | rt),
            0x26 => scalar(Op::Xor, rs | rt),
            0x27 => scalar(Op::Nor, rs | rt),
            0x2a => scalar(Op::Slt, rs | rt),
            0x2b => scalar(Op::Sltu, rs | rt),
            _ => scalar(Op::Special, 0),
        },
        0x01 => match word >> 16 & 0x1f {
            0x00 => branch(Op::Bltz, rs),
            0x01 => branch(Op::Bgez, rs),
            0x10 => branch(Op::Bltzal, rs),
            0x11 => branch(Op::Bgezal, rs),
            _ => scalar(Op::Nothing, 0),
        },
        0x02 => branch(Op::J, 0),
        0x03 => branch(Op::Jal, 0),
        0x04 => branch(Op::Beq, rs | rt),
        0x05 => branch(Op::Bne, rs | rt),
        0x06 => branch(Op::Blez, rs),
        0x07 => branch(Op::Bgtz, rs),
        0x08 | 0x09 => scalar(Op::Addiu, rs),
        0x0a => scalar(Op::Slti, rs),
        0x0b => scalar(Op::Sltiu, rs),
        0x0c => scalar(Op::Andi, rs),
        0x0d => scalar(Op::Ori, rs),
        0x0e => scalar(Op::Xori, rs),
        0x0f => scalar(Op::Lui, 0),
        0x10 => match word >> 21 & 0x1f {
            0x00 => Instruction { op: Op::Mfc0, written: rt & !1, flags: LOAD | STORE, ..none },
            0x04 => Instruction { op: Op::Mtc0, read: rt, flags: LOAD | STORE, ..none },
            _ => scalar(Op::Nothing, 0),
        },
        0x12 => decode_vector(word, none),
        0x20 => load(Op::Lb),
        0x21 => load(Op::Lh),
        0x23 | 0x27 => load(Op::Lw),
        0x24 => load(Op::Lbu),
        0x25 => load(Op::Lhu),
        0x28 => store(Op::Sb),
        0x29 => store(Op::Sh),
        0x2b => store(Op::Sw),
        0x32 => {
            let load = |op| Instruction { op, read: rs, vector_written: rt, flags: LOAD, ..none };
            match word >> 11 & 0x1f {
                0x00 => load(Op::Lbv),
                0x01 => load(Op::Lsv),
                0x02 => load(Op::Llv),
                0x03 => load(Op::Ldv),
                0x04 => load(Op::Lqv),
                0x05 => load(Op::Lrv),
                0x06 => load(Op::Lpv),
                0x07 => load(Op::Luv),
                0x08 => load(Op::Lhv),
                0x09 => load(Op::Lfv),
                0x0b => Instruction {
                    vector_written: group(word >> 16),
                    flags: LOAD | VNOP_GROUP,
                    ..load(Op::Ltv)
                },
                _ => scalar(Op::Nothing, 0),
            }
        }
        0x3a => {
            let store = |op| Instruction { op, read: rs, vector_read: rt, flags: STORE, ..none };
            match word >> 11 & 0x1f {
                0x00 => store(Op::Sbv),
                0x01 => store(Op::Ssv),
                0x02 => store(Op::Slv),
                0x03 => store(Op::Sdv),
                0x04 => store(Op::Sqv),
                0x05 => store(Op::Srv),
                0x06 => store(Op::Spv),
                0x07 => store(Op::Suv),
                0x08 => store(Op::Shv),
                0x09 => store(Op::Sfv),
                0x0a => store(Op::Swv),
                0x0b => Instruction { vector_read: group(word >> 16), ..store(Op::Stv) },
                _ => scalar(Op::Nothing, 0),
            }
        }
        _ => scalar(Op::Nothing, 0),
    }
}

/// The instructions of COP2 that are no loads or stores.
fn decode_vector(word: u32, none: Instruction) -> Instruction {
    let rt = bit(word >> 16);
    let vs = bit(word >> 11);
    let vd = bit(word >> 6);
    let control = 1 << (word >> 11 & 3);
    let moves = Instruction { flags: LOAD | STORE, ..none };
    match word >> 21 & 0x1f {
        0x00 => {
            return Instruction { op: Op::Mfc2, written: rt & !1, vector_read: vs, ..moves };
        }
        0x02 => {
            return Instruction { op: Op::Cfc2, written: rt & !1, control_read: control, ..moves };
        }
        0x04 => {
            return Instruction {
                op: Op::Mtc2,
                read: rt,
                vector_written: vs,
                flags: LOAD | STORE | VNOP_GROUP,
                ..none
            };
        }
        0x06 => {
            return Instruction { op: Op::Ctc2, read: rt, control_written: control, ..moves };
        }
        0x10.. => {}
        _ => return Instruction { op: Op::Nothing, ..none },
    }
    // The control registers as sets.
    const VCO: u8 = 1;
    const VCC: u8 = 2;
    const VCE: u8 = 4;
    // VT is where RT is elsewhere.
    let vt = rt;
    let none = Instruction { flags: VECTOR, ..none };
    let three = |op| Instruction { op, vector_written: vd, vector_read: vs | vt, ..none };
    let flags = |op, set| Instruction { control_read: set, control_written: set, ..three(op) };
    let round = |op| Instruction { op, vector_written: vd, vector_read: vt, ..none };
    let one = |op| Instruction { vector_seeming: vs, ..round(op) };
    let zero = Instruction { op: Op::Vzero, ..none };
    match word & 0x3f {
        0x00 => three(Op::Vmulf),
        0x01 => three(Op::Vmulu),
        0x02 => round(Op::Vrndp),
        0x03 => three(Op::Vmulq),
        0x04 => three(Op::Vmudl),
        0x05 => three(Op::Vmudm),
        0x06 => three(Op::Vmudn),
        0x07 => three(Op::Vmudh),
        0x08 => three(Op::Vmacf),
        0x09 => three(Op::Vmacu),
        0x0a => round(Op::Vrndn),
        0x0b => Instruction { op: Op::Vmacq, vector_written: vd, ..none },
        0x0c => three(Op::Vmadl),
        0x0d => three(Op::Vmadm),
        0x0e => three(Op::Vmadn),
        0x0f => three(Op::Vmadh),
        0x10 => flags(Op::Vadd, VCO),
        0x11 => flags(Op::Vsub, VCO),
        0x13 => flags(Op::Vabs, VCO),
        0x14 => flags(Op::Vaddc, VCO),
        0x15 => flags(Op::Vsubc, VCO),
        0x1d => Instruction { op: Op::Vsar, vector_written: vd, ..none },
        0x20 => flags(Op::Vlt, VCO | VCC),
        0x21 => flags(Op::Veq, VCO | VCC),
        0x22 => flags(Op::Vne, VCO | VCC),
        0x23 => flags(Op::Vge, VCO | VCC),
        0x24 => flags(Op::Vcl, VCO | VCC | VCE),
        0x25 => flags(Op::Vch, VCO | VCC | VCE),
        0x26 => flags(Op::Vcr, VCO | VCC | VCE),
        0x27 => flags(Op::Vmrg, VCO | VCC),
        0x28 => three(Op::Vand),
        0x29 => three(Op::Vnand),
        0x2a => three(Op::Vor),
        0x2b => three(Op::Vnor),
        0x2c => three(Op::Vxor),
        0x2d => three(Op::Vnxor),
        0x30 => one(Op::Vrcp),
        0x31 => one(Op::Vrcpl),
        0x32 | 0x36 => one(Op::Vrcph),
        0x33 => one(Op::Vmov),
        0x34 => one(Op::Vrsq),
        0x35 => one(Op::Vrsql),
        0x37 => {
            Instruction { op: Op::Vnop, vector_seeming: vd, flags: VECTOR | VNOP_GROUP, ..none }
        }
        0x3f => Instruction { op: Op::Vnop, ..none },
        _ => zero,
    }
}
