//! **Portable fast HLE VR4300 interpreter** for hosts without native x86-64 JIT (such as WebAssembly).
//!
//! Runs directly against contiguous RDRAM (`Bus::fastmem_rdram_slice`) with zero I-cache, D-cache,
//! or 5-stage pipeline simulation overhead, reusing [`Vr4300`]'s existing `hle_*` helpers and
//! falling back transparently to `hle_step_interp` for MMIO, unaligned/TLB accesses, exceptions,
//! and rare system instructions. 100% safe Rust (`#![forbid(unsafe_code)]`).

use crate::Bus;
use crate::cop0::register;
use crate::processor::{Cause, Fault, Stage, Vr4300};
use crate::space::{KSEG0, SEGMENT};

/// COP0 `Status.CU1` (bit 29): floating-point coprocessor usable.
const STATUS_CU1: u32 = 1 << 29;

/// Reason the tight direct-RDRAM inner loop yielded back to the outer bus/event driver.
enum Yield {
    /// Reached cycle `limit` (or `stop_at`) at a clean instruction boundary.
    Limit,
    /// Encountered an MMIO access, non-RDRAM PC, TLB miss, rare system op, or potential exception;
    /// execute the instruction at `pc` (or its branch+delay-slot pair) via `hle_step_interp`.
    Fallback,
    /// Executed an inline `ERET` or `MTC0` that changed `limit` / `hle_can_enter`.
    Resync,
}

#[inline(always)]
fn sign_ext32(v: u32) -> u64 {
    i64::from(v as i32) as u64
}

#[inline(always)]
fn sign_ext16(v: u32) -> u64 {
    i64::from(v as u16 as i16) as u64
}

#[inline(always)]
fn mark_dirty(dirty: &mut [u64; 32], phys: u32) {
    let page = (phys >> 12) as usize;
    if page < 2048 {
        dirty[page >> 6] |= 1u64 << (page & 63);
    }
}

impl Vr4300 {
    /// Runs the processor in portable fast HLE direct-RDRAM mode until `until` or `bus.stop_at()`.
    ///
    /// `count_per_op` sets the cycle increment per executed instruction (stock N64 HLE uses `2`).
    /// Falls back automatically to [`Self::run`] whenever RDRAM is not straight/plain or the CPU
    /// is outside a clean Kernel-mode boundary.
    pub fn run_fast_hle<B: Bus>(&mut self, bus: &mut B, until: u64, count_per_op: u32) {
        let cpo = u64::from(count_per_op.clamp(1, 8));
        let mut dirty_pages = [0u64; 32];
        let mut any_dirty = false;
        let mut dcache_clean = false;
        let mut pipe_synced = true;

        loop {
            if !self.hle_can_enter() {
                if any_dirty {
                    bus.fastmem_commit_dirty(&mut dirty_pages);
                    any_dirty = false;
                }
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                    pipe_synced = true;
                }
                let (keep, touched) = self.hle_step_interp(bus, until);
                if touched {
                    dcache_clean = false;
                }
                if !keep {
                    return;
                }
                continue;
            }

            let stop = until.min(bus.stop_at());
            let mut limit = self.scratch.limit.min(stop);
            if self.now >= limit {
                if any_dirty {
                    bus.fastmem_commit_dirty(&mut dirty_pages);
                    any_dirty = false;
                }
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                    pipe_synced = true;
                }
                if !self.attend(bus, until) {
                    return;
                }
                // `attend()` sets `scratch.limit = 0` whenever `must_look` is active (such as a
                // delayed `MTC0` write in `cop0.waiting`, wait-loop watching, or pending fault).
                // Step once with the exact interpreter so `instructions` advances and clears
                // `must_look`, guaranteeing forward progress and preventing a zero-limit spin.
                let stop_after = until.min(bus.stop_at());
                limit = self.scratch.limit.min(stop_after);
                if !self.hle_can_enter() || self.now >= limit {
                    let (keep, touched) = self.hle_step_interp(bus, until);
                    if touched {
                        self.flush_and_clear_dcache(bus);
                        dcache_clean = true;
                    }
                    if !keep {
                        return;
                    }
                    continue;
                }
            }

            if !dcache_clean {
                self.flush_and_clear_dcache(bus);
                dcache_clean = true;
            }

            let rdp_mask = bus.fastmem_rdp_write_mask();

            // Borrow RDRAM directly for the tight inner loop, then release before any bus calls.
            enum InnerStep {
                Ran(Yield),
                NonRdramPc,
                NonPlainRdram,
            }
            let step = if let Some(rdram) = bus.fastmem_rdram_slice() {
                let len = rdram.len() as u32;
                if self.fast_code_phys(self.pipe.pc, len).is_none() {
                    InnerStep::NonRdramPc
                } else {
                    let y = self.run_fast_hle_inner(
                        rdram,
                        limit,
                        cpo,
                        rdp_mask,
                        &mut dirty_pages,
                        &mut any_dirty,
                    );
                    pipe_synced = false;
                    InnerStep::Ran(y)
                }
            } else {
                InnerStep::NonPlainRdram
            };

            if any_dirty {
                bus.fastmem_commit_dirty(&mut dirty_pages);
                any_dirty = false;
            }

            match step {
                InnerStep::NonPlainRdram => {
                    // Non-plain RDRAM (e.g. MI repeat/fill mode): run exact interpreter.
                    if !pipe_synced {
                        self.sync_pipe_for_interp_from_bus(bus);
                    }
                    self.run(bus, until);
                    return;
                }
                InnerStep::NonRdramPc => {
                    // Unmapped KUSEG TLB page, ROM, SP IMEM/DMEM, or unaligned PC: step the exact
                    // interpreter WITHOUT resetting `Stage::Refill`/`Stage::Fetch` on subsequent
                    // iterations so instruction fetch and TLBL exceptions complete cleanly.
                    if !pipe_synced {
                        self.sync_pipe_for_interp_from_bus(bus);
                        pipe_synced = true;
                    }
                    let (keep, touched) = self.hle_step_interp(bus, until);
                    if touched {
                        self.flush_and_clear_dcache(bus);
                        dcache_clean = true;
                    }
                    if !keep {
                        return;
                    }
                }
                InnerStep::Ran(Yield::Limit | Yield::Resync) => {
                    // Handled uniformly at the top of the loop (syncs pipe, attends, and steps
                    // exact interpreter if `attend()` leaves `limit == 0`).
                }
                InnerStep::Ran(Yield::Fallback) => {
                    // Execute the single slow instruction (or branch + delay slot) with exact
                    // interpreter. If `next` was unmapped and `sync_pipe_for_interp_from_bus` set
                    // `Stage::Refill`, finish Refill/Fetch before executing the fallback instruction.
                    if !pipe_synced {
                        self.sync_pipe_for_interp_from_bus(bus);
                        pipe_synced = true;
                    }
                    while matches!(self.pipe.stage, Stage::Refill | Stage::Fetch) {
                        let (keep, touched) = self.hle_step_interp(bus, until);
                        if touched {
                            self.flush_and_clear_dcache(bus);
                            dcache_clean = true;
                        }
                        if !keep {
                            return;
                        }
                        if !matches!(self.pipe.fault, Fault::None) {
                            break;
                        }
                    }
                    let (keep, touched) = self.hle_step_interp(bus, until);
                    if touched {
                        self.flush_and_clear_dcache(bus);
                        dcache_clean = true;
                    }
                    if !keep {
                        return;
                    }
                }
            }
        }
    }

    /// Synchronizes minimal pipeline state so `attend` / `hle_step_interp` resumes cleanly at `self.pipe.pc`.
    fn sync_pipe_for_interp_from_bus<B: Bus>(&mut self, bus: &mut B) {
        self.scratch.watch.leave_interpreter();
        self.hle_clear_icache();
        let pc = self.pipe.pc;
        let next = pc.wrapping_add(4);
        self.pipe.next = next;
        self.pipe.delayed = false;
        self.pipe.needed = 0;
        self.pipe.waited = 0;
        self.pipe.waited_fetch = 0;
        self.pipe.after_store = 0;
        self.pipe.filled_at = 0;
        self.scratch.fetch_line = u64::MAX;

        if let Some(rdram) = bus.fastmem_rdram_slice() {
            let len = rdram.len() as u32;
            let p0 = self.fast_code_phys(pc, len);
            let p1 = self.fast_code_phys(next, len);
            if let (Some(i0), Some(i1)) = (p0, p1) {
                let a0 = i0 as usize;
                let a1 = i1 as usize;
                self.pipe.stage = Stage::Start;
                self.pipe.fault = Fault::None;
                self.pipe.word =
                    u32::from_be_bytes([rdram[a0], rdram[a0 + 1], rdram[a0 + 2], rdram[a0 + 3]]);
                self.pipe.next_word =
                    u32::from_be_bytes([rdram[a1], rdram[a1 + 1], rdram[a1 + 2], rdram[a1 + 3]]);
                return;
            }
        }
        self.code.tags.fill(0);
        self.pipe.stage = Stage::Refill;
        self.pipe.fault = Fault::None;
        self.scratch.limit = 0;
    }

    #[inline(always)]
    fn fast_code_phys(&mut self, pc: u64, rdram_len: u32) -> Option<u32> {
        if (pc & 3) != 0 {
            return None;
        }
        let off0 = pc.wrapping_sub(KSEG0);
        if off0 < u64::from(rdram_len) {
            return Some(off0 as u32);
        }
        let off1 = pc.wrapping_sub(KSEG0 + SEGMENT);
        if off1 < u64::from(rdram_len) {
            return Some(off1 as u32);
        }
        self.hle_code_phys(pc, rdram_len)
    }

    /// Fast direct-RDRAM physical translation for data accesses (KSEG0, KSEG1, or cached TLB page).
    #[inline(always)]
    fn fast_data_phys(
        &mut self,
        addr: u64,
        align: u64,
        is_write: bool,
        rdram_len: u32,
    ) -> Option<u32> {
        if (addr & align) != 0 {
            return None;
        }
        let off0 = addr.wrapping_sub(KSEG0);
        if off0 < u64::from(rdram_len) {
            return Some(off0 as u32);
        }
        let off1 = addr.wrapping_sub(KSEG0 + SEGMENT);
        if off1 < u64::from(rdram_len) {
            return Some(off1 as u32);
        }
        let cause = if is_write { Cause::Store } else { Cause::Load };
        if let Ok((phys, _)) = self.translate(addr, cause)
            && phys < rdram_len
        {
            return Some(phys);
        }
        None
    }

    #[inline(always)]
    fn fp_read_u32(&self, r: usize) -> u32 {
        if self.has_wide_floats() || (r & 1) == 0 {
            self.cop1.registers[r] as u32
        } else {
            (self.cop1.registers[r & 30] >> 32) as u32
        }
    }

    #[inline(always)]
    fn fp_write_u32(&mut self, r: usize, v: u32) {
        if self.has_wide_floats() || (r & 1) == 0 {
            self.cop1.registers[r] = (self.cop1.registers[r] & !0xFFFF_FFFF) | u64::from(v);
        } else {
            self.cop1.registers[r & 30] =
                (self.cop1.registers[r & 30] & 0xFFFF_FFFF) | (u64::from(v) << 32);
        }
    }

    #[inline(always)]
    fn fp_dbl_idx(&self, r: usize) -> usize {
        if self.has_wide_floats() { r } else { r & 30 }
    }

    /// Executes one non-branch instruction directly on `rdram`.
    /// Returns `Ok(resync)` on success (`resync == true` if `MTC0`/`ERET` modified limit),
    /// or `Err(())` to delegate to `hle_step_interp` with ZERO state mutated.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn exec_fast_nonbranch(
        &mut self,
        word: u32,
        rdram: &mut [u8],
        rdram_len: u32,
        rdp_mask: u64,
        dirty_pages: &mut [u64; 32],
        any_dirty: &mut bool,
        now: u64,
        insns: u64,
    ) -> Result<bool, ()> {
        if word == 0 {
            return Ok(false); // NOP
        }
        let op = word >> 26;
        let rs = ((word >> 21) & 31) as usize;
        let rt = ((word >> 16) & 31) as usize;

        match op {
            // SPECIAL
            0x00 => {
                let rd = ((word >> 11) & 31) as usize;
                let sa = (word >> 6) & 31;
                let funct = word & 0x3F;
                match funct {
                    0x00 => self.set(rd, sign_ext32((self.get(rt) as u32) << sa)), // SLL
                    0x02 => self.set(rd, sign_ext32((self.get(rt) as u32) >> sa)), // SRL
                    0x03 => self.set(rd, sign_ext32(((self.get(rt) as i32) >> sa) as u32)), // SRA
                    0x04 => {
                        let sh = (self.get(rs) as u32) & 31;
                        self.set(rd, sign_ext32((self.get(rt) as u32) << sh));
                    }
                    0x06 => {
                        let sh = (self.get(rs) as u32) & 31;
                        self.set(rd, sign_ext32((self.get(rt) as u32) >> sh));
                    }
                    0x07 => {
                        let sh = (self.get(rs) as u32) & 31;
                        self.set(rd, sign_ext32(((self.get(rt) as i32) >> sh) as u32));
                    }
                    0x0F => {}                                // SYNC
                    0x10 => self.set(rd, self.registers.hi),  // MFHI
                    0x11 => self.registers.hi = self.get(rs), // MTHI
                    0x12 => self.set(rd, self.registers.lo),  // MFLO
                    0x13 => self.registers.lo = self.get(rs), // MTLO
                    0x14 => {
                        let sh = (self.get(rs) as u32) & 63;
                        self.set(rd, self.get(rt) << sh);
                    }
                    0x16 => {
                        let sh = (self.get(rs) as u32) & 63;
                        self.set(rd, self.get(rt) >> sh);
                    }
                    0x17 => {
                        let sh = (self.get(rs) as u32) & 63;
                        self.set(rd, ((self.get(rt) as i64) >> sh) as u64);
                    }
                    0x18..=0x1F => self.hle_mult_div(word), // MULT..DDIVU
                    0x20 => {
                        // ADD (signed overflow raises exception -> fallback on overflow)
                        let (res, ovf) = (self.get(rs) as i32).overflowing_add(self.get(rt) as i32);
                        if ovf {
                            return Err(());
                        }
                        self.set(rd, i64::from(res) as u64);
                    }
                    0x21 => self.set(
                        rd,
                        sign_ext32((self.get(rs) as u32).wrapping_add(self.get(rt) as u32)),
                    ), // ADDU
                    0x22 => {
                        let (res, ovf) = (self.get(rs) as i32).overflowing_sub(self.get(rt) as i32);
                        if ovf {
                            return Err(());
                        }
                        self.set(rd, i64::from(res) as u64);
                    }
                    0x23 => self.set(
                        rd,
                        sign_ext32((self.get(rs) as u32).wrapping_sub(self.get(rt) as u32)),
                    ), // SUBU
                    0x24 => self.set(rd, self.get(rs) & self.get(rt)), // AND
                    0x25 => self.set(rd, self.get(rs) | self.get(rt)), // OR
                    0x26 => self.set(rd, self.get(rs) ^ self.get(rt)), // XOR
                    0x27 => self.set(rd, !(self.get(rs) | self.get(rt))), // NOR
                    0x2A => self.set(rd, u64::from((self.get(rs) as i64) < (self.get(rt) as i64))), // SLT
                    0x2B => self.set(rd, u64::from(self.get(rs) < self.get(rt))), // SLTU
                    0x2C => {
                        let (res, ovf) = (self.get(rs) as i64).overflowing_add(self.get(rt) as i64);
                        if ovf {
                            return Err(());
                        }
                        self.set(rd, res as u64);
                    }
                    0x2D => self.set(rd, self.get(rs).wrapping_add(self.get(rt))), // DADDU
                    0x2E => {
                        let (res, ovf) = (self.get(rs) as i64).overflowing_sub(self.get(rt) as i64);
                        if ovf {
                            return Err(());
                        }
                        self.set(rd, res as u64);
                    }
                    0x2F => self.set(rd, self.get(rs).wrapping_sub(self.get(rt))), // DSUBU
                    0x38 => self.set(rd, self.get(rt) << sa),                      // DSLL
                    0x3A => self.set(rd, self.get(rt) >> sa),                      // DSRL
                    0x3B => self.set(rd, ((self.get(rt) as i64) >> sa) as u64),    // DSRA
                    0x3C => self.set(rd, self.get(rt) << (sa + 32)),               // DSLL32
                    0x3E => self.set(rd, self.get(rt) >> (sa + 32)),               // DSRL32
                    0x3F => self.set(rd, ((self.get(rt) as i64) >> (sa + 32)) as u64), // DSRA32
                    _ => return Err(()), // SYSCALL, BREAK, TRAP, JR/JALR handled in outer loop
                }
            }
            // ADDI
            0x08 => {
                let (res, ovf) = (self.get(rs) as i32).overflowing_add(word as u16 as i16 as i32);
                if ovf {
                    return Err(());
                }
                self.set(rt, i64::from(res) as u64);
            }
            // ADDIU
            0x09 => {
                let res = (self.get(rs) as u32).wrapping_add(word as u16 as i16 as u32);
                self.set(rt, sign_ext32(res));
            }
            // SLTI
            0x0A => self.set(rt, u64::from((self.get(rs) as i64) < (sign_ext16(word) as i64))),
            // SLTIU
            0x0B => self.set(rt, u64::from(self.get(rs) < sign_ext16(word))),
            // ANDI
            0x0C => self.set(rt, self.get(rs) & u64::from(word & 0xFFFF)),
            // ORI
            0x0D => self.set(rt, self.get(rs) | u64::from(word & 0xFFFF)),
            // XORI
            0x0E => self.set(rt, self.get(rs) ^ u64::from(word & 0xFFFF)),
            // LUI
            0x0F => self.set(rt, sign_ext32((word & 0xFFFF) << 16)),
            // COP0
            0x10 => {
                let rd = ((word >> 11) & 31) as usize;
                match rs {
                    0 => {
                        // MFC0
                        self.now = now;
                        self.instructions = insns;
                        let val = self.system(rd);
                        self.set(rt, sign_ext32(val as u32));
                    }
                    1 => {
                        // DMFC0
                        self.now = now;
                        self.instructions = insns;
                        let val = self.system(rd);
                        self.set(rt, val);
                    }
                    4 if rd != register::COMPARE && rd != register::COUNT => {
                        // MTC0 (fast for Status/Cause/EntryLo/EntryHi/etc.; Count/Compare use fallback for exact timer_at)
                        self.now = now;
                        self.instructions = insns;
                        self.hle_system(word);
                        return Ok(true);
                    }
                    _ => return Err(()),
                }
            }
            // COP1 (non-branch)
            0x11 => {
                if (self.cop0.status & STATUS_CU1) == 0 {
                    return Err(());
                }
                let fs = ((word >> 11) & 31) as usize;
                match rs {
                    0 => self.set(rt, sign_ext32(self.fp_read_u32(fs))), // MFC1
                    1 => self.set(rt, self.cop1.registers[self.fp_dbl_idx(fs)]), // DMFC1
                    2 if fs == 0 => self.set(rt, 0x0B00),                // CFC1 FCR0
                    2 if fs == 31 => self.set(rt, sign_ext32(self.cop1.control)), // CFC1 FCR31
                    4 => self.fp_write_u32(fs, self.get(rt) as u32),     // MTC1
                    5 => {
                        let idx = self.fp_dbl_idx(fs);
                        self.cop1.registers[idx] = self.get(rt);
                    } // DMTC1
                    16 | 17 | 20 | 21 => {
                        // Single / Double / Word / Long FP compute
                        self.hle_float_op(word);
                    }
                    _ => return Err(()),
                }
            }
            // DADDI
            0x18 => {
                let (res, ovf) = (self.get(rs) as i64).overflowing_add(sign_ext16(word) as i64);
                if ovf {
                    return Err(());
                }
                self.set(rt, res as u64);
            }
            // DADDIU
            0x19 => self.set(rt, self.get(rs).wrapping_add(sign_ext16(word))),
            // Loads & Stores (direct RDRAM fast path; MMIO / unaligned / RDP-overlap -> fallback)
            0x20 | 0x24 => {
                // LB / LBU
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 0, false, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let b = rdram[phys as usize];
                self.set(rt, if op == 0x20 { i64::from(b as i8) as u64 } else { u64::from(b) });
            }
            0x21 | 0x25 => {
                // LH / LHU
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 1, false, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let v = u16::from_be_bytes([rdram[p], rdram[p + 1]]);
                self.set(rt, if op == 0x21 { i64::from(v as i16) as u64 } else { u64::from(v) });
            }
            0x23 | 0x27 => {
                // LW / LWU
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 3, false, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let v = u32::from_be_bytes([rdram[p], rdram[p + 1], rdram[p + 2], rdram[p + 3]]);
                self.set(rt, if op == 0x23 { sign_ext32(v) } else { u64::from(v) });
            }
            0x37 => {
                // LD
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 7, false, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let v = u64::from_be_bytes(rdram[p..p + 8].try_into().unwrap());
                self.set(rt, v);
            }
            0x31 => {
                // LWC1
                if (self.cop0.status & STATUS_CU1) == 0 {
                    return Err(());
                }
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 3, false, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let v = u32::from_be_bytes([rdram[p], rdram[p + 1], rdram[p + 2], rdram[p + 3]]);
                self.fp_write_u32(rt, v);
            }
            0x35 => {
                // LDC1
                if (self.cop0.status & STATUS_CU1) == 0 {
                    return Err(());
                }
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 7, false, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let idx = self.fp_dbl_idx(rt);
                self.cop1.registers[idx] = u64::from_be_bytes(rdram[p..p + 8].try_into().unwrap());
            }
            0x28 => {
                // SB
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 0, true, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                rdram[phys as usize] = self.get(rt) as u8;
                mark_dirty(dirty_pages, phys);
                *any_dirty = true;
            }
            0x29 => {
                // SH
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 1, true, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                rdram[p..p + 2].copy_from_slice(&(self.get(rt) as u16).to_be_bytes());
                mark_dirty(dirty_pages, phys);
                *any_dirty = true;
            }
            0x2B => {
                // SW
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 3, true, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                rdram[p..p + 4].copy_from_slice(&(self.get(rt) as u32).to_be_bytes());
                mark_dirty(dirty_pages, phys);
                *any_dirty = true;
            }
            0x3F => {
                // SD
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 7, true, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                rdram[p..p + 8].copy_from_slice(&self.get(rt).to_be_bytes());
                mark_dirty(dirty_pages, phys);
                *any_dirty = true;
            }
            0x39 => {
                // SWC1
                if (self.cop0.status & STATUS_CU1) == 0 {
                    return Err(());
                }
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 3, true, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let v = self.fp_read_u32(rt);
                rdram[p..p + 4].copy_from_slice(&v.to_be_bytes());
                mark_dirty(dirty_pages, phys);
                *any_dirty = true;
            }
            0x3D => {
                // SDC1
                if (self.cop0.status & STATUS_CU1) == 0 {
                    return Err(());
                }
                let addr = self.address(self.get(rs), sign_ext16(word));
                let phys = self.fast_data_phys(addr, 7, true, rdram_len).ok_or(())?;
                if rdp_mask != 0 && (rdp_mask & (1u64 << ((phys >> 17).min(63)))) != 0 {
                    return Err(());
                }
                let p = phys as usize;
                let v = self.cop1.registers[self.fp_dbl_idx(rt)];
                rdram[p..p + 8].copy_from_slice(&v.to_be_bytes());
                mark_dirty(dirty_pages, phys);
                *any_dirty = true;
            }
            // CACHE: D-cache ops are no-ops in direct-RDRAM mode; clear the exact interpreter's
            // I-cache tags on I-cache ops so fallback steps never execute stale overlay code.
            // Index_Load_Tag writes CP0 TagLo and unmapped/invalid addresses raise TLBL/AdEL.
            0x2F => {
                if matches!(rt, 0x04 | 0x05) {
                    return Err(());
                }
                let addr = self.address(self.get(rs), sign_ext16(word));
                if self.translate(addr, Cause::Load).is_err() {
                    return Err(());
                }
                if (rt & 3) == 0 {
                    self.hle_clear_icache();
                }
            }
            _ => return Err(()),
        }
        Ok(false)
    }

    /// Tight inner loop operating directly on `&mut [u8]` RDRAM until `limit` or a slow op.
    fn run_fast_hle_inner(
        &mut self,
        rdram: &mut [u8],
        limit: u64,
        cpo: u64,
        rdp_mask: u64,
        dirty_pages: &mut [u64; 32],
        any_dirty: &mut bool,
    ) -> Yield {
        let rdram_len = rdram.len() as u32;
        let mut pc = self.pipe.pc;
        let mut now = self.now;
        let mut insns = self.instructions;

        while now < limit {
            let Some(phys) = self.fast_code_phys(pc, rdram_len) else {
                self.pipe.pc = pc;
                self.now = now;
                self.instructions = insns;
                return Yield::Fallback;
            };
            let p = phys as usize;
            let word = u32::from_be_bytes([rdram[p], rdram[p + 1], rdram[p + 2], rdram[p + 3]]);
            let op = word >> 26;

            // Check if this instruction is a branch or jump (so branch + delay slot execute atomically).
            let is_ctrl = matches!(op, 0x01..=0x07 | 0x14..=0x17)
                || (op == 0x00 && matches!(word & 0x3F, 0x08 | 0x09))
                || (op == 0x11 && ((word >> 21) & 31) == 8);

            if !is_ctrl {
                match self.exec_fast_nonbranch(
                    word,
                    rdram,
                    rdram_len,
                    rdp_mask,
                    dirty_pages,
                    any_dirty,
                    now,
                    insns,
                ) {
                    Ok(resync) => {
                        pc = pc.wrapping_add(4);
                        now += cpo;
                        insns += 1;
                        if resync {
                            self.pipe.pc = pc;
                            self.now = now;
                            self.instructions = insns;
                            return Yield::Resync;
                        }
                    }
                    Err(()) => {
                        self.pipe.pc = pc;
                        self.now = now;
                        self.instructions = insns;
                        return Yield::Fallback;
                    }
                }
                continue;
            }

            // Control-flow instruction: evaluate condition / target BEFORE touching delay slot.
            let next_pc = pc.wrapping_add(4);
            let taken: bool;
            let mut likely = false;
            let target: u64;
            let mut link_reg: Option<usize> = None;

            match op {
                0x00 => {
                    // JR / JALR
                    let rs = ((word >> 21) & 31) as usize;
                    taken = true;
                    target = self.get(rs);
                    if (word & 0x3F) == 0x09 {
                        link_reg = Some(((word >> 11) & 31) as usize);
                    }
                }
                0x01 => {
                    // REGIMM branches
                    let rs = ((word >> 21) & 31) as usize;
                    let rt = (word >> 16) & 31;
                    let v = self.get(rs) as i64;
                    let rel = (sign_ext16(word) as i64).wrapping_shl(2) as u64;
                    target = next_pc.wrapping_add(rel);
                    match rt {
                        0x00 => taken = v < 0,  // BLTZ
                        0x01 => taken = v >= 0, // BGEZ
                        0x02 => {
                            taken = v < 0;
                            likely = true;
                        } // BLTZL
                        0x03 => {
                            taken = v >= 0;
                            likely = true;
                        } // BGEZL
                        0x10 => {
                            taken = v < 0;
                            link_reg = Some(31);
                        } // BLTZAL
                        0x11 => {
                            taken = v >= 0;
                            link_reg = Some(31);
                        } // BGEZAL
                        0x12 => {
                            taken = v < 0;
                            likely = true;
                            link_reg = Some(31);
                        } // BLTZALL
                        0x13 => {
                            taken = v >= 0;
                            likely = true;
                            link_reg = Some(31);
                        } // BGEZALL
                        _ => {
                            self.pipe.pc = pc;
                            self.now = now;
                            self.instructions = insns;
                            return Yield::Fallback;
                        }
                    }
                }
                0x02 | 0x03 => {
                    // J / JAL
                    taken = true;
                    target =
                        (next_pc & 0xFFFF_FFFF_F000_0000) | (u64::from(word & 0x03FF_FFFF) << 2);
                    if op == 0x03 {
                        link_reg = Some(31);
                    }
                }
                0x04 | 0x14 => {
                    // BEQ / BEQL
                    let rs = ((word >> 21) & 31) as usize;
                    let rt = ((word >> 16) & 31) as usize;
                    taken = self.get(rs) == self.get(rt);
                    likely = op == 0x14;
                    target = next_pc.wrapping_add((sign_ext16(word) as i64).wrapping_shl(2) as u64);
                }
                0x05 | 0x15 => {
                    // BNE / BNEL
                    let rs = ((word >> 21) & 31) as usize;
                    let rt = ((word >> 16) & 31) as usize;
                    taken = self.get(rs) != self.get(rt);
                    likely = op == 0x15;
                    target = next_pc.wrapping_add((sign_ext16(word) as i64).wrapping_shl(2) as u64);
                }
                0x06 | 0x16 => {
                    // BLEZ / BLEZL
                    let rs = ((word >> 21) & 31) as usize;
                    taken = (self.get(rs) as i64) <= 0;
                    likely = op == 0x16;
                    target = next_pc.wrapping_add((sign_ext16(word) as i64).wrapping_shl(2) as u64);
                }
                0x07 | 0x17 => {
                    // BGTZ / BGTZL
                    let rs = ((word >> 21) & 31) as usize;
                    taken = (self.get(rs) as i64) > 0;
                    likely = op == 0x17;
                    target = next_pc.wrapping_add((sign_ext16(word) as i64).wrapping_shl(2) as u64);
                }
                0x11 => {
                    // BC1F / BC1T / BC1FL / BC1TL
                    if (self.cop0.status & STATUS_CU1) == 0 {
                        self.pipe.pc = pc;
                        self.now = now;
                        self.instructions = insns;
                        return Yield::Fallback;
                    }
                    let cc = (word >> 16) & 3;
                    let cond = self.cop1.condition();
                    taken = if (cc & 1) != 0 { cond } else { !cond };
                    likely = (cc & 2) != 0;
                    target = next_pc.wrapping_add((sign_ext16(word) as i64).wrapping_shl(2) as u64);
                }
                _ => unreachable!(),
            }

            // Branch-likely not taken: nullify delay slot cleanly!
            if likely && !taken {
                if let Some(lr) = link_reg {
                    self.set(lr, next_pc.wrapping_add(4));
                }
                pc = next_pc.wrapping_add(4);
                now += cpo;
                insns += 1;
                continue;
            }

            // Fetch delay slot instruction before committing link register so fallback leaves state clean.
            let Some(ds_phys) = self.fast_code_phys(next_pc, rdram_len) else {
                self.pipe.pc = pc;
                self.now = now;
                self.instructions = insns;
                return Yield::Fallback;
            };
            let dp = ds_phys as usize;
            let ds_word =
                u32::from_be_bytes([rdram[dp], rdram[dp + 1], rdram[dp + 2], rdram[dp + 3]]);
            let ds_op = ds_word >> 26;
            let ds_is_ctrl = matches!(ds_op, 0x01..=0x07 | 0x14..=0x17)
                || (ds_op == 0x00 && matches!(ds_word & 0x3F, 0x08 | 0x09))
                || (ds_op == 0x11 && ((ds_word >> 21) & 31) == 8);
            if ds_is_ctrl {
                self.pipe.pc = pc;
                self.now = now;
                self.instructions = insns;
                return Yield::Fallback;
            }

            let saved_link = link_reg.map(|lr| (lr, self.get(lr)));
            if let Some(lr) = link_reg {
                self.set(lr, next_pc.wrapping_add(4));
            }
            match self.exec_fast_nonbranch(
                ds_word,
                rdram,
                rdram_len,
                rdp_mask,
                dirty_pages,
                any_dirty,
                now + cpo,
                insns + 1,
            ) {
                Ok(resync) => {
                    pc = if taken { target } else { next_pc.wrapping_add(4) };
                    now += cpo * 2;
                    insns += 2;
                    if resync {
                        self.pipe.pc = pc;
                        self.now = now;
                        self.instructions = insns;
                        return Yield::Resync;
                    }
                }
                Err(()) => {
                    // Restore link register so exact interpreter executes branch + delay slot cleanly.
                    if let Some((lr, old)) = saved_link {
                        self.set(lr, old);
                    }
                    self.pipe.pc = pc;
                    self.now = now;
                    self.instructions = insns;
                    return Yield::Fallback;
                }
            }
        }

        self.pipe.pc = pc;
        self.now = now;
        self.instructions = insns;
        Yield::Limit
    }

    /// **For developers:** runs portable `fast_hle` in instruction-by-instruction lockstep against
    /// the exact LLE `Vr4300` interpreter, stopping immediately on the first register, FP, PC, or
    /// RDRAM store divergence (reporting only PC, opcode/funct, register index, and XOR diff bits).
    pub fn run_fast_hle_lockstep<B: Bus>(
        &mut self,
        bus: &mut B,
        until: u64,
        count_per_op: u32,
        error: &mut Option<String>,
    ) {
        use crate::Size;

        struct ShadowBus<'a> {
            rdram: &'a [u8],
            writes: Vec<(u32, u8)>,
        }
        impl ShadowBus<'_> {
            fn byte_at(&self, addr: u32) -> u8 {
                for &(a, v) in self.writes.iter().rev() {
                    if a == addr {
                        return v;
                    }
                }
                self.rdram.get(addr as usize).copied().unwrap_or(0)
            }
            fn put(&mut self, addr: u32, bytes: &[u8]) {
                for (i, &b) in bytes.iter().enumerate() {
                    self.writes.push((addr.wrapping_add(i as u32), b));
                }
            }
        }
        impl Bus for ShadowBus<'_> {
            fn read(&mut self, _: u64, addr: u32, size: Size) -> (u64, u32) {
                let v = match size {
                    Size::Byte => u64::from(self.byte_at(addr)),
                    Size::Half => {
                        u64::from(u16::from_be_bytes([self.byte_at(addr), self.byte_at(addr + 1)]))
                    }
                    Size::Word => u64::from(u32::from_be_bytes([
                        self.byte_at(addr),
                        self.byte_at(addr + 1),
                        self.byte_at(addr + 2),
                        self.byte_at(addr + 3),
                    ])),
                    Size::Double => u64::from_be_bytes([
                        self.byte_at(addr),
                        self.byte_at(addr + 1),
                        self.byte_at(addr + 2),
                        self.byte_at(addr + 3),
                        self.byte_at(addr + 4),
                        self.byte_at(addr + 5),
                        self.byte_at(addr + 6),
                        self.byte_at(addr + 7),
                    ]),
                };
                (v, 1)
            }
            fn write(&mut self, _: u64, addr: u32, size: Size, value: u64) -> u32 {
                match size {
                    Size::Byte => self.put(addr, &[value as u8]),
                    Size::Half => self.put(addr, &(value as u16).to_be_bytes()),
                    Size::Word => self.put(addr, &(value as u32).to_be_bytes()),
                    Size::Double => self.put(addr, &value.to_be_bytes()),
                }
                1
            }
            fn write_masked(&mut self, _: u64, addr: u32, value: u64, mask: u8) -> u32 {
                let base = addr & !7;
                let b = value.to_be_bytes();
                for (i, &byte) in b.iter().enumerate() {
                    if (mask & (1 << (7 - i))) != 0 {
                        self.writes.push((base + i as u32, byte));
                    }
                }
                1
            }
            fn read_line(&mut self, _: u64, addr: u32, line: &mut [u32]) -> u32 {
                for (i, w) in line.iter_mut().enumerate() {
                    let a = addr + (i as u32) * 4;
                    *w = u32::from_be_bytes([
                        self.byte_at(a),
                        self.byte_at(a + 1),
                        self.byte_at(a + 2),
                        self.byte_at(a + 3),
                    ]);
                }
                1
            }
            fn write_line(&mut self, _: u64, addr: u32, line: &[u32; 4]) -> u32 {
                for (i, &w) in line.iter().enumerate() {
                    self.put(addr + (i as u32) * 4, &w.to_be_bytes());
                }
                1
            }
            fn stop_at(&self) -> u64 {
                u64::MAX
            }
            fn interrupts(&self) -> u8 {
                0
            }
        }

        if error.is_some() {
            self.run(bus, until);
            return;
        }

        let cpo = u64::from(count_per_op.clamp(1, 8));
        let mut dirty_pages = [0u64; 32];
        let mut any_dirty = false;
        let mut dcache_clean = false;
        let mut pipe_synced = true;

        loop {
            if !self.hle_can_enter() {
                if any_dirty {
                    bus.fastmem_commit_dirty(&mut dirty_pages);
                    any_dirty = false;
                }
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                    pipe_synced = true;
                }
                let (keep, touched) = self.hle_step_interp(bus, until);
                if touched {
                    dcache_clean = false;
                }
                if !keep {
                    return;
                }
                continue;
            }
            let stop = until.min(bus.stop_at());
            let mut limit = self.scratch.limit.min(stop);
            if self.now >= limit {
                if any_dirty {
                    bus.fastmem_commit_dirty(&mut dirty_pages);
                    any_dirty = false;
                }
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                    pipe_synced = true;
                }
                if !self.attend(bus, until) {
                    return;
                }
                let stop_after = until.min(bus.stop_at());
                limit = self.scratch.limit.min(stop_after);
                if !self.hle_can_enter() || self.now >= limit {
                    let (keep, touched) = self.hle_step_interp(bus, until);
                    if touched {
                        dcache_clean = false;
                    }
                    if !keep {
                        return;
                    }
                    continue;
                }
            }
            if !dcache_clean {
                self.flush_and_clear_dcache(bus);
                dcache_clean = true;
            }
            let rdp_mask = bus.fastmem_rdp_write_mask();

            // Execute a SINGLE fast_hle step (1 non-branch, or 1 branch+delay slot) and compare
            // against an exact LLE clone replayed from the same pre-step state.
            let step_limit = (self.now + 1).min(limit);
            let mut before_cpu = None;
            let mut pre_words = (0u32, 0u32);
            let mut pre_pc = self.pipe.pc;
            let mut pre_now = self.now;
            let mut pre_insns = self.instructions;
            let mut ran_inner = false;
            let mut non_rdram = false;
            let mut yielded = Yield::Limit;

            if let Some(rdram) = bus.fastmem_rdram_slice() {
                let len = rdram.len() as u32;
                let p0 = self.fast_code_phys(pre_pc, len);
                let p1 = self.fast_code_phys(pre_pc.wrapping_add(4), len);
                if p0.is_none() {
                    non_rdram = true;
                } else {
                    if let (Some(i0), Some(i1)) = (p0, p1) {
                        let a0 = i0 as usize;
                        let a1 = i1 as usize;
                        pre_words = (
                            u32::from_be_bytes([
                                rdram[a0],
                                rdram[a0 + 1],
                                rdram[a0 + 2],
                                rdram[a0 + 3],
                            ]),
                            u32::from_be_bytes([
                                rdram[a1],
                                rdram[a1 + 1],
                                rdram[a1 + 2],
                                rdram[a1 + 3],
                            ]),
                        );
                        before_cpu = Some(self.clone());
                    }
                    // Save a tiny undo snapshot if this is a store instruction (only up to 8 bytes).
                    let mut undo: Option<(usize, [u8; 8])> = None;
                    let w_check = if matches!(
                        pre_words.0 >> 26,
                        0x01..=0x07 | 0x14..=0x17
                    ) || (pre_words.0 >> 26 == 0
                        && matches!(pre_words.0 & 0x3F, 0x08 | 0x09))
                        || (pre_words.0 >> 26 == 0x11 && ((pre_words.0 >> 21) & 31) == 8)
                    {
                        pre_words.1
                    } else {
                        pre_words.0
                    };
                    if matches!(w_check >> 26, 0x28 | 0x29 | 0x2B | 0x39 | 0x3D | 0x3F) {
                        let rs = ((w_check >> 21) & 31) as usize;
                        let addr = self.get(rs).wrapping_add(sign_ext16(w_check));
                        if let Some(pa) = self.fast_data_phys(addr, 0, true, len) {
                            let base = (pa as usize) & !7;
                            if base + 8 <= rdram.len() {
                                let mut old = [0u8; 8];
                                old.copy_from_slice(&rdram[base..base + 8]);
                                undo = Some((base, old));
                            }
                        }
                    }

                    yielded = self.run_fast_hle_inner(
                        rdram,
                        step_limit,
                        cpo,
                        rdp_mask,
                        &mut dirty_pages,
                        &mut any_dirty,
                    );
                    pipe_synced = false;
                    ran_inner = true;

                    if !matches!(yielded, Yield::Fallback)
                        && let Some(mut ref_cpu) = before_cpu.take()
                    {
                        // Skip MFC0/DMFC0 Count/Random/Cause, MTC0 (delayed 1 cycle in exact), and CACHE.
                        let is_skip = |w: u32| {
                            let op = w >> 26;
                            let rs = (w >> 21) & 31;
                            let rd = ((w >> 11) & 31) as usize;
                            op == 0x2F
                                || (op == 0x10
                                    && (rs == 4
                                        || (matches!(rs, 0 | 1)
                                            && matches!(
                                                rd,
                                                register::COUNT
                                                    | register::RANDOM
                                                    | register::CAUSE
                                            ))))
                        };
                        let skip_cmp = is_skip(pre_words.0) || is_skip(pre_words.1);
                        if !skip_cmp {
                            // Restore the 8 pre-store bytes in a scratch view so ref_cpu sees
                            // pre-step RDRAM, while keeping self's post-step RDRAM intact.
                            let mut saved_after = None;
                            if let Some((base, old)) = undo {
                                let mut after = [0u8; 8];
                                after.copy_from_slice(&rdram[base..base + 8]);
                                rdram[base..base + 8].copy_from_slice(&old);
                                saved_after = Some((base, after));
                            }
                            ref_cpu.pipe.pc = pre_pc;
                            ref_cpu.pipe.next = pre_pc.wrapping_add(4);
                            ref_cpu.pipe.stage = Stage::Start;
                            ref_cpu.pipe.delayed = false;
                            ref_cpu.pipe.fault = Fault::None;
                            ref_cpu.pipe.word = pre_words.0;
                            ref_cpu.pipe.next_word = pre_words.1;
                            ref_cpu.pipe.needed = 0;
                            ref_cpu.pipe.waited = 0;
                            ref_cpu.pipe.waited_fetch = 0;
                            ref_cpu.pipe.after_store = 0;
                            ref_cpu.pipe.filled_at = 0;
                            ref_cpu.now = pre_now;
                            ref_cpu.instructions = pre_insns;
                            ref_cpu.scratch.limit = u64::MAX;
                            ref_cpu.scratch.fetch_line = u64::MAX;
                            let mut sbus = ShadowBus { rdram, writes: Vec::new() };
                            let steps_expected = self.instructions - pre_insns;
                            let mut safety = 0;
                            while (ref_cpu.instructions < pre_insns + steps_expected
                                || !matches!(ref_cpu.pipe.stage, Stage::Start)
                                || ref_cpu.pipe.delayed)
                                && safety < 32
                            {
                                ref_cpu.step(&mut sbus);
                                safety += 1;
                                if matches!(ref_cpu.pipe.stage, Stage::Refill)
                                    && ref_cpu.pipe.pc >= 0xFFFF_FFFF_8000_0000
                                    && ref_cpu.pipe.pc <= 0xFFFF_FFFF_8000_0180
                                    && pre_pc != ref_cpu.pipe.pc
                                {
                                    break;
                                }
                            }
                            ref_cpu.flush_and_clear_dcache(&mut sbus);
                            let sbus_writes = sbus.writes;
                            if let Some((base, after)) = saved_after {
                                rdram[base..base + 8].copy_from_slice(&after);
                            }

                            let mut diff = None;
                            if ref_cpu.pipe.pc != self.pipe.pc {
                                diff = Some(format!(
                                    "PC fast=0x{:016X} exact=0x{:016X}",
                                    self.pipe.pc, ref_cpu.pipe.pc
                                ));
                            }
                            if diff.is_none() {
                                for r in 1..32 {
                                    let a = self.get(r);
                                    let b = ref_cpu.get(r);
                                    if a != b {
                                        diff = Some(format!("GPR r{r} xor=0x{:016X}", a ^ b));
                                        break;
                                    }
                                }
                            }
                            if diff.is_none()
                                && (self.registers.hi != ref_cpu.registers.hi
                                    || self.registers.lo != ref_cpu.registers.lo)
                            {
                                diff = Some(format!(
                                    "HILO hi_xor=0x{:016X} lo_xor=0x{:016X}",
                                    self.registers.hi ^ ref_cpu.registers.hi,
                                    self.registers.lo ^ ref_cpu.registers.lo
                                ));
                            }
                            if diff.is_none() {
                                for r in 0..32 {
                                    let a = self.cop1.registers[r];
                                    let b = ref_cpu.cop1.registers[r];
                                    if a != b {
                                        diff = Some(format!("FPR f{r} xor=0x{:016X}", a ^ b));
                                        break;
                                    }
                                }
                            }
                            if diff.is_none() && self.cop1.condition() != ref_cpu.cop1.condition() {
                                diff = Some("FCR31.C differs".into());
                            }
                            if diff.is_none() && self.cop1.control != ref_cpu.cop1.control {
                                diff = Some(format!(
                                    "FCR31 xor=0x{:08X}",
                                    self.cop1.control ^ ref_cpu.cop1.control
                                ));
                            }
                            if diff.is_none() && self.cop0.status != ref_cpu.cop0.status {
                                diff = Some(format!(
                                    "COP0.Status xor=0x{:08X}",
                                    self.cop0.status ^ ref_cpu.cop0.status
                                ));
                            }
                            if diff.is_none() && self.cop0.entry_hi != ref_cpu.cop0.entry_hi {
                                diff = Some(format!(
                                    "COP0.EntryHi xor=0x{:016X}",
                                    self.cop0.entry_hi ^ ref_cpu.cop0.entry_hi
                                ));
                            }
                            if diff.is_none()
                                && (self.cop0.entry_lo[0] != ref_cpu.cop0.entry_lo[0]
                                    || self.cop0.entry_lo[1] != ref_cpu.cop0.entry_lo[1])
                            {
                                diff = Some("COP0.EntryLo differs".into());
                            }
                            if diff.is_none() {
                                for &(wa, wb) in &sbus_writes {
                                    if let Some(&actual) = rdram.get(wa as usize)
                                        && actual != wb
                                    {
                                        diff = Some(format!(
                                            "MEM phys=0x{:08X} xor=0x{:02X}",
                                            wa,
                                            actual ^ wb
                                        ));
                                        break;
                                    }
                                }
                            }
                            if let Some(d) = diff {
                                *error = Some(format!(
                                    "fast_hle_lockstep DIFF at pc=0x{:016X} op=0x{:02X} funct=0x{:02X} ds_op=0x{:02X}: {d}",
                                    pre_pc,
                                    pre_words.0 >> 26,
                                    pre_words.0 & 0x3F,
                                    pre_words.1 >> 26,
                                ));
                                return;
                            }
                        }
                    }
                }
            } else {
                if any_dirty {
                    bus.fastmem_commit_dirty(&mut dirty_pages);
                }
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                }
                self.run(bus, until);
                return;
            }

            if any_dirty {
                bus.fastmem_commit_dirty(&mut dirty_pages);
                any_dirty = false;
            }

            if non_rdram {
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                    pipe_synced = true;
                }
                let (keep, touched) = self.hle_step_interp(bus, until);
                if touched {
                    dcache_clean = false;
                }
                if !keep {
                    return;
                }
                continue;
            }
            if ran_inner && matches!(yielded, Yield::Fallback) {
                if !pipe_synced {
                    self.sync_pipe_for_interp_from_bus(bus);
                    pipe_synced = true;
                }
                while matches!(self.pipe.stage, Stage::Refill | Stage::Fetch) {
                    let (keep, touched) = self.hle_step_interp(bus, until);
                    if touched {
                        dcache_clean = false;
                    }
                    if !keep {
                        return;
                    }
                    if !matches!(self.pipe.fault, Fault::None) {
                        break;
                    }
                }
                let (keep, touched) = self.hle_step_interp(bus, until);
                if touched {
                    dcache_clean = false;
                }
                if !keep {
                    return;
                }
            }
            let _ = (&mut pre_pc, &mut pre_now, &mut pre_insns);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    struct FlatRamBus {
        ram: Vec<u8>,
        stop: u64,
    }

    impl Bus for FlatRamBus {
        fn read(&mut self, _: u64, addr: u32, size: Size) -> (u64, u32) {
            let p = addr as usize;
            let v = match size {
                Size::Byte => u64::from(self.ram[p]),
                Size::Half => u64::from(u16::from_be_bytes([self.ram[p], self.ram[p + 1]])),
                Size::Word => u64::from(u32::from_be_bytes([
                    self.ram[p],
                    self.ram[p + 1],
                    self.ram[p + 2],
                    self.ram[p + 3],
                ])),
                Size::Double => u64::from_be_bytes(self.ram[p..p + 8].try_into().unwrap()),
            };
            (v, 1)
        }
        fn write(&mut self, _: u64, addr: u32, size: Size, value: u64) -> u32 {
            let p = addr as usize;
            match size {
                Size::Byte => self.ram[p] = value as u8,
                Size::Half => self.ram[p..p + 2].copy_from_slice(&(value as u16).to_be_bytes()),
                Size::Word => self.ram[p..p + 4].copy_from_slice(&(value as u32).to_be_bytes()),
                Size::Double => self.ram[p..p + 8].copy_from_slice(&value.to_be_bytes()),
            }
            1
        }
        fn write_masked(&mut self, _: u64, addr: u32, value: u64, mask: u8) -> u32 {
            let p = (addr & !7) as usize;
            let b = value.to_be_bytes();
            for i in 0..8 {
                if (mask & (1 << (7 - i))) != 0 {
                    self.ram[p + i] = b[i];
                }
            }
            1
        }
        fn read_line(&mut self, _: u64, addr: u32, line: &mut [u32]) -> u32 {
            let p = addr as usize;
            for (i, w) in line.iter_mut().enumerate() {
                let o = p + i * 4;
                *w = u32::from_be_bytes([
                    self.ram[o],
                    self.ram[o + 1],
                    self.ram[o + 2],
                    self.ram[o + 3],
                ]);
            }
            1
        }
        fn write_line(&mut self, _: u64, addr: u32, line: &[u32; 4]) -> u32 {
            let p = addr as usize;
            for (i, &w) in line.iter().enumerate() {
                self.ram[p + i * 4..p + i * 4 + 4].copy_from_slice(&w.to_be_bytes());
            }
            1
        }
        fn stop_at(&self) -> u64 {
            self.stop
        }
        fn interrupts(&self) -> u8 {
            0
        }
        fn fastmem_rdram_slice(&mut self) -> Option<&mut [u8]> {
            Some(&mut self.ram)
        }
    }

    #[test]
    fn fast_hle_interpreter_matches_exact_vr4300_on_alu_branch_memory_and_fp() {
        // Small MIPS-III program at KSEG0 0x8000_0000:
        //   ADDIU r1, r0, 10        (2401000A)
        //   ADDIU r2, r0, 0         (24020000)
        //   LUI   r3, 0x8000        (3C038000)
        // loop: (0x0C)
        //   ADDU  r2, r2, r1        (00411021)
        //   ADDIU r1, r1, -1        (2421FFFF)
        //   BNE   r1, r0, loop      (1420FFFD)
        //   SW    r2, 0x100(r3)     (AC620100) ; delay slot
        //   LW    r4, 0x100(r3)     (8C640100)
        //   MTC1  r4, f0            (44840000)
        //   CVT.S.W f2, f0          (468000A0)
        //   ADD.S f4, f2, f2        (46021100) ; 55.0 + 55.0 = 110.0
        //   TRUNC.W.S f6, f4        (4600218D)
        //   MFC1  r5, f6            (44053000) ; r5 = 110
        //   BEQ   r0, r0, .         (1000FFFF)
        //   NOP                     (00000000)
        let prog: [u32; 15] = [
            0x2401_000A,
            0x2402_0000,
            0x3C03_8000,
            0x0041_1021,
            0x2421_FFFF,
            0x1420_FFFD,
            0xAC62_0100,
            0x8C64_0100,
            0x4484_0000,
            0x4680_00A0,
            0x4602_1100,
            0x4600_218D,
            0x4405_3000,
            0x1000_FFFF,
            0x0000_0000,
        ];
        let mut ram = vec![0u8; 4096];
        for (i, &w) in prog.iter().enumerate() {
            ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }

        let init_cpu = || {
            let mut cpu = Vr4300::new();
            cpu.set_system(register::STATUS, u64::from(STATUS_CU1));
            cpu.set_pc(0xFFFF_FFFF_8000_0000);
            cpu
        };

        let mut cpu_exact = init_cpu();
        let mut bus_exact = FlatRamBus { ram: ram.clone(), stop: 2000 };
        cpu_exact.run(&mut bus_exact, 2000);

        let mut cpu_fast = init_cpu();
        let mut bus_fast = FlatRamBus { ram, stop: 2000 };
        cpu_fast.run_fast_hle(&mut bus_fast, 2000, 2);

        assert_eq!(cpu_fast.get(2), 55);
        assert_eq!(cpu_fast.get(4), 55);
        assert_eq!(cpu_fast.get(5), 110);
        assert_eq!(cpu_fast.get(2), cpu_exact.get(2));
        assert_eq!(cpu_fast.get(4), cpu_exact.get(4));
        assert_eq!(cpu_fast.get(5), cpu_exact.get(5));
        assert_eq!(u32::from_be_bytes(bus_fast.ram[0x100..0x104].try_into().unwrap()), 55);
    }

    #[test]
    fn fast_hle_does_not_spin_when_attend_sets_zero_limit() {
        // Trigger `hle_step_interp` on an MTC0 to Status (queues delayed `cop0.waiting`, causing
        // `attend()` to set `scratch.limit = 0` until instructions advance) and a tight idle loop.
        //   ADDIU r1, r0, 0x0001   (24010001)
        //   MTC0  r1, Status(12)   (40816000) ; falls back or triggers resync
        //   ADDIU r2, r0, 42       (2402002A)
        //   BEQ   r0, r0, .        (1000FFFF)
        //   NOP                    (00000000)
        let prog: [u32; 5] = [0x2401_0001, 0x4081_6000, 0x2402_002A, 0x1000_FFFF, 0x0000_0000];
        let mut ram = vec![0u8; 4096];
        for (i, &w) in prog.iter().enumerate() {
            ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }

        let mut cpu = Vr4300::new();
        cpu.set_system(register::STATUS, u64::from(STATUS_CU1));
        cpu.set_pc(0xFFFF_FFFF_8000_0000);
        // Simulate entering `run_fast_hle` right after an exact-interpreter MTC0 (limit == 0).
        let mut bus = FlatRamBus { ram, stop: 400 };
        cpu.run(&mut bus, 20);
        bus.stop = 400;
        cpu.run_fast_hle(&mut bus, 400, 2);

        assert!(cpu.now() >= 400);
        assert_eq!(cpu.get(2), 42);
    }

    #[test]
    fn fast_hle_unmapped_kuseg_pc_raises_tlbl_without_spinning_or_executing_stale_word() {
        // TLB Refill vector at KSEG0 0x8000_0000:
        //   MFC0  r10, EPC(14)      (400A7000)
        //   MFC0  r11, BadVAddr(8)  (400B4000)
        //   ADDIU r13, r13, 1       (25AD0001)
        //   BEQ   r0, r0, .         (1000FFFF)
        //   NOP                     (00000000)
        // Main program at KSEG0 0x8000_1000:
        //   ADDIU r1, r1, 1         (24210001)
        //   LUI   r3, 0x1502        (3C031502)
        //   ORI   r3, r3, 0xB020    (3463B020)
        //   JALR  r31, r3           (0060F809) ; jump to unmapped KUSEG 0x1502_B020
        //   ADDIU r2, r0, 7         (24020007) ; delay slot
        let handler: [u32; 5] = [0x400A_7000, 0x400B_4000, 0x25AD_0001, 0x1000_FFFF, 0x0000_0000];
        let main: [u32; 5] = [0x2421_0001, 0x3C03_1502, 0x3463_B020, 0x0060_F809, 0x2402_0007];
        let mut ram = vec![0u8; 8192];
        for (i, &w) in handler.iter().enumerate() {
            ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        for (i, &w) in main.iter().enumerate() {
            ram[0x1000 + i * 4..0x1000 + i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }

        let init = || {
            let mut cpu = Vr4300::new();
            cpu.set_system(register::STATUS, u64::from(STATUS_CU1));
            cpu.set_pc(0xFFFF_FFFF_8000_1000);
            cpu
        };

        let mut cpu_exact = init();
        let mut bus_exact = FlatRamBus { ram: ram.clone(), stop: 500 };
        cpu_exact.run(&mut bus_exact, 500);

        let mut cpu_fast = init();
        let mut bus_fast = FlatRamBus { ram, stop: 500 };
        cpu_fast.run_fast_hle(&mut bus_fast, 500, 2);

        assert!(cpu_fast.now() >= 500);
        assert_eq!(cpu_fast.get(1), 1, "stale instruction before jump must not re-execute");
        assert_eq!(cpu_fast.get(2), 7);
        assert_eq!(cpu_fast.get(10), 0x1502_B020, "EPC must point to exact unmapped target");
        assert_eq!(cpu_fast.get(11), 0x1502_B020, "BadVAddr must point to exact unmapped target");
        assert_eq!(cpu_fast.get(13), 1);
        assert_eq!(cpu_fast.get(10), cpu_exact.get(10));
        assert_eq!(cpu_fast.get(11), cpu_exact.get(11));
    }

    #[test]
    fn fast_hle_mfc0_random_advances_with_instructions() {
        //   ADDIU r3, r0, 4         (24030004)
        //   MTC0  r3, Wired(6)      (40833000)
        //   MFC0  r1, Random(1)     (40010800)
        //   NOP; NOP; NOP
        //   MFC0  r2, Random(1)     (40020800)
        //   BEQ   r0, r0, .         (1000FFFF)
        //   NOP
        let prog: [u32; 9] = [
            0x2403_0004,
            0x4083_3000,
            0x4001_0800,
            0x0000_0000,
            0x0000_0000,
            0x0000_0000,
            0x4002_0800,
            0x1000_FFFF,
            0x0000_0000,
        ];
        let mut ram = vec![0u8; 4096];
        for (i, &w) in prog.iter().enumerate() {
            ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        let mut cpu = Vr4300::new();
        cpu.set_system(register::STATUS, u64::from(STATUS_CU1));
        cpu.set_pc(0xFFFF_FFFF_8000_0000);
        let mut bus = FlatRamBus { ram, stop: 400 };
        cpu.run_fast_hle(&mut bus, 400, 2);

        let r1 = cpu.get(1);
        let r2 = cpu.get(2);
        assert!((4..=31).contains(&r1), "Random out of Wired..=31 range: {r1}");
        assert!((4..=31).contains(&r2), "Random out of Wired..=31 range: {r2}");
        assert_ne!(r1, r2, "MFC0 Random must advance as fast_hle instructions execute");
    }

    #[test]
    fn fast_hle_cache_unmapped_kuseg_raises_tlbl() {
        // TLB Refill vector at 0x8000_0000 records BadVAddr in r11 and spins.
        let handler: [u32; 4] = [0x400B_4000, 0x25AD_0001, 0x1000_FFFF, 0x0000_0000];
        // Main at 0x8000_1000: LUI r4, 0x1500; CACHE Hit_Inval_D (0x11), 0(r4); spin
        let main: [u32; 4] = [0x3C04_1500, 0xBC91_0000, 0x1000_FFFF, 0x0000_0000];
        let mut ram = vec![0u8; 8192];
        for (i, &w) in handler.iter().enumerate() {
            ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        for (i, &w) in main.iter().enumerate() {
            ram[0x1000 + i * 4..0x1000 + i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        let mut cpu = Vr4300::new();
        cpu.set_system(register::STATUS, u64::from(STATUS_CU1));
        cpu.set_pc(0xFFFF_FFFF_8000_1000);
        let mut bus = FlatRamBus { ram, stop: 400 };
        cpu.run_fast_hle(&mut bus, 400, 2);

        assert_eq!(cpu.get(11), 0x1500_0000);
        assert_eq!(cpu.get(13), 1);
    }

    #[test]
    fn fast_hle_32bit_mode_sign_extends_load_address() {
        // Main at 0x8000_0000: LW r2, 0(r1); spin
        // r1 holds 0x0000_0000_8000_0200 (zero-extended 32-bit KSEG0 address); in 32-bit Kernel
        // mode, effective address calculation must sign-extend to 0xFFFF_FFFF_8000_0200.
        let prog: [u32; 3] = [0x8C22_0000, 0x1000_FFFF, 0x0000_0000];
        let mut ram = vec![0u8; 4096];
        for (i, &w) in prog.iter().enumerate() {
            ram[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        ram[0x200..0x204].copy_from_slice(&0x1234_5678u32.to_be_bytes());

        let init = || {
            let mut cpu = Vr4300::new();
            cpu.set_system(register::STATUS, u64::from(STATUS_CU1));
            cpu.set_pc(0xFFFF_FFFF_8000_0000);
            cpu.set(1, 0x0000_0000_8000_0200);
            cpu
        };

        let mut cpu_exact = init();
        let mut bus_exact = FlatRamBus { ram: ram.clone(), stop: 200 };
        cpu_exact.run(&mut bus_exact, 200);

        let mut cpu_fast = init();
        let mut bus_fast = FlatRamBus { ram, stop: 200 };
        cpu_fast.run_fast_hle(&mut bus_fast, 200, 2);

        assert_eq!(cpu_fast.get(2), 0x1234_5678);
        assert_eq!(cpu_fast.get(2), cpu_exact.get(2));
    }
}
