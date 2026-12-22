//! What each instruction does, by its code (16.6, 16.7 and 17.6).
//!
//! **An instruction changes nothing before it is sure to end:** exceptions, pauses and the cycles in EX come first. The exceptions to this are
//! FCR31's causes, which a floating point exception is there to show, and the caches, which a memory access that pauses has not changed yet.
//! So it can start again after a pause, and be left after an interrupt.

use crate::cop0::{register, status};
use crate::instruction::{self, Instruction};
use crate::processor::{Exception, Flow, Halt, Outcome, Vr4300};
use crate::tlb::Found;
use crate::{Bus, Size, alu, timing};

impl Flow {
    /// Goes to an address after the delay slot.
    #[inline(always)]
    const fn jump(&mut self, target: u64, pc: u64) {
        self.after = target;
        self.flags = if target <= pc { 3 } else { 1 };
    }
}

/// An exception, as what an instruction gives.
const fn raise<T>(exception: Exception) -> Outcome<T> {
    Err(Halt::Raised(exception))
}

impl Vr4300 {
    /// Runs the current instruction, but for the cycle that it takes in any case.
    #[inline(always)]
    pub(crate) fn execute<B: Bus>(&mut self, bus: &mut B, flow: &mut Flow) -> Outcome {
        let i = Instruction(self.pipe.word);
        let (rs, rt) = (self.get(i.rs()), self.get(i.rt()));
        match i.opcode() {
            0x00 => return self.special(i, rs, rt, flow),
            0x01 => return self.immediate(i, rs, flow),
            // J and JAL. The target is in the same 256 MB as the delay slot.
            0x02 => flow.jump(i.jump(self.slot()), self.pipe.pc),
            0x03 => {
                self.set(31, self.return_address());
                flow.jump(i.jump(self.slot()), self.pipe.pc);
            }
            // BEQ, BNE, BLEZ and BGTZ, and then the ones that are likely.
            0x04 => self.branch(flow, i, rs == rt),
            0x05 => self.branch(flow, i, rs != rt),
            0x06 => self.branch(flow, i, rs as i64 <= 0),
            0x07 => self.branch(flow, i, rs as i64 > 0),
            0x14 => self.branch_likely(flow, i, rs == rt),
            0x15 => self.branch_likely(flow, i, rs != rt),
            0x16 => self.branch_likely(flow, i, rs as i64 <= 0),
            0x17 => self.branch_likely(flow, i, rs as i64 > 0),
            // ADDI and ADDIU.
            0x08 => match alu::add(rs, i.signed()) {
                Some(sum) => self.set(i.rt(), sum),
                None => return raise(Exception::Overflow),
            },
            0x09 => self.set(i.rt(), alu::word(rs.wrapping_add(i.signed()))),
            // SLTI and SLTIU.
            0x0A => self.set(i.rt(), u64::from((rs as i64) < i.signed() as i64)),
            0x0B => self.set(i.rt(), u64::from(rs < i.signed())),
            // ANDI, ORI, XORI and LUI.
            0x0C => self.set(i.rt(), rs & i.unsigned()),
            0x0D => self.set(i.rt(), rs | i.unsigned()),
            0x0E => self.set(i.rt(), rs ^ i.unsigned()),
            0x0F => self.set(i.rt(), i.signed() << 16),
            // The branches on a coprocessor's condition are here, so that nothing else needs `flow`.
            0x10 if i.rs() == 8 => {
                if let Some(exception) = self.raises_early() {
                    return raise(exception);
                }
                // The condition is CH in Status, which only software changes (figure 6-6).
                return self.branch_on(flow, i, self.cop0.status & status::CH != 0);
            }
            0x10 => return self.system_instruction(i, rt),
            0x11 if i.rs() == 8 => {
                self.need_unit(1)?;
                return self.branch_on(flow, i, self.cop1.condition());
            }
            0x11 => return self.float_instruction(i, rt),
            // DADDI and DADDIU.
            0x18 => {
                self.need_64()?;
                match alu::dadd(rs, i.signed()) {
                    Some(sum) => self.set(i.rt(), sum),
                    None => return raise(Exception::Overflow),
                }
            }
            0x19 => {
                self.need_64()?;
                self.set(i.rt(), rs.wrapping_add(i.signed()));
            }
            // LDL and LDR.
            0x1A => {
                self.need_64()?;
                let address = self.address(rs, i.signed());
                let memory = self.load_around_byte(bus, address, Size::Double)?;
                self.set_loaded(i.rt(), alu::ldl(rt, memory, self.turned(address)));
            }
            0x1B => {
                self.need_64()?;
                let address = self.address(rs, i.signed());
                let memory = self.load_around_byte(bus, address, Size::Double)?;
                self.set_loaded(i.rt(), alu::ldr(rt, memory, self.turned(address)));
            }
            // LB, LH, LWL, LW, LBU, LHU, LWR and LWU.
            0x20 => {
                let value = self.load(bus, self.address(rs, i.signed()), Size::Byte)?;
                self.set_loaded(i.rt(), value as i8 as u64);
            }
            0x21 => {
                let value = self.load(bus, self.address(rs, i.signed()), Size::Half)?;
                self.set_loaded(i.rt(), value as i16 as u64);
            }
            0x22 => {
                let address = self.address(rs, i.signed());
                let memory = self.load_around_byte(bus, address, Size::Word)? as u32;
                self.set_loaded(i.rt(), alu::lwl(rt, memory, self.turned(address)));
            }
            0x23 => {
                let value = self.load(bus, self.address(rs, i.signed()), Size::Word)?;
                self.set_loaded(i.rt(), alu::word(value));
            }
            0x24 => {
                let value = self.load(bus, self.address(rs, i.signed()), Size::Byte)?;
                self.set_loaded(i.rt(), value);
            }
            0x25 => {
                let value = self.load(bus, self.address(rs, i.signed()), Size::Half)?;
                self.set_loaded(i.rt(), value);
            }
            0x26 => {
                let address = self.address(rs, i.signed());
                let memory = self.load_around_byte(bus, address, Size::Word)? as u32;
                let wide = self.scratch.space.wide;
                self.set_loaded(i.rt(), alu::lwr(rt, memory, self.turned(address), wide));
            }
            0x27 => {
                self.need_64()?;
                let value = self.load(bus, self.address(rs, i.signed()), Size::Word)?;
                self.set_loaded(i.rt(), value);
            }
            // SB, SH, SWL, SW, SDL, SDR and SWR.
            0x28 => self.store(bus, self.address(rs, i.signed()), Size::Byte, rt)?,
            0x29 => self.store(bus, self.address(rs, i.signed()), Size::Half, rt)?,
            0x2A => {
                let address = self.address(rs, i.signed());
                self.store_part(bus, address, alu::swl(rt, self.turned(address)))?;
            }
            0x2B => self.store(bus, self.address(rs, i.signed()), Size::Word, rt)?,
            0x2C => {
                self.need_64()?;
                let address = self.address(rs, i.signed());
                self.store_part(bus, address, alu::sdl(rt, self.turned(address)))?;
            }
            0x2D => {
                self.need_64()?;
                let address = self.address(rs, i.signed());
                self.store_part(bus, address, alu::sdr(rt, self.turned(address)))?;
            }
            0x2E => {
                let address = self.address(rs, i.signed());
                self.store_part(bus, address, alu::swr(rt, self.turned(address)))?;
            }
            0x2F => {
                self.need_unit(0)?;
                self.cache(bus, i)?;
            }
            // LL and LLD.
            0x30 => {
                let value = self.link(bus, self.address(rs, i.signed()), Size::Word)?;
                self.set_loaded(i.rt(), alu::word(value));
            }
            0x34 => {
                self.need_64()?;
                let value = self.link(bus, self.address(rs, i.signed()), Size::Double)?;
                self.set_loaded(i.rt(), value);
            }
            // LWC1, LDC1 and LD.
            0x31 => {
                self.need_unit(1)?;
                let value = self.load(bus, self.address(rs, i.signed()), Size::Word)?;
                self.set_half(i.rt(), value as u32);
                self.delay_float(i.rt());
            }
            0x35 => {
                self.need_unit(1)?;
                let value = self.load(bus, self.address(rs, i.signed()), Size::Double)?;
                self.set_double(i.rt(), value);
                self.delay_float(i.rt());
            }
            0x37 => {
                self.need_64()?;
                let value = self.load(bus, self.address(rs, i.signed()), Size::Double)?;
                self.set_loaded(i.rt(), value);
            }
            // SC and SCD.
            0x38 => self.store_if_linked(bus, i, Size::Word)?,
            0x3C => {
                self.need_64()?;
                self.store_if_linked(bus, i, Size::Double)?;
            }
            // SWC1, SDC1 and SD.
            0x39 => {
                self.need_unit(1)?;
                let value = u64::from(self.half(i.rt()));
                self.store(bus, self.address(rs, i.signed()), Size::Word, value)?;
            }
            0x3D => {
                self.need_unit(1)?;
                let value = self.double(i.rt());
                self.store(bus, self.address(rs, i.signed()), Size::Double, value)?;
            }
            0x3F => {
                self.need_64()?;
                self.store(bus, self.address(rs, i.signed()), Size::Double, rt)?;
            }
            // Those of CP2, which does not exist: when CU2 is set, **they do nothing, as a guess.** BC2 sees a condition that is false,
            // also a guess. The manual names them (figure 16-1), and only says that CP3's are reserved (1.4.5).
            0x12 | 0x32 | 0x36 | 0x3A | 0x3E => {
                if let Some(exception) = self.raises_early() {
                    return raise(exception);
                }
                if i.opcode() == 0x12 && i.rs() == 8 {
                    return self.branch_on(flow, i, false);
                }
            }
            _ => return raise(Exception::Reserved),
        }
        Ok(())
    }

    /// A 64-bit instruction (6.4.13).
    #[inline(always)]
    const fn need_64(&self) -> Outcome {
        if self.scratch.wide { Ok(()) } else { raise(Exception::Reserved) }
    }

    /// An instruction of a coprocessor (6.4.12).
    #[inline(always)]
    const fn need_unit(&self, unit: u8) -> Outcome {
        if self.is_usable(unit) { Ok(()) } else { raise(Exception::Unusable(unit)) }
    }

    /// The address of the delay slot. **A branch in a delay slot is undefined,** and its own slot is always the instruction after it here.
    /// What is run after it is what was fetched, which is where the first branch goes.
    #[inline(always)]
    const fn slot(&self) -> u64 {
        self.pipe.pc.wrapping_add(4)
    }

    /// Where a jump that links comes back to: after its delay slot.
    #[inline(always)]
    const fn return_address(&self) -> u64 {
        self.pipe.pc.wrapping_add(8)
    }

    /// Branches, if the condition is true. The next instruction is in a delay slot either way.
    #[inline(always)]
    const fn branch(&self, flow: &mut Flow, i: Instruction, taken: bool) {
        if taken {
            flow.after = i.branch(self.slot());
        }
        flow.flags = if flow.after <= self.pipe.pc { 3 } else { 1 };
    }

    /// The same, but the delay slot does nothing if the branch is not taken (3.2.3). It has been fetched by then, and goes through the
    /// pipeline, so **it takes its cycle. The manual does not say so in words.** Nothing that its fetch found matters.
    /// When an interrupt comes in it, the branch is run again.
    #[inline(always)]
    fn branch_likely(&mut self, flow: &mut Flow, i: Instruction, taken: bool) {
        self.branch(flow, i, taken);
        if !taken {
            self.drop_slot();
        }
    }

    /// Makes the next instruction one that does nothing.
    fn drop_slot(&mut self) {
        self.pipe.next_word = 0;
        if self.pipe.fault != crate::processor::Fault::None {
            self.pipe.fault = crate::processor::Fault::None;
            self.refresh();
        }
    }

    /// Writes what a load gave. The next instruction's EX has to wait for it (4.6.5). **That this is also
    /// so for SC, SCD, MFC0 and DMFC0 is a guess:** SC knows its result in DC, and CP0's registers are read in DC (4.6.9).
    #[inline(always)]
    const fn set_loaded(&mut self, number: usize, value: u64) {
        self.set(number, value);
        self.pipe.needed = instruction::general(number);
    }

    /// SC and SCD.
    fn store_if_linked<B: Bus>(&mut self, bus: &mut B, i: Instruction, size: Size) -> Outcome {
        let address = self.address(self.get(i.rs()), i.signed());
        let linked = self.registers.linked;
        if linked {
            self.store(bus, address, size, self.get(i.rt()))?;
        } else {
            self.check_store(address, size)?;
        }
        self.set_loaded(i.rt(), u64::from(linked));
        Ok(())
    }

    /// Traps if the condition is true.
    #[inline(always)]
    const fn trap(condition: bool) -> Outcome {
        if condition { raise(Exception::Trap) } else { Ok(()) }
    }

    /// The instructions with opcode 0, by their function.
    #[inline(always)]
    fn special(&mut self, i: Instruction, rs: u64, rt: u64, flow: &mut Flow) -> Outcome {
        let rd = i.rd();
        let function = i.function();
        match function {
            // SLL, SRL and SRA, and the ones that take the number of bits from a register.
            0x00 => self.set(rd, alu::sll(rt, i.sa())),
            0x02 => self.set(rd, alu::srl(rt, i.sa())),
            0x03 => self.set(rd, alu::sra(rt, i.sa())),
            0x04 => self.set(rd, alu::sll(rt, rs as u32)),
            0x06 => self.set(rd, alu::srl(rt, rs as u32)),
            0x07 => self.set(rd, alu::sra(rt, rs as u32)),
            // JR and JALR. If both registers of JALR are the same, the result is undefined, and here it goes to the old value.
            0x08 => flow.jump(self.address(rs, 0), self.pipe.pc),
            0x09 => {
                self.set(rd, self.return_address());
                flow.jump(self.address(rs, 0), self.pipe.pc);
            }
            0x0C => return raise(Exception::Syscall),
            0x0D => return raise(Exception::Break),
            // SYNC does nothing on this processor (16.6).
            0x0F => {}
            // MFHI, MTHI, MFLO and MTLO. What is undefined after some of them (16.6) is not here: they always do what they say.
            0x10 => self.set(rd, self.registers.hi),
            0x11 => self.registers.hi = rs,
            0x12 => self.set(rd, self.registers.lo),
            0x13 => self.registers.lo = rs,
            // DSLLV, DSRLV and DSRAV.
            0x14 => {
                self.need_64()?;
                self.set(rd, rt << (rs & 63));
            }
            0x16 => {
                self.need_64()?;
                self.set(rd, rt >> (rs & 63));
            }
            0x17 => {
                self.need_64()?;
                self.set(rd, (rt as i64 >> (rs & 63)) as u64);
            }
            0x18..=0x1F => return self.multiply_divide(function, rs, rt),
            // ADD, ADDU, SUB and SUBU.
            0x20 => match alu::add(rs, rt) {
                Some(sum) => self.set(rd, sum),
                None => return raise(Exception::Overflow),
            },
            0x21 => self.set(rd, alu::word(rs.wrapping_add(rt))),
            0x22 => match alu::sub(rs, rt) {
                Some(difference) => self.set(rd, difference),
                None => return raise(Exception::Overflow),
            },
            0x23 => self.set(rd, alu::word(rs.wrapping_sub(rt))),
            // AND, OR, XOR and NOR.
            0x24 => self.set(rd, rs & rt),
            0x25 => self.set(rd, rs | rt),
            0x26 => self.set(rd, rs ^ rt),
            0x27 => self.set(rd, !(rs | rt)),
            // SLT and SLTU.
            0x2A => self.set(rd, u64::from((rs as i64) < rt as i64)),
            0x2B => self.set(rd, u64::from(rs < rt)),
            // DADD, DADDU, DSUB and DSUBU.
            0x2C => {
                self.need_64()?;
                match alu::dadd(rs, rt) {
                    Some(sum) => self.set(rd, sum),
                    None => return raise(Exception::Overflow),
                }
            }
            0x2D => {
                self.need_64()?;
                self.set(rd, rs.wrapping_add(rt));
            }
            0x2E => {
                self.need_64()?;
                match alu::dsub(rs, rt) {
                    Some(difference) => self.set(rd, difference),
                    None => return raise(Exception::Overflow),
                }
            }
            0x2F => {
                self.need_64()?;
                self.set(rd, rs.wrapping_sub(rt));
            }
            // TGE, TGEU, TLT, TLTU, TEQ and TNE.
            0x30 => return Self::trap(rs as i64 >= rt as i64),
            0x31 => return Self::trap(rs >= rt),
            0x32 => return Self::trap((rs as i64) < rt as i64),
            0x33 => return Self::trap(rs < rt),
            0x34 => return Self::trap(rs == rt),
            0x36 => return Self::trap(rs != rt),
            // DSLL, DSRL and DSRA, and the ones that shift by 32 more.
            0x38 | 0x3C => {
                self.need_64()?;
                self.set(rd, rt << (i.sa() | (function & 4) << 3));
            }
            0x3A | 0x3E => {
                self.need_64()?;
                self.set(rd, rt >> (i.sa() | (function & 4) << 3));
            }
            0x3B | 0x3F => {
                self.need_64()?;
                self.set(rd, (rt as i64 >> (i.sa() | (function & 4) << 3)) as u64);
            }
            _ => return raise(Exception::Reserved),
        }
        Ok(())
    }

    /// MULT to DDIVU. The whole pipeline waits for them (3.2.2).
    ///
    /// **MULTIPLICATION BUG: not here, and off.** This is its place, with MUL in `cop1`. Public descriptions say when some
    /// processors multiply wrongly, but not what the wrong result is. They were not used here, and nothing was made up.
    #[inline(never)]
    pub(crate) fn multiply_divide(&mut self, function: u32, rs: u64, rt: u64) -> Outcome {
        if function & 4 != 0 {
            self.need_64()?;
        }
        self.spend(timing::multiply_divide(function))?;
        let alu::HiLo { hi, lo } = match function {
            0x18 => alu::mult(rs, rt),
            0x19 => alu::multu(rs, rt),
            0x1A => alu::div(rs, rt),
            0x1B => alu::divu(rs, rt),
            0x1C => alu::dmult(rs, rt),
            0x1D => alu::dmultu(rs, rt),
            0x1E => alu::ddiv(rs, rt),
            _ => alu::ddivu(rs, rt),
        };
        self.registers.hi = hi;
        self.registers.lo = lo;
        Ok(())
    }

    /// The instructions with opcode 1, by their field rt.
    #[inline(always)]
    fn immediate(&mut self, i: Instruction, rs: u64, flow: &mut Flow) -> Outcome {
        let value = i.signed();
        match i.rt() {
            // BLTZ and BGEZ, likely or not.
            0x00 => self.branch(flow, i, (rs as i64) < 0),
            0x01 => self.branch(flow, i, rs as i64 >= 0),
            0x02 => self.branch_likely(flow, i, (rs as i64) < 0),
            0x03 => self.branch_likely(flow, i, rs as i64 >= 0),
            // TGEI, TGEIU, TLTI, TLTIU, TEQI and TNEI. All have the immediate's sign (16.6). Table 3-18 says otherwise for two of them.
            0x08 => return Self::trap(rs as i64 >= value as i64),
            0x09 => return Self::trap(rs >= value),
            0x0A => return Self::trap((rs as i64) < value as i64),
            0x0B => return Self::trap(rs < value),
            0x0C => return Self::trap(rs == value),
            0x0E => return Self::trap(rs != value),
            // BLTZAL and BGEZAL, likely or not. They always link.
            0x10 => {
                self.set(31, self.return_address());
                self.branch(flow, i, (rs as i64) < 0);
            }
            0x11 => {
                self.set(31, self.return_address());
                self.branch(flow, i, rs as i64 >= 0);
            }
            0x12 => {
                self.set(31, self.return_address());
                self.branch_likely(flow, i, (rs as i64) < 0);
            }
            0x13 => {
                self.set(31, self.return_address());
                self.branch_likely(flow, i, rs as i64 >= 0);
            }
            _ => return raise(Exception::Reserved),
        }
        Ok(())
    }

    /// The branches on a coprocessor's condition, by the field rt.
    #[inline(always)]
    fn branch_on(&mut self, flow: &mut Flow, i: Instruction, condition: bool) -> Outcome {
        match i.rt() {
            0 => self.branch(flow, i, !condition),
            1 => self.branch(flow, i, condition),
            2 => self.branch_likely(flow, i, !condition),
            3 => self.branch_likely(flow, i, condition),
            _ => return raise(Exception::Reserved),
        }
        Ok(())
    }

    /// CP0's instructions.
    #[inline(never)]
    fn system_instruction(&mut self, i: Instruction, rt: u64) -> Outcome {
        if let Some(exception) = self.raises_early() {
            return raise(exception);
        }
        if i.rs() & !1 == 0 {
            // They change with time, so a loop that reads them is not the same each time ([`crate::wait`])
            match i.rd() {
                register::COUNT => self.scratch.watch.read_count(),
                register::RANDOM => self.scratch.effects += 1,
                _ => {}
            }
        }
        match i.rs() {
            0 => self.set_loaded(i.rt(), alu::word(self.system(i.rd()))),
            1 => self.set_loaded(i.rt(), self.system(i.rd())),
            4 => self.write_system_later(i.rd(), alu::word(rt)),
            5 => self.write_system_later(i.rd(), rt),
            // CFC0 and CTC0 do nothing ([`Instruction::kind`]). Codes with a gamma were refused above.
            2 | 6 => {}
            _ => return self.tlb_instruction(i),
        }
        Ok(())
    }

    /// MTC0 and DMTC0. The value is in the register some instructions later.
    fn write_system_later(&mut self, number: usize, value: u64) {
        self.cop0.write_later(number, value, self.instructions);
        self.scratch.limit = 0;
    }

    /// TLBR, TLBWI, TLBWR, TLBP and ERET. Their results are there for the next instruction: **chapter 19 asks for some instructions between
    /// them, and what one in between sees is not known.**
    pub(crate) fn tlb_instruction(&mut self, i: Instruction) -> Outcome {
        let index = self.cop0.index as usize & 31;
        match i.function() {
            0x01 if !self.scratch.probing => {
                self.scratch.effects += 1;
                let entry = self.tlb.entries[index];
                let global = u64::from(entry.global);
                self.set_system(register::PAGE_MASK, u64::from(entry.mask));
                self.set_system(register::ENTRY_HI, entry.high);
                self.set_system(register::ENTRY_LO0, u64::from(entry.low[0]) | global);
                self.set_system(register::ENTRY_LO1, u64::from(entry.low[1]) | global);
            }
            0x02 if !self.scratch.probing => {
                self.scratch.effects += 1;
                self.write_entry(index);
            }
            0x06 if !self.scratch.probing => {
                self.scratch.effects += 1;
                self.write_entry(self.cop0.random(self.instructions) as usize);
            }
            0x08 => {
                self.scratch.effects += 1;
                let (high, wide) = (self.cop0.entry_hi, self.scratch.space.wide);
                self.cop0.index = match self.tlb.find(high, high as u8, wide) {
                    Found::One(number) => number as u32,
                    // The other bits are undefined without a match, and all of it with several. That they are 0, and that
                    // several are none, are guesses.
                    _ => 1 << 31,
                };
            }
            0x18 => return self.return_from_exception(),
            // "Invalid, but does not cause reserved instruction exceptions" (figure 16-1).
            _ => {}
        }
        Ok(())
    }

    /// Writes an entry of the TLB from the registers.
    fn write_entry(&mut self, number: usize) {
        let (mask, high, low) = (self.cop0.page_mask, self.cop0.entry_hi, self.cop0.entry_lo);
        self.tlb.write(number, mask, high, low);
        self.forget_pages();
        self.scratch.fetch_line = u64::MAX;
        self.scratch.fetch_user_page = [u64::MAX; 2];
    }

    /// ERET.
    fn return_from_exception(&mut self) -> Outcome {
        let target = if self.cop0.status & status::ERL != 0 {
            self.cop0.status &= !status::ERL;
            self.cop0.error_epc
        } else {
            self.cop0.status &= !status::EXL;
            self.cop0.epc
        };
        self.registers.linked = false;
        self.refresh();
        self.scratch.target = self.address(target, 0);
        Err(Halt::Returned)
    }

    /// CP1's instructions, but for loads and stores.
    fn float_instruction(&mut self, i: Instruction, rt: u64) -> Outcome {
        self.need_unit(1)?;
        match i.rs() {
            // MFC1, DMFC1, CFC1, MTC1, DMTC1 and CTC1. Their results can be used at once (the caution in 7.5.6. 7.5.1 says
            // that MTC1 has an interlock like a load).
            0 => self.set(i.rt(), alu::word(u64::from(self.half(i.rd())))),
            1 => {
                self.need_64()?;
                self.set(i.rt(), self.double(i.rd()));
            }
            2 => self.set(i.rt(), alu::word(u64::from(self.read_control(i.rd())))),
            4 => self.set_half(i.rd(), rt as u32),
            5 => {
                self.need_64()?;
                self.set_double(i.rd(), rt);
            }
            6 => return self.write_control(i.rd(), rt as u32),
            _ => return self.compute(i),
        }
        Ok(())
    }
}
