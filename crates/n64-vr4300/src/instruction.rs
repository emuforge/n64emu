//! The fields of an instruction (16.1), which ones there are (16.7), and which registers one needs.
//! Nothing here depends on how instructions are fetched or run.

/// An instruction's 32 bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Instruction(pub u32);

/// Which registers the next instruction cannot have yet (4.6.5, 7.5.6): bits 1 to 31 are the general registers,
/// bits 32 to 63 the floating point ones, and bit 0 is the floating point condition.
pub type Needs = u64;

/// The floating point condition, as a [`Needs`]. General register 0 never has to be waited for, so its bit is free.
pub const CONDITION: Needs = 1;

/// A general register, as a [`Needs`].
#[inline]
#[must_use]
pub const fn general(register: usize) -> Needs {
    (1 << (register & 31)) & !CONDITION
}

/// A floating point register, as a [`Needs`]. With FR = 0, an odd one is the upper half of the even one before it
/// (17.3), so they count as one here. **That this is so for the interlock is a guess.**
#[inline]
#[must_use]
pub const fn floating(register: usize, fr: bool) -> Needs {
    1 << (32 + (register & if fr { 31 } else { 30 }))
}

/// Opcodes that do not exist (figure 16-1, with `*`). Opcode 19 is COP3, which is one too (1.4.5).
const NO_OPCODE: u64 = bits(&[0x13, 0x1C, 0x1D, 0x1E, 0x1F, 0x33, 0x3B]);
/// Opcodes of 64-bit instructions (figure 16-1, with an epsilon).
const WIDE_OPCODE: u64 = bits(&[0x18, 0x19, 0x1A, 0x1B, 0x27, 0x2C, 0x2D, 0x34, 0x37, 0x3C, 0x3F]);
/// Functions of SPECIAL that do not exist.
const NO_SPECIAL: u64 =
    bits(&[0x01, 0x05, 0x0A, 0x0B, 0x0E, 0x15, 0x28, 0x29, 0x35, 0x37, 0x39, 0x3D]);
/// Functions of SPECIAL that are 64-bit instructions.
const WIDE_SPECIAL: u64 = bits(&[
    0x14, 0x16, 0x17, 0x1C, 0x1D, 0x1E, 0x1F, 0x2C, 0x2D, 0x2E, 0x2F, 0x38, 0x3A, 0x3B, 0x3C, 0x3E,
    0x3F,
]);
/// The instructions of REGIMM that exist.
const REGIMM: u64 = bits(&[0, 1, 2, 3, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0E, 0x10, 0x11, 0x12, 0x13]);
/// Opcodes whose [`Instruction::kind`] is always [`Kind::Plain`] or [`Kind::Wide`].
pub(crate) const PLAIN_OR_WIDE_OPCODE: u64 = !(NO_OPCODE
    | bits(&[0x00, 0x01, 0x10, 0x11, 0x12, 0x2F, 0x31, 0x32, 0x35, 0x36, 0x39, 0x3A, 0x3D, 0x3E]));
/// Functions of SPECIAL whose [`Instruction::kind`] is always [`Kind::Plain`] or [`Kind::Wide`].
pub(crate) const PLAIN_OR_WIDE_SPECIAL: u64 = !(NO_SPECIAL | (1 << 0x0C) | (1 << 0x0D));
/// Opcodes whose [`Instruction::kind`] is always [`Kind::Plain`].
pub(crate) const PLAIN_OPCODE: u64 = PLAIN_OR_WIDE_OPCODE & !WIDE_OPCODE;
/// Functions of SPECIAL whose [`Instruction::kind`] is always [`Kind::Plain`].
pub(crate) const PLAIN_SPECIAL: u64 = PLAIN_OR_WIDE_SPECIAL & !WIDE_SPECIAL;

/// A set of numbers below 64.
const fn bits(numbers: &[u32]) -> u64 {
    let mut set = 0;
    let mut at = 0;
    while at < numbers.len() {
        set |= 1 << numbers[at];
        at += 1;
    }
    set
}

/// What is known of an instruction from its bits alone, as far as it can end in the EX stage (4.7.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Any other.
    Plain,
    /// A 64-bit instruction: it does not exist in 32-bit User and Supervisor mode (6.4.13).
    Wide,
    /// It does not exist.
    Reserved,
    /// SYSCALL.
    Syscall,
    /// BREAK.
    Break,
    /// It needs a coprocessor. When that is usable, it can still not exist, or only exist in 64-bit mode.
    Coprocessor(u8, Existence),
}

/// Whether an instruction of a coprocessor that is usable exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existence {
    /// It does.
    Always,
    /// Only when 64-bit instructions do.
    Wide,
    /// It does not.
    Never,
}

impl Instruction {
    /// Bits 31 to 26.
    #[inline]
    #[must_use]
    pub const fn opcode(self) -> u32 {
        self.0 >> 26
    }

    /// Bits 25 to 21: a register, or a coprocessor's sub-opcode or format.
    #[inline]
    #[must_use]
    pub const fn rs(self) -> usize {
        (self.0 >> 21 & 31) as usize
    }

    /// Bits 20 to 16. Floating point instructions call it ft.
    #[inline]
    #[must_use]
    pub const fn rt(self) -> usize {
        (self.0 >> 16 & 31) as usize
    }

    /// Bits 15 to 11. Floating point instructions call it fs.
    #[inline]
    #[must_use]
    pub const fn rd(self) -> usize {
        (self.0 >> 11 & 31) as usize
    }

    /// Bits 10 to 6: a number of bits to shift by. Floating point instructions have the register fd here.
    #[inline]
    #[must_use]
    pub const fn sa(self) -> u32 {
        self.0 >> 6 & 31
    }

    /// Bits 5 to 0.
    #[inline]
    #[must_use]
    pub const fn function(self) -> u32 {
        self.0 & 63
    }

    /// Bits 15 to 0, with the sign extended to 64 bits.
    #[inline]
    #[must_use]
    pub const fn signed(self) -> u64 {
        self.0 as i16 as u64
    }

    /// Bits 15 to 0.
    #[inline]
    #[must_use]
    pub const fn unsigned(self) -> u64 {
        (self.0 & 0xFFFF) as u64
    }

    /// Where a branch goes, from its delay slot's address (16.6).
    #[inline]
    #[must_use]
    pub const fn branch(self, slot: u64) -> u64 {
        slot.wrapping_add(self.signed() << 2)
    }

    /// Where J and JAL go, from their delay slot's address (16.6).
    #[inline]
    #[must_use]
    pub const fn jump(self, slot: u64) -> u64 {
        slot & !0x0FFF_FFFF | ((self.0 & 0x03FF_FFFF) << 2) as u64
    }

    /// What is known of it from its bits (16.7 and 17.6).
    #[must_use]
    pub const fn kind(self) -> Kind {
        let (opcode, function) = (self.opcode(), self.function());
        match opcode {
            0x00 if function == 0x0C => Kind::Syscall,
            0x00 if function == 0x0D => Kind::Break,
            0x00 if NO_SPECIAL >> function & 1 != 0 => Kind::Reserved,
            0x00 if WIDE_SPECIAL >> function & 1 != 0 => Kind::Wide,
            0x01 if REGIMM >> self.rt() & 1 == 0 => Kind::Reserved,
            0x2F => Kind::Coprocessor(0, Existence::Always),
            0x10 => Kind::Coprocessor(0, self.system()),
            0x11 => Kind::Coprocessor(1, self.float()),
            0x31 | 0x35 | 0x39 | 0x3D => Kind::Coprocessor(1, Existence::Always),
            // There is no CP2, but its codes are named (figure 16-1), and only CP3's are reserved (1.4.5). So they need CU2.
            0x12 => Kind::Coprocessor(2, self.unit_two()),
            0x32 | 0x36 | 0x3A | 0x3E => Kind::Coprocessor(2, Existence::Always),
            _ if NO_OPCODE >> opcode & 1 != 0 => Kind::Reserved,
            _ if WIDE_OPCODE >> opcode & 1 != 0 => Kind::Wide,
            _ => Kind::Plain,
        }
    }

    /// Whether an instruction of CP0 exists (figure 16-1, COPz rs, COPz rt and CP0 Function). Functions marked with a phi do nothing, and
    /// function 16, with a xi, does not exist. CFC0 and CTC0 are named in the table of COPz, and their pages only say that they are "not
    /// valid for CP0" (16.6), with no exception. **That they exist and do nothing is a guess.**
    const fn system(self) -> Existence {
        match self.rs() {
            0 | 2 | 4 | 6 => Existence::Always,
            1 | 5 => Existence::Wide,
            8 if self.rt() < 4 => Existence::Always,
            16..=31 if self.function() != 0x10 => Existence::Always,
            _ => Existence::Never,
        }
    }

    /// Whether an instruction of CP2 exists, by the table of COPz (figure 16-1): codes with a gamma do not. Every function of CO does,
    /// as it is the coprocessor's own (COPz in 16.6).
    const fn unit_two(self) -> Existence {
        match self.rs() {
            0 | 2 | 4 | 6 | 16..=31 => Existence::Always,
            1 | 5 => Existence::Wide,
            8 if self.rt() < 4 => Existence::Always,
            _ => Existence::Never,
        }
    }

    /// Whether an instruction of CP1 exists. Those with a gamma in figure 17-3 do: they are the
    /// floating point exception "unimplemented operation". **Figure 17-3 says the same of the 64-bit ones in
    /// 32-bit User and Supervisor mode, but their own pages and 6.4.13 say that these are reserved.** The latter is used here.
    const fn float(self) -> Existence {
        match (self.rs(), self.function()) {
            (1 | 5, _) => Existence::Wide,
            (8, _) if self.rt() >= 4 => Existence::Never,
            (16 | 17, 8..=11 | 37) | (21, 32 | 33) => Existence::Wide,
            _ => Existence::Always,
        }
    }

    /// The registers that it needs at the start of its EX stage.
    ///
    /// LWL, LWR, LDL and LDR do not wait for the register that they merge into: it is bypassed inside the
    /// processor (16.6), and a pair of them takes only one cycle more than one aligned load (1.4.4).
    #[inline(never)]
    #[must_use]
    pub const fn needs(self, fr: bool) -> Needs {
        // 0 = none, 1 = rs, 2 = rt, 3 = rs|rt, 4 = SPECIAL, 5 = COP0/COP1/SWC1/SDC1.
        const OPCODE: [u8; 64] = [
            4, 1, 0, 0, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 5, 5, 1, 1, 3, 3, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3, 3, 3, 3, 3, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3, 5,
            1, 1, 3, 5, 1, 3,
        ];
        const SPECIAL: [u8; 64] = [
            2, 3, 2, 2, 3, 3, 3, 3, 1, 1, 3, 3, 0, 0, 0, 0, 0, 1, 0, 1, 3, 3, 3, 3, 3, 3, 3, 3, 3,
            3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2,
            2, 2, 2, 2, 2, 2,
        ];
        let mut kind = OPCODE[self.opcode() as usize];
        if kind == 4 {
            kind = SPECIAL[self.function() as usize];
        }
        if kind < 4 {
            let rs_mask = ((kind & 1) as u64).wrapping_neg() & general(self.rs());
            let rt_mask = (((kind >> 1) & 1) as u64).wrapping_neg() & general(self.rt());
            return rs_mask | rt_mask;
        }
        self.needs_cop(fr)
    }

    #[inline]
    const fn needs_cop(self, fr: bool) -> Needs {
        match self.opcode() {
            0x10 => match self.rs() {
                4 | 5 => general(self.rt()),
                _ => 0,
            },
            0x11 => match self.rs() {
                0 | 1 => floating(self.rd(), fr),
                4..=6 => general(self.rt()),
                8 => CONDITION,
                16.. => match self.function() {
                    0..=3 | 48..=63 => floating(self.rd(), fr) | floating(self.rt(), fr),
                    _ => floating(self.rd(), fr),
                },
                _ => 0,
            },
            _ => general(self.rs()) | floating(self.rt(), fr),
        }
    }
}
