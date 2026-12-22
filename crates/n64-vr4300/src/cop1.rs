//! CP1, the floating point unit: its registers, its control register, traps, and how long its instructions take
//! (chapters 7, 8 and 17). What they compute is in `arithmetic`.

use crate::arithmetic::{self as fpu, Flags, Mode, Outcome as Answer, Rounding};
use crate::instruction::{self, Instruction};
use crate::processor::{Exception, Halt, Outcome, Vr4300};
use crate::timing;

/// FCR0: implementation 0Ah and revision 0. **Measured on one console, the owner's** (US, NTSC: record `m1-2026-12-01`, read by
/// our program `tools/console/m1.c`); other consoles may have others. Its implementation is not PRId's 0Bh.
pub const IMPLEMENTATION: u32 = 0x0A00;

/// The bits of FCR31 that exist (figure 7-2).
const CONTROL: u32 = 0x0183_FFFF;
/// Its condition bit.
const CONDITION: u32 = 1 << 23;
/// Its FS bit.
const FLUSH: u32 = 1 << 24;

/// The registers of the floating point unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Cop1 {
    /// The registers. With FR = 0, an even one has its own 32 bits in the lower half, and those of the odd one after it in
    /// the upper half (17.3).
    pub registers: [u64; 32],
    /// FCR31.
    pub control: u32,
}

impl Cop1 {
    /// FCR31's Cause field.
    pub(crate) const CAUSE: u32 = 0x3F000;

    /// Which exceptions are enabled.
    const fn enabled(&self) -> Flags {
        Flags((self.control >> 7 & 0x1F) as u8)
    }

    /// The rounding mode (table 7-3).
    #[inline(always)]
    const fn rounding(&self) -> Rounding {
        const TABLE: [Rounding; 4] =
            [Rounding::Nearest, Rounding::Zero, Rounding::Up, Rounding::Down];
        TABLE[(self.control & 3) as usize]
    }

    /// What arithmetic depends on.
    pub(crate) const fn mode(&self) -> Mode {
        Mode {
            rounding: self.rounding(),
            flush: self.control & FLUSH != 0,
            enabled: self.enabled(),
        }
    }

    /// Whether an exception is taken with what FCR31 has now: a cause that is enabled, or "unimplemented" (7.2.4).
    const fn has_trap(&self) -> bool {
        let cause = self.control >> 12 & 0x3F;
        cause & (self.enabled().0 as u32 | Flags::UNIMPLEMENTED.0 as u32) != 0
    }

    /// Whether the condition bit is set.
    #[inline]
    #[must_use]
    pub const fn condition(&self) -> bool {
        self.control & CONDITION != 0
    }
}

impl Vr4300 {
    /// A register's number for a format that needs all 64 bits, or for arithmetic. With FR = 0, an odd
    /// number is undefined, and **that it is the even one before it is a guess.**
    #[inline(always)]
    const fn pair(&self, number: usize) -> usize {
        if self.has_wide_floats() { number } else { number & 30 }
    }

    /// A single or a word for arithmetic (ValueFPR in 17.4).
    #[inline(always)]
    const fn single(&self, number: usize) -> u32 {
        self.cop1.registers[self.pair(number)] as u32
    }

    /// 64 bits of a register.
    #[inline(always)]
    pub(crate) const fn double(&self, number: usize) -> u64 {
        self.cop1.registers[self.pair(number)]
    }

    /// Sets 64 bits of a register.
    #[inline(always)]
    pub(crate) const fn set_double(&mut self, number: usize, value: u64) {
        let number = self.pair(number);
        self.cop1.registers[number] = value;
    }

    /// The 32 bits that SWC1 and MFC1 read: with FR = 0, an odd register is the upper half of the one before it (17.5).
    #[inline(always)]
    pub(crate) const fn half(&self, number: usize) -> u32 {
        if self.has_wide_floats() || number & 1 == 0 {
            self.cop1.registers[number] as u32
        } else {
            (self.cop1.registers[number & 30] >> 32) as u32
        }
    }

    /// Sets the 32 bits that LWC1 and MTC1 write. With FR = 1, the upper half is undefined, and **that it
    /// stays as it was is a guess.**
    #[inline(always)]
    pub(crate) const fn set_half(&mut self, number: usize, value: u32) {
        if self.has_wide_floats() || number & 1 == 0 {
            let register = &mut self.cop1.registers[number];
            *register = *register & !0xFFFF_FFFF | value as u64;
        } else {
            let register = &mut self.cop1.registers[number & 30];
            *register = *register & 0xFFFF_FFFF | (value as u64) << 32;
        }
    }

    /// The result of a load to a register is not there for the EX of the next instruction (7.5.6).
    #[inline(always)]
    pub(crate) const fn delay_float(&mut self, number: usize) {
        self.pipe.needed = instruction::floating(number, self.has_wide_floats());
    }

    /// Keeps what an instruction raised. It is an exception if any of it is enabled: then FCR31 has only its causes (7.2.4).
    #[inline(always)]
    fn keep<T: Copy>(&mut self, answer: Answer<T>) -> Outcome<T> {
        let Answer { bits, flags } = answer;
        let control = self.cop1.control;
        let f = u32::from(flags.0);
        let next = (control & !Cop1::CAUSE) | (f << 12);
        if f & ((control >> 7 & 0x1F) | u32::from(Flags::UNIMPLEMENTED.0)) != 0 {
            self.cop1.control = next;
            return Err(Halt::Raised(Exception::Float));
        }
        self.cop1.control = next | ((f & 0x1F) << 2);
        Ok(bits)
    }

    /// Ends an instruction whose result is a single or a word. The other half is undefined (17.4), and **that it stays as it was
    /// is a guess.**
    #[inline(always)]
    fn end_single(&mut self, number: usize, answer: Answer<u32>) -> Outcome {
        let bits = self.keep(answer)?;
        let register = self.pair(number);
        let old = self.cop1.registers[register];
        self.cop1.registers[register] = old & !0xFFFF_FFFF | u64::from(bits);
        self.delay_float(number);
        Ok(())
    }

    /// Ends an instruction whose result is a double or a long.
    #[inline(always)]
    fn end_double(&mut self, number: usize, answer: Answer<u64>) -> Outcome {
        let bits = self.keep(answer)?;
        self.set_double(number, bits);
        self.delay_float(number);
        Ok(())
    }

    /// Ends a comparison. C only changes without an exception.
    #[inline(always)]
    fn end_compare(&mut self, answer: Answer<bool>) -> Outcome {
        let bit = self.keep(answer)?;
        self.cop1.control = self.cop1.control & !CONDITION | u32::from(bit) << 23;
        self.pipe.needed = instruction::CONDITION;
        Ok(())
    }

    /// Instructions with codes for later use, and formats that an operation does not have (8.2.7). Only E is set then (B.1.5).
    #[cold]
    #[inline(never)]
    fn unimplemented(&mut self) -> Outcome {
        self.keep(fpu::unimplemented(())).map(|_| ())
    }

    /// CFC1. Only FCR0 and FCR31 exist, and **that others read as 0 is a guess.**
    pub(crate) const fn read_control(&self, number: usize) -> u32 {
        match number {
            0 => IMPLEMENTATION,
            31 => self.cop1.control,
            _ => 0,
        }
    }

    /// CTC1. The value is there even if it raises an exception at once (17.5).
    pub(crate) const fn write_control(&mut self, number: usize, value: u32) -> Outcome {
        if number != 31 {
            return Ok(());
        }
        self.cop1.control = value & CONTROL;
        if self.cop1.has_trap() { Err(Halt::Raised(Exception::Float)) } else { Ok(()) }
    }

    /// The instructions with a format: arithmetic, conversions, comparisons and MOV (tables 17-1 and 17-5). Their times are in table 7-14.
    pub(crate) fn compute(&mut self, i: Instruction) -> Outcome {
        match i.rs() {
            16 => self.compute_single(i),
            17 => self.compute_double(i),
            20 => self.convert_word(i),
            21 => self.convert_long(i),
            _ => self.unimplemented(),
        }
    }

    /// Whether 64-bit integers can be used now (8.2.7 and 6.4.13).
    const fn need_wide(&self) -> Outcome {
        if self.scratch.wide { Ok(()) } else { Err(Halt::Raised(Exception::Reserved)) }
    }

    /// The rounding of ROUND, TRUNC, CEIL and FLOOR, by the low bits of their function.
    #[inline(always)]
    const fn fixed_rounding(function: u32) -> Rounding {
        const TABLE: [Rounding; 4] =
            [Rounding::Nearest, Rounding::Zero, Rounding::Up, Rounding::Down];
        TABLE[(function & 3) as usize]
    }

    fn compute_single(&mut self, i: Instruction) -> Outcome {
        let (fs, ft, fd) = (self.single(i.rd()), self.single(i.rt()), i.sa() as usize);
        match i.function() {
            0 => {
                self.spend(timing::add_single(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_single(fd, fpu::add_s(fs, ft, mode))
            }
            1 => {
                self.spend(timing::add_single(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_single(fd, fpu::sub_s(fs, ft, mode))
            }
            // MULTIPLICATION BUG: not here, and off (see `multiply_divide` in `execute`).
            2 => {
                self.spend(timing::multiply_single(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_single(fd, fpu::mul_s(fs, ft, mode))
            }
            3 => {
                self.spend(timing::divide_single(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_single(fd, fpu::div_s(fs, ft, mode))
            }
            4 => {
                self.spend(timing::sqrt_single(fs))?;
                let mode = self.cop1.mode();
                self.end_single(fd, fpu::sqrt_s(fs, mode))
            }
            5 => self.end_single(fd, fpu::abs_s(fs)),
            // MOV only copies, and does not change FCR31 (7.2.4).
            6 => {
                let register = self.pair(fd);
                let old = self.cop1.registers[register];
                self.cop1.registers[register] = old & !0xFFFF_FFFF | u64::from(fs);
                self.delay_float(fd);
                Ok(())
            }
            7 => self.end_single(fd, fpu::neg_s(fs)),
            function @ (8..=11 | 37) => {
                self.need_wide()?;
                self.spend(timing::convert(!timing::is_normal_single(fs)))?;
                let rounding = if function == 37 {
                    self.cop1.rounding()
                } else {
                    Self::fixed_rounding(function)
                };
                self.end_double(fd, fpu::cvt_l_s(fs, rounding))
            }
            function @ (12..=15 | 36) => {
                self.spend(timing::convert(!timing::is_normal_single(fs)))?;
                let rounding = if function == 36 {
                    self.cop1.rounding()
                } else {
                    Self::fixed_rounding(function)
                };
                self.end_single(fd, fpu::cvt_w_s(fs, rounding))
            }
            33 => self.end_double(fd, fpu::cvt_d_s(fs)),
            condition @ 48..=63 => self.end_compare(fpu::compare_s(fs, ft, condition & 15)),
            _ => self.unimplemented(),
        }
    }

    #[inline(never)]
    fn compute_double(&mut self, i: Instruction) -> Outcome {
        let (fs, ft, fd) = (self.double(i.rd()), self.double(i.rt()), i.sa() as usize);
        match i.function() {
            0 => {
                self.spend(timing::add_double(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_double(fd, fpu::add_d(fs, ft, mode))
            }
            1 => {
                self.spend(timing::add_double(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_double(fd, fpu::sub_d(fs, ft, mode))
            }
            // MULTIPLICATION BUG: not here, and off (see `multiply_divide` in `execute`).
            2 => {
                self.spend(timing::multiply_double(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_double(fd, fpu::mul_d(fs, ft, mode))
            }
            3 => {
                self.spend(timing::divide_double(fs, ft))?;
                let mode = self.cop1.mode();
                self.end_double(fd, fpu::div_d(fs, ft, mode))
            }
            4 => {
                self.spend(timing::sqrt_double(fs))?;
                let mode = self.cop1.mode();
                self.end_double(fd, fpu::sqrt_d(fs, mode))
            }
            5 => self.end_double(fd, fpu::abs_d(fs)),
            6 => {
                self.set_double(fd, fs);
                self.delay_float(fd);
                Ok(())
            }
            7 => self.end_double(fd, fpu::neg_d(fs)),
            function @ (8..=11 | 37) => {
                self.need_wide()?;
                self.spend(timing::convert(!timing::is_normal_double(fs)))?;
                let rounding = if function == 37 {
                    self.cop1.rounding()
                } else {
                    Self::fixed_rounding(function)
                };
                self.end_double(fd, fpu::cvt_l_d(fs, rounding))
            }
            function @ (12..=15 | 36) => {
                self.spend(timing::convert(!timing::is_normal_double(fs)))?;
                let rounding = if function == 36 {
                    self.cop1.rounding()
                } else {
                    Self::fixed_rounding(function)
                };
                self.end_single(fd, fpu::cvt_w_d(fs, rounding))
            }
            32 => {
                self.spend(timing::CVT_S_D)?;
                let mode = self.cop1.mode();
                self.end_single(fd, fpu::cvt_s_d(fs, mode))
            }
            condition @ 48..=63 => self.end_compare(fpu::compare_d(fs, ft, condition & 15)),
            _ => self.unimplemented(),
        }
    }

    fn convert_word(&mut self, i: Instruction) -> Outcome {
        let (fs, fd) = (self.single(i.rd()), i.sa() as usize);
        match i.function() {
            32 => {
                self.spend(timing::convert(fs == 0))?;
                self.end_single(fd, fpu::cvt_s_w(fs, self.cop1.rounding()))
            }
            33 => {
                self.spend(timing::convert(fs == 0))?;
                self.end_double(fd, fpu::cvt_d_w(fs))
            }
            _ => self.unimplemented(),
        }
    }

    #[inline(never)]
    fn convert_long(&mut self, i: Instruction) -> Outcome {
        let (fs, fd) = (self.double(i.rd()), i.sa() as usize);
        let function = i.function();
        if function != 32 && function != 33 {
            return self.unimplemented();
        }
        self.need_wide()?;
        self.spend(timing::convert(timing::is_trivial_long(fs)))?;
        let rounding = self.cop1.rounding();
        if function == 32 {
            self.end_single(fd, fpu::cvt_s_l(fs, rounding))
        } else {
            self.end_double(fd, fpu::cvt_d_l(fs, rounding))
        }
    }
}
