//! **Interface for the fast HLE VR4300 dynarec (`n64-vr4300-jit`):** byte offsets into [`Vr4300`] and safe
//! helpers for D-cache flushing, MMIO/TLB memory fallbacks, COP1/multiply helpers, and cycle-limit sync.

use std::mem::offset_of;

use crate::cache;
use crate::cop0::status;
use crate::cop1::Cop1;
use crate::processor::{Cause, Exception, Fault, Halt, Pipe, Registers, Stage, Vr4300};
use crate::space::{KSEG0, SEGMENT};
use crate::{Bus, NO_ANSWER, Size};

pub use crate::instruction::Instruction;

/// Base virtual address of KSEG0 (`0xFFFF_FFFF_8000_0000`).
pub const KSEG0_BASE: u64 = KSEG0;

/// Mode bit: 64-bit virtual addresses are active (`KX` in Kernel mode).
pub const MODE_WIDE_ADDR: u8 = 1 << 0;
/// Mode bit: 32 independent 64-bit FP registers (`Status.FR`).
pub const MODE_FR: u8 = 1 << 2;

/// Byte offsets of fields inside [`Vr4300`] that `FastmemJit` accesses directly.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// `Vr4300::now` (`u64`).
    pub now: usize,
    /// `Vr4300::instructions` (`u64`).
    pub instructions: usize,
    /// `Vr4300::pipe.pc` (`u64`).
    pub pipe_pc: usize,
    /// `Vr4300::registers.general` (`[u64; 32]`).
    pub general: usize,
    /// `Vr4300::registers.hi` (`u64`).
    pub hi: usize,
    /// `Vr4300::registers.lo` (`u64`).
    pub lo: usize,
    /// `Vr4300::cop1.registers` (`[u64; 32]`).
    pub cop1_registers: usize,
    /// `Vr4300::cop1.control` (`u32`).
    pub cop1_control: usize,
    /// `Vr4300::cop0.status` (`u32`).
    pub cop0_status: usize,
}

/// Returns the fixed byte offsets into [`Vr4300`].
#[must_use]
pub const fn layout() -> Layout {
    let pipe = offset_of!(Vr4300, pipe);
    let regs = offset_of!(Vr4300, registers);
    let cop1 = offset_of!(Vr4300, cop1);
    Layout {
        now: offset_of!(Vr4300, now),
        instructions: offset_of!(Vr4300, instructions),
        pipe_pc: pipe + offset_of!(Pipe, pc),
        general: regs + offset_of!(Registers, general),
        hi: regs + offset_of!(Registers, hi),
        lo: regs + offset_of!(Registers, lo),
        cop1_registers: cop1 + offset_of!(Cop1, registers),
        cop1_control: cop1 + offset_of!(Cop1, control),
        cop0_status: offset_of!(Vr4300, cop0) + offset_of!(crate::cop0::Cop0, status),
    }
}

impl Vr4300 {
    /// Current cycle limit (`attend` is required once `now >= limit`).
    #[inline(always)]
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.scratch.limit
    }

    /// Flushes any dirty data-cache lines back to `bus` and marks all data-cache tags invalid so direct RDRAM fastmem
    /// sees 100% coherent memory without maintaining `DataCache`.
    pub fn flush_and_clear_dcache<B: Bus>(&mut self, bus: &mut B) {
        let at = self.now.min(bus.stop_at().saturating_sub(1));
        for line in 0..512 {
            let tag = self.data.tags[line];
            if tag & (cache::VALID | cache::DIRTY) == (cache::VALID | cache::DIRTY) {
                let phys = (tag & !0xFFF) | (((line as u32) & 0xFF) << 4);
                let base = line * 4;
                let words = [
                    self.data.words[base],
                    self.data.words[base + 1],
                    self.data.words[base + 2],
                    self.data.words[base + 3],
                ];
                let _ = bus.write_line(at, phys, &words);
            }
            self.data.tags[line] = 0;
        }
    }

    /// Whether the CPU is in a clean state eligible to run inside the fast HLE dynarec.
    #[inline(always)]
    #[must_use]
    pub const fn hle_can_enter(&self) -> bool {
        !self.is_stopped
            && matches!(self.pipe.stage, Stage::Start)
            && !self.pipe.delayed
            && matches!(self.pipe.fault, Fault::None)
            && !self.scratch.careful
            && !self.scratch.reversed
            && (self.cop0.status & status::ERL) == 0
    }

    /// Mode bits for fast HLE compiled blocks (`MODE_WIDE_ADDR`, `MODE_FR`; `CU1` is checked dynamically per FP block
    /// so libultra's lazy FP thread switches never flush compiled code!).
    #[inline(always)]
    #[must_use]
    pub const fn hle_mode(&self) -> u8 {
        let mut mode = 0u8;
        if self.scratch.space.wide {
            mode |= MODE_WIDE_ADDR;
        }
        if self.has_wide_floats() {
            mode |= MODE_FR;
        }
        mode
    }

    /// Translates virtual code address `pc` to physical RDRAM offset (if in `0..rdram_len`), supporting KSEG0, KSEG1, and KUSEG TLB.
    #[inline]
    pub fn hle_code_phys(&mut self, pc: u64, rdram_len: u32) -> Option<u32> {
        if pc & 3 != 0 {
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
        if let Ok((phys, _)) = self.translate(pc, Cause::Load)
            && phys < rdram_len
        {
            return Some(phys);
        }
        None
    }

    /// Syncs minimal pipeline state for `pc` and runs `Vr4300::attend` (handling `bus.pass_stop`, interrupts, timer, NMI).
    #[inline(never)]
    pub fn hle_attend<B: Bus>(
        &mut self,
        bus: &mut B,
        until: u64,
        pc: u64,
        now: u64,
        rdram: &[u8],
    ) -> bool {
        self.now = now;
        self.pipe.pc = pc;
        self.pipe.next = pc.wrapping_add(4);
        self.pipe.delayed = false;
        self.pipe.stage = Stage::Start;
        self.pipe.needed = 0;
        self.pipe.waited = 0;
        self.pipe.waited_fetch = 0;
        self.pipe.after_store = 0;
        self.pipe.filled_at = 0;
        self.scratch.fetch_line = u64::MAX;
        let rdram_len = rdram.len() as u32;
        if let Some(p) = self.hle_code_phys(pc, rdram_len) {
            let i = p as usize;
            self.pipe.word =
                u32::from_be_bytes([rdram[i], rdram[i + 1], rdram[i + 2], rdram[i + 3]]);
        }
        if let Some(p) = self.hle_code_phys(self.pipe.next, rdram_len) {
            let i = p as usize;
            self.pipe.next_word =
                u32::from_be_bytes([rdram[i], rdram[i + 1], rdram[i + 2], rdram[i + 3]]);
        }
        self.attend(bus, until)
    }

    /// Executes a slow/MMIO/TLB/unaligned/partial memory instruction in fast HLE mode directly against `rdram` or `bus`.
    ///
    /// Returns:
    /// - `0`: completed cleanly, no bus limit/DMA side-effects (caller continues block).
    /// - `1`: completed cleanly after a bus MMIO write (caller refreshes `LIMIT` and checks `dma_dirty` / interrupts).
    /// - `2`: `self.now >= bus.stop_at()` before an MMIO access (caller should run `hle_attend` and retry).
    /// - `3`: raised an exception or stopped (`pipe.pc` updated to exception vector; caller exits block to re-dispatch).
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn hle_mem_slow<B: Bus>(
        &mut self,
        bus: &mut B,
        word: u32,
        addr: u64,
        pc: u64,
        target_pc: u64,
        is_delay_slot: bool,
        rdram: &mut [u8],
        dirty_pages: &mut [u64; 32],
    ) -> u32 {
        let i = Instruction(word);
        let op = i.opcode();
        let is_write =
            matches!(op, 0x28 | 0x29 | 0x2A | 0x2B | 0x2C | 0x2D | 0x2E | 0x39 | 0x3D | 0x3F);
        let cause = if is_write { Cause::Store } else { Cause::Load };

        // Alignment check for regular aligned loads/stores.
        let align: u64 = match op {
            0x21 | 0x25 | 0x29 => 1,
            0x23 | 0x27 | 0x2B | 0x31 | 0x39 => 3,
            0x35 | 0x37 | 0x3D | 0x3F => 7,
            _ => 0,
        };
        if (addr & align) != 0 {
            self.hle_raise_at(pc, target_pc, is_delay_slot, Exception::Address(cause), Some(addr));
            return 3;
        }

        let phys = match self.translate(addr, cause) {
            Ok((p, _)) => p,
            Err(Halt::Raised(ex)) => {
                self.hle_raise_at(pc, target_pc, is_delay_slot, ex, None);
                return 3;
            }
            Err(halt) => {
                self.pipe.pc = pc;
                self.pipe.next = if is_delay_slot { target_pc } else { pc.wrapping_add(4) };
                self.pipe.delayed = is_delay_slot;
                self.end(halt);
                return 3;
            }
        };

        let rdram_len = rdram.len() as u32;
        let fr = self.has_wide_floats();
        let fp_half_read = |cpu: &Self, r: usize| -> u32 {
            if fr || (r & 1) == 0 {
                cpu.cop1.registers[r] as u32
            } else {
                (cpu.cop1.registers[r & 30] >> 32) as u32
            }
        };
        let fp_half_write = |cpu: &mut Self, r: usize, v: u32| {
            if fr || (r & 1) == 0 {
                cpu.cop1.registers[r] = (cpu.cop1.registers[r] & !0xFFFF_FFFF) | u64::from(v);
            } else {
                cpu.cop1.registers[r & 30] =
                    (cpu.cop1.registers[r & 30] & 0xFFFF_FFFF) | (u64::from(v) << 32);
            }
        };
        let fp_dbl_idx = |r: usize| if fr { r } else { r & 30 };

        // Direct RDRAM hit (KSEG1 RDRAM, KUSEG TLB -> RDRAM, or LWL/LWR/SWL/SWR on RDRAM)!
        if phys < rdram_len && (phys & !7) + 8 <= rdram_len {
            let p = phys as usize;
            let mark_dirty = |dirty: &mut [u64; 32], pa: u32| {
                let page = (pa >> 12) as usize;
                if page < 2048 {
                    dirty[page >> 6] |= 1u64 << (page & 63);
                }
            };
            match op {
                0x20 => self.set(i.rt(), i64::from(rdram[p] as i8) as u64), // LB
                0x24 => self.set(i.rt(), u64::from(rdram[p])),              // LBU
                0x21 => {
                    let v = i16::from_be_bytes([rdram[p], rdram[p + 1]]);
                    self.set(i.rt(), i64::from(v) as u64);
                }
                0x25 => {
                    let v = u16::from_be_bytes([rdram[p], rdram[p + 1]]);
                    self.set(i.rt(), u64::from(v));
                }
                0x23 => {
                    let v =
                        i32::from_be_bytes([rdram[p], rdram[p + 1], rdram[p + 2], rdram[p + 3]]);
                    self.set(i.rt(), i64::from(v) as u64);
                }
                0x27 => {
                    let v =
                        u32::from_be_bytes([rdram[p], rdram[p + 1], rdram[p + 2], rdram[p + 3]]);
                    self.set(i.rt(), u64::from(v));
                }
                0x37 => {
                    let v = u64::from_be_bytes(rdram[p..p + 8].try_into().unwrap());
                    self.set(i.rt(), v);
                }
                0x31 => {
                    let v =
                        u32::from_be_bytes([rdram[p], rdram[p + 1], rdram[p + 2], rdram[p + 3]]);
                    fp_half_write(self, i.rt(), v);
                }
                0x35 => {
                    let v = u64::from_be_bytes(rdram[p..p + 8].try_into().unwrap());
                    self.cop1.registers[fp_dbl_idx(i.rt())] = v;
                }
                0x22 => {
                    // LWL
                    let ap = p & !3;
                    let w = u32::from_be_bytes([
                        rdram[ap],
                        rdram[ap + 1],
                        rdram[ap + 2],
                        rdram[ap + 3],
                    ]);
                    let sh = (p & 3) * 8;
                    let old = self.get(i.rt()) as u32;
                    let mask = if sh == 0 { 0 } else { !0u32 >> (32 - sh) };
                    let res = (w << sh) | (old & mask);
                    self.set(i.rt(), i64::from(res as i32) as u64);
                }
                0x26 => {
                    // LWR
                    let ap = p & !3;
                    let w = u32::from_be_bytes([
                        rdram[ap],
                        rdram[ap + 1],
                        rdram[ap + 2],
                        rdram[ap + 3],
                    ]);
                    let sh = (3 - (p & 3)) * 8;
                    let old = self.get(i.rt()) as u32;
                    let mask = if sh == 0 { 0 } else { !0u32 << (32 - sh) };
                    let res = (w >> sh) | (old & mask);
                    self.set(i.rt(), i64::from(res as i32) as u64);
                }
                0x1A => {
                    // LDL
                    let ap = p & !7;
                    let d = u64::from_be_bytes(rdram[ap..ap + 8].try_into().unwrap());
                    let sh = (p & 7) * 8;
                    let old = self.get(i.rt());
                    let mask = if sh == 0 { 0 } else { !0u64 >> (64 - sh) };
                    self.set(i.rt(), (d << sh) | (old & mask));
                }
                0x1B => {
                    // LDR
                    let ap = p & !7;
                    let d = u64::from_be_bytes(rdram[ap..ap + 8].try_into().unwrap());
                    let sh = (7 - (p & 7)) * 8;
                    let old = self.get(i.rt());
                    let mask = if sh == 0 { 0 } else { !0u64 << (64 - sh) };
                    self.set(i.rt(), (d >> sh) | (old & mask));
                }
                0x28 => {
                    rdram[p] = self.get(i.rt()) as u8;
                    mark_dirty(dirty_pages, phys);
                }
                0x29 => {
                    let b = (self.get(i.rt()) as u16).to_be_bytes();
                    rdram[p] = b[0];
                    rdram[p + 1] = b[1];
                    mark_dirty(dirty_pages, phys);
                }
                0x2B => {
                    let b = (self.get(i.rt()) as u32).to_be_bytes();
                    rdram[p..p + 4].copy_from_slice(&b);
                    mark_dirty(dirty_pages, phys);
                }
                0x3F => {
                    let b = self.get(i.rt()).to_be_bytes();
                    rdram[p..p + 8].copy_from_slice(&b);
                    mark_dirty(dirty_pages, phys);
                }
                0x39 => {
                    let b = fp_half_read(self, i.rt()).to_be_bytes();
                    rdram[p..p + 4].copy_from_slice(&b);
                    mark_dirty(dirty_pages, phys);
                }
                0x3D => {
                    let b = self.cop1.registers[fp_dbl_idx(i.rt())].to_be_bytes();
                    rdram[p..p + 8].copy_from_slice(&b);
                    mark_dirty(dirty_pages, phys);
                }
                0x2A => {
                    // SWL
                    let ap = p & !3;
                    let old_w = u32::from_be_bytes([
                        rdram[ap],
                        rdram[ap + 1],
                        rdram[ap + 2],
                        rdram[ap + 3],
                    ]);
                    let sh = (p & 3) * 8;
                    let val = self.get(i.rt()) as u32;
                    let new_w = (old_w & !(!0u32 >> sh)) | (val >> sh);
                    rdram[ap..ap + 4].copy_from_slice(&new_w.to_be_bytes());
                    mark_dirty(dirty_pages, phys & !3);
                }
                0x2E => {
                    // SWR
                    let ap = p & !3;
                    let old_w = u32::from_be_bytes([
                        rdram[ap],
                        rdram[ap + 1],
                        rdram[ap + 2],
                        rdram[ap + 3],
                    ]);
                    let sh = (3 - (p & 3)) * 8;
                    let val = self.get(i.rt()) as u32;
                    let new_w = (old_w & !(!0u32 << sh)) | (val << sh);
                    rdram[ap..ap + 4].copy_from_slice(&new_w.to_be_bytes());
                    mark_dirty(dirty_pages, phys & !3);
                }
                0x2C => {
                    // SDL
                    let ap = p & !7;
                    let old_d = u64::from_be_bytes(rdram[ap..ap + 8].try_into().unwrap());
                    let sh = (p & 7) * 8;
                    let val = self.get(i.rt());
                    let new_d = (old_d & !(!0u64 >> sh)) | (val >> sh);
                    rdram[ap..ap + 8].copy_from_slice(&new_d.to_be_bytes());
                    mark_dirty(dirty_pages, phys & !7);
                }
                0x2D => {
                    // SDR
                    let ap = p & !7;
                    let old_d = u64::from_be_bytes(rdram[ap..ap + 8].try_into().unwrap());
                    let sh = (7 - (p & 7)) * 8;
                    let val = self.get(i.rt());
                    let new_d = (old_d & !(!0u64 << sh)) | (val << sh);
                    rdram[ap..ap + 8].copy_from_slice(&new_d.to_be_bytes());
                    mark_dirty(dirty_pages, phys & !7);
                }
                _ => return 2,
            }
            return 0;
        }

        // MMIO / ROM / PIF / SP / DP / MI / VI / AI / PI / SI access via `bus`!
        let stop = bus.stop_at();
        let at = self.now.max(self.scratch.used_at);
        if at >= stop {
            return 2;
        }
        // Commit CPU dirty RDRAM pages before any MMIO access that could trigger DMA or RDP/RSP/VI!
        bus.fastmem_commit_dirty(dirty_pages);
        self.scratch.used_at = at;

        let size = match op {
            0x20 | 0x24 | 0x28 => Size::Byte,
            0x21 | 0x25 | 0x29 => Size::Half,
            0x23 | 0x27 | 0x2B | 0x31 | 0x39 => Size::Word,
            0x35 | 0x37 | 0x3D | 0x3F => Size::Double,
            _ => return 2,
        };
        if is_write {
            let val = match op {
                0x39 => u64::from(fp_half_read(self, i.rt())),
                0x3D => self.cop1.registers[fp_dbl_idx(i.rt())],
                _ => self.get(i.rt()),
            };
            let _ = bus.write(at, phys, size, val);
            // Any MMIO write can trigger interrupts, DMA, or move `stop_at()` earlier.
            return 1;
        }
        let (raw, wait) = bus.read(at, phys, size);
        if wait == NO_ANSWER {
            self.is_stopped = true;
            self.pipe.pc = pc;
            return 3;
        }
        match op {
            0x20 => self.set(i.rt(), i64::from(raw as i8) as u64),
            0x24 => self.set(i.rt(), u64::from(raw as u8)),
            0x21 => self.set(i.rt(), i64::from(raw as i16) as u64),
            0x25 => self.set(i.rt(), u64::from(raw as u16)),
            0x23 => self.set(i.rt(), i64::from(raw as i32) as u64),
            0x27 => self.set(i.rt(), u64::from(raw as u32)),
            0x37 => self.set(i.rt(), raw),
            0x31 => fp_half_write(self, i.rt(), raw as u32),
            0x35 => self.cop1.registers[fp_dbl_idx(i.rt())] = raw,
            _ => unreachable!(),
        }
        // Reading certain registers (e.g. SP/DP) can advance RSP or move stop_at; sync if stop moved <= now.
        if bus.stop_at() <= self.now + 1 { 1 } else { 0 }
    }

    fn hle_raise_at(
        &mut self,
        pc: u64,
        target_pc: u64,
        is_delay_slot: bool,
        ex: Exception,
        bad_addr: Option<u64>,
    ) {
        self.pipe.pc = pc;
        self.pipe.next = if is_delay_slot { target_pc } else { pc.wrapping_add(4) };
        self.pipe.delayed = is_delay_slot;
        self.pipe.stage = Stage::Start;
        if let Some(a) = bad_addr {
            self.cop0.bad_vaddr = a;
        }
        self.end(Halt::Raised(ex));
    }

    /// Executes a CP1 compute instruction in fast HLE mode without pausing at `limit` or advancing `now`.
    #[inline(never)]
    pub fn hle_float_op(&mut self, word: u32) {
        let old_now = self.now;
        let old_limit = self.scratch.limit;
        self.scratch.limit = u64::MAX;
        self.scratch.ahead = 0;
        let _ = self.compute(Instruction(word));
        self.now = old_now;
        self.scratch.limit = old_limit;
    }

    /// Executes `DIV`/`DIVU`/`DMULT`/`DMULTU`/`DDIV`/`DDIVU` in fast HLE mode without pausing at `limit` or advancing `now`.
    #[inline(never)]
    pub fn hle_mult_div(&mut self, word: u32) {
        let old_now = self.now;
        let old_limit = self.scratch.limit;
        self.scratch.limit = u64::MAX;
        self.scratch.ahead = 0;
        let i = Instruction(word);
        let rs = self.get(i.rs());
        let rt = self.get(i.rt());
        let _ = self.multiply_divide(i.function(), rs, rt);
        self.now = old_now;
        self.scratch.limit = old_limit;
    }

    /// Executes a single non-fastmem instruction (COP0, TLB, ERET, SYSCALL, CTC1, LL/SC, etc.) via the exact
    /// interpreter without flushing D-cache on every step (caller flushes once before re-entering fastmem).
    #[inline(never)]
    pub fn hle_step_interp<B: Bus>(&mut self, bus: &mut B, until: u64) -> bool {
        self.scratch.fetch_line = u64::MAX;
        if self.now >= self.scratch.limit && !self.attend(bus, until) {
            return false;
        }
        self.step(bus);
        true
    }
}
