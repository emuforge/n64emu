//! **Interface for the fast HLE VR4300 dynarec (`n64-vr4300-jit`):** byte offsets into [`Vr4300`] and safe
//! helpers for D-cache flushing, MMIO/TLB memory fallbacks, COP1/multiply helpers, and cycle-limit sync.

use std::mem::offset_of;

use crate::alu;
use crate::cache;
use crate::cop0::{Cop0, register, status};
use crate::cop1::Cop1;
use crate::processor::{Cause, Exception, Fault, Halt, PAGES, Pipe, Registers, Stage, Vr4300};
use crate::space::{KSEG0, Mode, SEGMENT, Segment};
use crate::{Bus, NO_ANSWER, Size};

pub use crate::instruction::Instruction;

/// Base virtual address of KSEG0 (`0xFFFF_FFFF_8000_0000`).
pub const KSEG0_BASE: u64 = KSEG0;

/// One bus (non-RDRAM) read or write observed during a single compiled fast HLE block, for lockstep replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HleBusEvent {
    /// True for a bus write, false for a bus read.
    pub write: bool,
    /// Physical address accessed on the bus.
    pub phys: u32,
    /// Access width.
    pub size: Size,
    /// Value written (for writes) or returned by the bus (for reads).
    pub value: u64,
}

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
    /// `Vr4300::cop0.cause` (`u32`), without IP6 to IP2.
    pub cop0_cause: usize,
    /// `Vr4300::cop0.pins` (`u32`): IP6 to IP2, as they are in Cause.
    pub cop0_pins: usize,
    /// `Vr4300::cop0.count_base` (`u32`): what half the cycles are added to for Count.
    pub cop0_count_base: usize,
    /// `Vr4300::cop0.epc` (`u64`).
    pub cop0_epc: usize,
}

/// Returns the fixed byte offsets into [`Vr4300`].
#[must_use]
pub const fn layout() -> Layout {
    let pipe = offset_of!(Vr4300, pipe);
    let regs = offset_of!(Vr4300, registers);
    let cop1 = offset_of!(Vr4300, cop1);
    let cop0 = offset_of!(Vr4300, cop0);
    Layout {
        now: offset_of!(Vr4300, now),
        instructions: offset_of!(Vr4300, instructions),
        pipe_pc: pipe + offset_of!(Pipe, pc),
        general: regs + offset_of!(Registers, general),
        hi: regs + offset_of!(Registers, hi),
        lo: regs + offset_of!(Registers, lo),
        cop1_registers: cop1 + offset_of!(Cop1, registers),
        cop1_control: cop1 + offset_of!(Cop1, control),
        cop0_status: cop0 + offset_of!(Cop0, status),
        cop0_cause: cop0 + offset_of!(Cop0, cause),
        cop0_pins: cop0 + offset_of!(Cop0, pins),
        cop0_count_base: cop0 + offset_of!(Cop0, count_base),
        cop0_epc: cop0 + offset_of!(Cop0, epc),
    }
}

/// The mode in Status, where 0 is Kernel mode (NEC's manual, figure 6-6).
const KSU: u32 = 3 << 3;

/// See [`Vr4300::hle_values`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HleValues {
    general: [u64; 32],
    others: [u64; 5],
    floats: [u64; 32],
}

impl Vr4300 {
    /// Current cycle limit (`attend` is required once `now >= limit`).
    #[inline(always)]
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.scratch.limit
    }

    /// Everything has to be looked at again at `limit`, or earlier if it already was.
    #[inline]
    pub fn hle_lower_limit(&mut self, limit: u64) {
        self.scratch.limit = self.scratch.limit.min(limit);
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
        self.code.tags.fill(0);
        self.scratch.fetch_line = u64::MAX;
    }

    /// Invalidates all interpreter instruction-cache tags so `Stage::Refill` / `Stage::Fetch` always reads fresh RDRAM.
    #[inline]
    pub fn hle_clear_icache(&mut self) {
        self.code.tags.fill(0);
        self.scratch.fetch_line = u64::MAX;
    }

    /// Whether the CPU is in a clean state eligible to run inside the fast HLE dynarec.
    #[inline(always)]
    #[must_use]
    pub const fn hle_can_enter(&self) -> bool {
        !self.is_stopped
            && matches!(self.pipe.stage, Stage::Start | Stage::Refill)
            && !self.pipe.delayed
            && matches!(self.pipe.fault, Fault::None)
            && !self.scratch.careful
            && !self.scratch.reversed
            && matches!(self.scratch.space.mode, Mode::Kernel)
            && self.cop0.watch_lo & 3 == 0
            && (self.cop0.status & status::ERL) == 0
    }

    /// Whether loops that wait are passed ([`Vr4300::pass_waits`]).
    #[must_use]
    pub const fn hle_passes_waits(&self) -> bool {
        self.scratch.watch.passes
    }

    /// A number that changes when a translation of the TLB may not be used any more: with an entry of the TLB, the address space and the
    /// size of addresses.
    #[inline(always)]
    #[must_use]
    pub const fn hle_translations(&self) -> u32 {
        self.scratch.pages_epoch
    }

    /// The physical address of a load or a store that was just made at `address`.
    #[must_use]
    pub fn hle_reached(&self, address: u64, is_write: bool) -> Option<u32> {
        match self.scratch.space.segment(address) {
            Segment::Direct(physical, _) => Some(physical),
            Segment::Mapped => {
                let known = self.needs_cache.pages[(address >> 12) as usize & (PAGES - 1)];
                (known.epoch == self.scratch.pages_epoch
                    && known.page == address >> 12
                    && (known.dirty() || !is_write))
                    .then_some(known.physical() | address as u32 & 0xFFF)
            }
            Segment::Error => None,
        }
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
        self.scratch.watch.leave_interpreter();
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
        if let (Some(p0), Some(p1)) =
            (self.hle_code_phys(pc, rdram_len), self.hle_code_phys(self.pipe.next, rdram_len))
        {
            let i0 = p0 as usize;
            let i1 = p1 as usize;
            self.pipe.stage = Stage::Start;
            self.pipe.fault = Fault::None;
            self.pipe.word =
                u32::from_be_bytes([rdram[i0], rdram[i0 + 1], rdram[i0 + 2], rdram[i0 + 3]]);
            self.pipe.next_word =
                u32::from_be_bytes([rdram[i1], rdram[i1 + 1], rdram[i1 + 2], rdram[i1 + 3]]);
        } else {
            // Unmapped KUSEG TLB page, unaligned PC, ROM, or SP IMEM/DMEM: let the exact interpreter
            // refill `pipe.word` / `pipe.next_word` through the TLB and bus (raising TLBL/AdEL if needed).
            self.code.tags.fill(0);
            self.pipe.stage = Stage::Refill;
            self.pipe.fault = Fault::None;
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
        bus_log: Option<&mut Vec<HleBusEvent>>,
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

        // Direct RDRAM hit (KSEG1 RDRAM, KUSEG TLB -> RDRAM, RDP framebuffer overlap, or LWL/LWR/SWL/SWR on RDRAM)!
        if phys < rdram_len && (phys & !7) + 8 <= rdram_len {
            if bus.fastmem_rdp_write_mask() != 0 {
                bus.fastmem_prepare_rdp_range(phys & !7, 8, is_write);
            }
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
                0x22 | 0x26 => {
                    let memory = u32::from_be_bytes(rdram[p & !3..][..4].try_into().unwrap());
                    let (old, byte) = (self.get(i.rt()), p as u64);
                    let value = if i.opcode() == 0x22 {
                        alu::lwl(old, memory, byte)
                    } else {
                        alu::lwr(old, memory, byte, self.scratch.space.wide)
                    };
                    self.set(i.rt(), value);
                }
                0x1A | 0x1B => {
                    let memory = u64::from_be_bytes(rdram[p & !7..][..8].try_into().unwrap());
                    let part = if i.opcode() == 0x1A { alu::ldl } else { alu::ldr };
                    self.set(i.rt(), part(self.get(i.rt()), memory, p as u64));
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
            if let Some(log) = bus_log {
                log.push(HleBusEvent { write: true, phys, size, value: val });
            }
            let wait = bus.write(at, phys, size, val);
            if wait != NO_ANSWER {
                self.now = self.now.saturating_add(u64::from(wait));
            }
            // Any MMIO write can trigger interrupts, DMA, or move `stop_at()` earlier.
            return 1;
        }
        let (raw, wait) = bus.read(at, phys, size);
        if wait == NO_ANSWER {
            self.is_stopped = true;
            self.pipe.pc = pc;
            return 3;
        }
        self.now = self.now.saturating_add(u64::from(wait));
        if let Some(log) = bus_log {
            log.push(HleBusEvent { write: false, phys, size, value: raw });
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
        // Reading certain registers (e.g. SP/DP) can advance RSP or move stop_at; sync if stop or limit reached.
        if bus.stop_at() <= self.now + 1 || self.now >= self.scratch.limit { 1 } else { 0 }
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
            self.scratch.bad_address = a;
            self.cop0.bad_vaddr = a;
        }
        self.end(Halt::Raised(ex));
    }

    /// What instructions leave in the processor that compiled code runs, but for the time and the number of instructions. The other registers of
    /// CP0 are changed only by MTC0 and by the TLB's instructions.
    #[must_use]
    pub fn hle_values(&self) -> HleValues {
        let (cop0, cop1) = (&self.cop0, &self.cop1);
        HleValues {
            general: self.registers.general,
            others: [
                self.registers.hi,
                self.registers.lo,
                u64::from(cop0.status) << 32 | u64::from(cop0.cause),
                cop0.epc,
                u64::from(cop0.pins) << 32 | u64::from(cop1.control),
            ],
            floats: cop1.registers,
        }
    }

    /// As many instructions and cycles later, with all else as it is.
    pub fn hle_pass(&mut self, instructions: u64, cycles: u64) {
        self.instructions += instructions;
        self.now += cycles;
    }

    /// Cause has the interrupt pins as they are after an access to a device.
    pub fn hle_see_pins(&mut self, pins: u8) {
        self.cop0.pins = u32::from(pins & 0x1F) << 10;
        if self.cop0.has_interrupt() {
            self.scratch.limit = 0;
        }
    }

    /// MTC0, ERET, TLBR, TLBWI, TLBWR or TLBP, after its own time and with its number counted. **What it writes is there at once.** It
    /// returns where ERET goes. The limit is 0 after it if everything has to be looked at, as for an interrupt that it lets come.
    pub fn hle_system(&mut self, word: u32) -> u64 {
        let i = Instruction(word);
        let limit = self.scratch.limit;
        let mut target = 0;
        if i.rs() == 4 {
            let value = self.get(i.rt()) as i32 as u64;
            // Only these bits differ when a program keeps interrupts away for a while, and nothing but interrupts depends on them.
            let changed = value as u32 ^ self.cop0.status;
            if i.rd() == register::STATUS && changed & !(status::IE | 0xFF00) == 0 {
                self.cop0.status = value as u32;
            } else {
                self.set_system_internal(i.rd(), value);
            }
        } else if i.function() == 0x18 && self.cop0.status & (status::ERL | KSU) == 0 {
            // ERET to Kernel mode, which this mode already is: all that depends on Status stays.
            self.cop0.status &= !status::EXL;
            self.registers.linked = false;
            target = self.address(self.cop0.epc, 0);
        } else if self.tlb_instruction(i) == Err(Halt::Returned) {
            target = self.scratch.target;
        }
        self.scratch.limit = if self.cop0.has_interrupt() || !self.hle_can_enter() {
            0
        } else {
            limit.min(self.cop0.timer_at)
        };
        target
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
    /// interpreter without flushing D-cache on every step.
    ///
    /// Returns `(keep_running, touched_dcache)` so the caller only flushes D-cache when the stepped instruction
    /// could have populated or dirtied D-cache lines (never for `MFC0`/`MTC0`/`CTC1`/`ERET`/`TLB*`/`SYSCALL`).
    #[inline(never)]
    pub fn hle_step_interp<B: Bus>(&mut self, bus: &mut B, until: u64) -> (bool, bool) {
        let refill_or_fetch = matches!(self.pipe.stage, Stage::Refill | Stage::Fetch);
        if refill_or_fetch {
            self.code.tags.fill(0);
            self.scratch.limit = 0;
        }
        let op = Instruction(self.pipe.word).opcode();
        let may_touch_dcache =
            !matches!(self.pipe.stage, Stage::Start) || matches!(op, 0x1A | 0x1B | 0x20..=0x3F);
        self.scratch.fetch_line = u64::MAX;
        if self.now >= self.scratch.limit && !self.attend(bus, until) {
            return (false, may_touch_dcache);
        }
        self.step(bus);
        (true, may_touch_dcache)
    }

    /// Replays one compiled fast HLE block from `before` against `shadow_rdram` using the exact LLE interpreter
    /// and verifies bit-exact equality of GPRs, HI/LO, FPRs, FCR31 condition bit, next PC, exception state,
    /// RDRAM writes, and bus writes against `after_jit`.
    ///
    /// # Errors
    /// Returns a diagnostic string naming the block PC, instruction words, and the exact differing state.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn hle_lockstep_compare(
        before: &mut Self,
        after_jit: &Self,
        jit_next_pc: u64,
        block_pc: u64,
        block_words: &[u32],
        ends_with_branch: bool,
        mid_block_stop: bool,
        is_exception: bool,
        shadow_rdram: &mut [u8],
        actual_rdram: &[u8],
        jit_dirty_pages: &[u64; 32],
        mid_block_dma_pages: &[u64; 32],
        mmio_log: &[HleBusEvent],
    ) -> Result<(), String> {
        struct ReplayBus<'a> {
            rdram: &'a mut [u8],
            mmio_log: &'a [HleBusEvent],
            log_idx: usize,
            dirty_pages: [u64; 32],
            wrote_ranges: Vec<(u32, u32)>,
            mismatch: Option<String>,
        }
        impl ReplayBus<'_> {
            fn mark_dirty(&mut self, addr: u32, len: u32) {
                self.wrote_ranges.push((addr, addr.saturating_add(len)));
                let page = (addr >> 12) as usize;
                if page < 2048 {
                    self.dirty_pages[page >> 6] |= 1u64 << (page & 63);
                }
            }
            fn read_rdram(&self, addr: u32, size: Size) -> u64 {
                let p = addr as usize;
                match size {
                    Size::Byte => u64::from(self.rdram[p]),
                    Size::Half => u64::from(u16::from_be_bytes([self.rdram[p], self.rdram[p + 1]])),
                    Size::Word => u64::from(u32::from_be_bytes([
                        self.rdram[p],
                        self.rdram[p + 1],
                        self.rdram[p + 2],
                        self.rdram[p + 3],
                    ])),
                    Size::Double => u64::from_be_bytes(self.rdram[p..p + 8].try_into().unwrap()),
                }
            }
            fn write_rdram(&mut self, addr: u32, size: Size, value: u64) {
                let p = addr as usize;
                let len = match size {
                    Size::Byte => {
                        self.rdram[p] = value as u8;
                        1
                    }
                    Size::Half => {
                        self.rdram[p..p + 2].copy_from_slice(&(value as u16).to_be_bytes());
                        2
                    }
                    Size::Word => {
                        self.rdram[p..p + 4].copy_from_slice(&(value as u32).to_be_bytes());
                        4
                    }
                    Size::Double => {
                        self.rdram[p..p + 8].copy_from_slice(&value.to_be_bytes());
                        8
                    }
                };
                self.mark_dirty(addr, len);
            }
        }
        impl Bus for ReplayBus<'_> {
            fn read(&mut self, _at: u64, address: u32, size: Size) -> (u64, u32) {
                let len = match size {
                    Size::Byte => 1,
                    Size::Half => 2,
                    Size::Word => 4,
                    Size::Double => 8,
                };
                if (address as usize) + len <= self.rdram.len() {
                    return (self.read_rdram(address, size), 0);
                }
                if let Some(ev) = self.mmio_log.get(self.log_idx)
                    && !ev.write
                    && ev.phys == address
                    && ev.size == size
                {
                    self.log_idx += 1;
                    return (ev.value, 0);
                }
                if self.mismatch.is_none() {
                    self.mismatch = Some(format!(
                        "bus read mismatch at phys={address:#010x} size={size:?} (log_idx={}/{})",
                        self.log_idx,
                        self.mmio_log.len()
                    ));
                }
                (0, 0)
            }
            fn write(&mut self, _at: u64, address: u32, size: Size, value: u64) -> u32 {
                let len = match size {
                    Size::Byte => 1,
                    Size::Half => 2,
                    Size::Word => 4,
                    Size::Double => 8,
                };
                if (address as usize) + len <= self.rdram.len() {
                    self.write_rdram(address, size, value);
                    return 0;
                }
                let mask = match size {
                    Size::Byte => 0xFF,
                    Size::Half => 0xFFFF,
                    Size::Word => 0xFFFF_FFFF,
                    Size::Double => u64::MAX,
                };
                if let Some(ev) = self.mmio_log.get(self.log_idx)
                    && ev.write
                    && ev.phys == address
                    && ev.size == size
                    && (ev.value & mask) == (value & mask)
                {
                    self.log_idx += 1;
                    return 0;
                }
                if self.mismatch.is_none() {
                    self.mismatch = Some(format!(
                        "bus write mismatch at phys={address:#010x} size={size:?} (log_idx={}/{})",
                        self.log_idx,
                        self.mmio_log.len()
                    ));
                }
                0
            }
            fn write_masked(&mut self, _at: u64, address: u32, value: u64, mask: u8) -> u32 {
                let base = (address & !7) as usize;
                if base + 8 <= self.rdram.len() {
                    let bytes = value.to_be_bytes();
                    for i in 0..8 {
                        if (mask & (1 << (7 - i))) != 0 {
                            self.rdram[base + i] = bytes[i];
                        }
                    }
                    self.mark_dirty(address & !7, 8);
                    return 0;
                }
                if self.mismatch.is_none() {
                    self.mismatch = Some(format!(
                        "unexpected write_masked outside RDRAM at {address:#010x} mask={mask:#04x}"
                    ));
                }
                0
            }
            fn read_line(&mut self, _at: u64, address: u32, words: &mut [u32]) -> u32 {
                let base = address as usize;
                let bytes = words.len() * 4;
                if base + bytes <= self.rdram.len() {
                    for (i, w) in words.iter_mut().enumerate() {
                        let o = base + i * 4;
                        *w = u32::from_be_bytes([
                            self.rdram[o],
                            self.rdram[o + 1],
                            self.rdram[o + 2],
                            self.rdram[o + 3],
                        ]);
                    }
                    return 0;
                }
                // Cached KSEG0 access past RDRAM end (e.g. open bus at 0x0080_0000): the fast HLE
                // JIT emits a single `hle_mem_slow` bus access rather than a 16-byte cache refill.
                words.fill(0);
                let line_end = address.saturating_add(bytes as u32);
                let mut matched = false;
                while self.log_idx < self.mmio_log.len() {
                    let ev = self.mmio_log[self.log_idx];
                    if !ev.write && ev.phys >= address && ev.phys < line_end {
                        self.log_idx += 1;
                        matched = true;
                        let off = (ev.phys - address) as usize;
                        let wi = off / 4;
                        let bo = off % 4;
                        match ev.size {
                            Size::Byte if wi < words.len() => {
                                let shift = (3 - bo) * 8;
                                words[wi] = (words[wi] & !(0xFF << shift))
                                    | (((ev.value as u32) & 0xFF) << shift);
                            }
                            Size::Half if wi < words.len() && bo <= 2 => {
                                let shift = (2 - bo) * 8;
                                words[wi] = (words[wi] & !(0xFFFF << shift))
                                    | (((ev.value as u32) & 0xFFFF) << shift);
                            }
                            Size::Word if wi < words.len() => {
                                words[wi] = ev.value as u32;
                            }
                            Size::Double if wi + 1 < words.len() => {
                                words[wi] = (ev.value >> 32) as u32;
                                words[wi + 1] = ev.value as u32;
                            }
                            _ => {}
                        }
                    } else {
                        break;
                    }
                }
                if !matched {
                    // On a write-allocate D-cache, a cached store (`SB`/`SH`/`SW`/`SD`) past RDRAM
                    // end issues a `read_line` refill before the later `write_line` flush; accept
                    // that refill if a logged write falls inside this line (leaving it for `write_line`).
                    let has_write_in_line = self.mmio_log[self.log_idx..]
                        .iter()
                        .any(|ev| ev.write && ev.phys >= address && ev.phys < line_end);
                    if !has_write_in_line && self.mismatch.is_none() {
                        self.mismatch =
                            Some(format!("unexpected read_line outside RDRAM at {address:#010x}"));
                    }
                }
                0
            }
            fn write_line(&mut self, _at: u64, address: u32, words: &[u32; 4]) -> u32 {
                let base = address as usize;
                let bytes = words.len() * 4;
                if base + bytes <= self.rdram.len() {
                    for (i, &w) in words.iter().enumerate() {
                        let o = base + i * 4;
                        self.rdram[o..o + 4].copy_from_slice(&w.to_be_bytes());
                    }
                    self.mark_dirty(address, bytes as u32);
                    return 0;
                }
                let line_end = address.saturating_add(bytes as u32);
                let mut matched = false;
                while self.log_idx < self.mmio_log.len() {
                    let ev = self.mmio_log[self.log_idx];
                    if ev.write && ev.phys >= address && ev.phys < line_end {
                        self.log_idx += 1;
                        matched = true;
                    } else {
                        break;
                    }
                }
                if !matched && self.mismatch.is_none() {
                    self.mismatch =
                        Some(format!("unexpected write_line outside RDRAM at {address:#010x}"));
                }
                0
            }
            fn stop_at(&self) -> u64 {
                u64::MAX
            }
            fn interrupts(&self) -> u8 {
                0
            }
            fn pass_stop(&mut self, _waiting: bool) -> bool {
                false
            }
        }

        // Prepare `before` at `block_pc` with clean caches and empty write buffer so it reads strictly from `shadow_rdram`.
        before.data.tags.fill(0);
        before.code.tags.fill(0);
        before.buffer = crate::buffer::Buffer::default();
        before.scratch.fetch_line = u64::MAX;
        before.scratch.limit = u64::MAX;
        before.scratch.used_at = before.now;
        before.pipe.pc = block_pc;
        before.pipe.next = block_pc.wrapping_add(4);
        before.pipe.delayed = false;
        before.pipe.stage = Stage::Start;
        before.pipe.fault = Fault::None;
        before.pipe.needed = 0;
        before.pipe.waited = 0;
        before.pipe.waited_fetch = 0;
        before.pipe.after_store = 0;
        before.pipe.filled_at = 0;

        let rdram_len = shadow_rdram.len() as u32;
        if let Some(p) = before.hle_code_phys(block_pc, rdram_len) {
            let i = p as usize;
            before.pipe.word = u32::from_be_bytes([
                shadow_rdram[i],
                shadow_rdram[i + 1],
                shadow_rdram[i + 2],
                shadow_rdram[i + 3],
            ]);
        }
        if let Some(p) = before.hle_code_phys(before.pipe.next, rdram_len) {
            let i = p as usize;
            before.pipe.next_word = u32::from_be_bytes([
                shadow_rdram[i],
                shadow_rdram[i + 1],
                shadow_rdram[i + 2],
                shadow_rdram[i + 3],
            ]);
        }

        let mut rbus = ReplayBus {
            rdram: shadow_rdram,
            mmio_log,
            log_idx: 0,
            dirty_pages: [0; 32],
            wrote_ranges: Vec::new(),
            mismatch: None,
        };

        let before_exl = (before.cop0.status & status::EXL) != 0;
        let jit_delta = after_jit.instructions.saturating_sub(before.instructions);
        let max_steps = if is_exception {
            block_words.len() as u64 + 1
        } else if mid_block_stop {
            jit_delta
        } else {
            block_words.len() as u64
        };

        let branch_pc = if ends_with_branch && block_words.len() >= 2 {
            Some(block_pc.wrapping_add(((block_words.len() - 2) as u64) * 4))
        } else {
            None
        };

        let mut steps = 0u64;
        let mut iters = 0u64;
        let mut ran_branch = false;
        let mut lle_exception = false;
        while steps < max_steps && !before.is_stopped && iters < 20_000 {
            iters += 1;
            let cur_pc = before.pipe.pc;
            let in_delay = before.pipe.delayed;
            let prev_insns = before.instructions;
            before.step(&mut rbus);

            let now_exl = (before.cop0.status & status::EXL) != 0;
            if (!before_exl && now_exl) || before.is_stopped {
                lle_exception = true;
                break;
            }
            if before.instructions == prev_insns {
                continue;
            }
            steps += 1;
            if !mid_block_stop && !is_exception {
                if in_delay && ran_branch {
                    break;
                }
                if branch_pc == Some(cur_pc) {
                    ran_branch = true;
                    if !before.pipe.delayed {
                        // Branch-likely not taken: delay slot was nullified, block ends now!
                        break;
                    }
                }
            }
        }

        // Drain LLE write buffer and flush LLE D-cache back into `shadow_rdram` so we compare memory & bus writes directly.
        while before.buffer.count > 0 {
            let w = before.buffer.pop();
            match w.kind {
                crate::buffer::Kind::Byte => {
                    let _ = rbus.write(before.now, w.address, Size::Byte, w.data[0]);
                }
                crate::buffer::Kind::Half => {
                    let _ = rbus.write(before.now, w.address, Size::Half, w.data[0]);
                }
                crate::buffer::Kind::Word => {
                    let _ = rbus.write(before.now, w.address, Size::Word, w.data[0]);
                }
                crate::buffer::Kind::Double => {
                    let _ = rbus.write(before.now, w.address, Size::Double, w.data[0]);
                }
                crate::buffer::Kind::Part => {
                    let _ = rbus.write_masked(before.now, w.address, w.data[0], w.mask);
                }
                crate::buffer::Kind::Line => {
                    let words = [
                        (w.data[0] >> 32) as u32,
                        w.data[0] as u32,
                        (w.data[1] >> 32) as u32,
                        w.data[1] as u32,
                    ];
                    let _ = rbus.write_line(before.now, w.address, &words);
                }
            }
        }
        before.flush_and_clear_dcache(&mut rbus);

        let fmt_block = || {
            let ops: Vec<String> = block_words
                .iter()
                .map(|&w| {
                    let i = Instruction(w);
                    format!("{:02x}/{:02x}", i.opcode(), i.function())
                })
                .collect();
            format!("pc={block_pc:#018x} insns={} ops=[{}]", block_words.len(), ops.join(" "))
        };

        if let Some(m) = rbus.mismatch {
            return Err(format!("{} | {m}", fmt_block()));
        }
        if rbus.log_idx != mmio_log.len() {
            return Err(format!(
                "{} | unconsumed bus events: lle={} jit={}",
                fmt_block(),
                rbus.log_idx,
                mmio_log.len()
            ));
        }

        let expected_pc = if is_exception { after_jit.pipe.pc } else { jit_next_pc };
        if before.pipe.pc != expected_pc {
            return Err(format!(
                "{} | PC mismatch: jit={expected_pc:#018x} lle={:#018x} (jit_ex={is_exception} lle_ex={lle_exception} jit_status={:#010x} lle_status={:#010x} jit_cause={:#010x} lle_cause={:#010x})",
                fmt_block(),
                before.pipe.pc,
                after_jit.cop0.status,
                before.cop0.status,
                after_jit.cop0.cause,
                before.cop0.cause,
            ));
        }
        let has_cfc1_fcr31 = block_words.iter().any(|&w| (w & 0xFFE0_F83F) == 0x4440_F800);
        for r in 0..32 {
            let jv = after_jit.registers.general[r];
            let lv = before.registers.general[r];
            if jv != lv {
                // Inline SSE2 FPU does not update FCR31 IEEE cause/flag sticky bits (`0x0003_F07C`);
                // tolerate that bit-mask difference only when this block executes `CFC1 rt, $31`.
                if has_cfc1_fcr31 && ((jv ^ lv) & !0x0003_F07C) == 0 {
                    continue;
                }
                return Err(format!(
                    "{} | GPR r{r} mismatch: diff_bits={:#018x}",
                    fmt_block(),
                    jv ^ lv,
                ));
            }
        }
        if after_jit.registers.hi != before.registers.hi {
            return Err(format!(
                "{} | HI mismatch: diff_bits={:#018x}",
                fmt_block(),
                after_jit.registers.hi ^ before.registers.hi,
            ));
        }
        if after_jit.registers.lo != before.registers.lo {
            return Err(format!(
                "{} | LO mismatch: diff_bits={:#018x}",
                fmt_block(),
                after_jit.registers.lo ^ before.registers.lo,
            ));
        }
        for f in 0..32 {
            if after_jit.cop1.registers[f] != before.cop1.registers[f] {
                return Err(format!(
                    "{} | FPR f{f} mismatch: diff_bits={:#018x}",
                    fmt_block(),
                    after_jit.cop1.registers[f] ^ before.cop1.registers[f],
                ));
            }
        }
        let cond_mask = 1u32 << 23;
        if (after_jit.cop1.control & cond_mask) != (before.cop1.control & cond_mask) {
            return Err(format!(
                "{} | FCR31.C mismatch: diff_bits={:#010x}",
                fmt_block(),
                after_jit.cop1.control ^ before.cop1.control,
            ));
        }
        if (is_exception || lle_exception)
            && (after_jit.cop0.status != before.cop0.status
                || (after_jit.cop0.cause & 0x8000_007C) != (before.cop0.cause & 0x8000_007C)
                || after_jit.cop0.epc != before.cop0.epc
                || after_jit.cop0.bad_vaddr != before.cop0.bad_vaddr)
        {
            return Err(format!(
                "{} | CP0 exception mismatch: jit(st={:#010x},cause={:#010x},epc={:#018x},bad={:#018x}) lle(st={:#010x},cause={:#010x},epc={:#018x},bad={:#018x})",
                fmt_block(),
                after_jit.cop0.status,
                after_jit.cop0.cause,
                after_jit.cop0.epc,
                after_jit.cop0.bad_vaddr,
                before.cop0.status,
                before.cop0.cause,
                before.cop0.epc,
                before.cop0.bad_vaddr,
            ));
        }

        // Compare every 4 KiB page dirtied by either JIT or LLE, excluding pages modified
        // asynchronously mid-block by RCP/DMA (`mid_block_dma_pages`, e.g. RSP `lead()` DMA
        // completing inside an MMIO read) and blocks using `CACHE 0x0D` (`Create_Dirty_Exclusive_D`,
        // which allocates an uninitialized dirty D-cache line).
        let has_create_dirty_excl = block_words.iter().any(|&w| (w & 0xFC1F_0000) == 0xBC0D_0000);
        for chunk in 0..32 {
            let dirty = jit_dirty_pages[chunk] | rbus.dirty_pages[chunk];
            let skip = if has_create_dirty_excl { dirty } else { mid_block_dma_pages[chunk] };
            let mut check_bits = dirty & !skip;
            while check_bits != 0 {
                let b = check_bits.trailing_zeros() as usize;
                check_bits &= check_bits - 1;
                let page = chunk * 64 + b;
                let start = page * 4096;
                let end = (start + 4096).min(actual_rdram.len()).min(rbus.rdram.len());
                if start < end
                    && actual_rdram[start..end] != rbus.rdram[start..end]
                    && let Some(off) = actual_rdram[start..end]
                        .iter()
                        .zip(&rbus.rdram[start..end])
                        .position(|(a, b)| a != b)
                {
                    let addr = start + off;
                    let mmio0 = mmio_log
                        .first()
                        .map(|e| format!("{}:{:#010x}", if e.write { "W" } else { "R" }, e.phys))
                        .unwrap_or_else(|| "none".into());
                    return Err(format!(
                        "{} | RDRAM mismatch at phys={addr:#010x}: diff_bits={:#04x} jit_dirty={} lle_dirty={} lle_wrote={:x?} mmio={}({}) next_pc={:#018x}",
                        fmt_block(),
                        actual_rdram[addr] ^ rbus.rdram[addr],
                        (jit_dirty_pages[chunk] >> b) & 1,
                        (rbus.dirty_pages[chunk] >> b) & 1,
                        rbus.wrote_ranges,
                        mmio_log.len(),
                        mmio0,
                        before.pipe.pc,
                    ));
                }
            }
            // Keep `shadow_rdram` coherent for any skipped (CDE or mid-block DMA) pages.
            let mut resync_bits = skip | mid_block_dma_pages[chunk];
            while resync_bits != 0 {
                let b = resync_bits.trailing_zeros() as usize;
                resync_bits &= resync_bits - 1;
                let page = chunk * 64 + b;
                let start = page * 4096;
                let end = (start + 4096).min(actual_rdram.len()).min(rbus.rdram.len());
                if start < end {
                    rbus.rdram[start..end].copy_from_slice(&actual_rdram[start..end]);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyBus;

    impl Bus for DummyBus {
        fn read(&mut self, _at: u64, _address: u32, _size: Size) -> (u64, u32) {
            (0, 0)
        }
        fn write(&mut self, _at: u64, _address: u32, _size: Size, _value: u64) -> u32 {
            0
        }
        fn write_masked(&mut self, _at: u64, _address: u32, _value: u64, _mask: u8) -> u32 {
            0
        }
        fn read_line(&mut self, _at: u64, _address: u32, line: &mut [u32]) -> u32 {
            line.fill(0);
            0
        }
        fn write_line(&mut self, _at: u64, _address: u32, _line: &[u32; 4]) -> u32 {
            0
        }
        fn stop_at(&self) -> u64 {
            u64::MAX
        }
        fn interrupts(&self) -> u8 {
            0
        }
    }

    #[test]
    fn hle_attend_raises_tlbl_when_pc_is_unmapped_in_rdram() {
        let mut cpu = Vr4300::new();
        let mut bus = DummyBus;
        let rdram = vec![0u8; 4096];
        cpu.set_system(12, 0); // Kernel mode, BEV=0, ERL=0 -> KUSEG goes through TLB (empty).
        cpu.pipe.stage = Stage::Start;
        // Unmapped KUSEG virtual address must force `Stage::Refill` so `attend` raises TLBL to 0x8000_0000.
        let _ = cpu.hle_attend(&mut bus, 100, 0x0010_0000, 10, &rdram);
        assert_eq!(cpu.pc(), 0xFFFF_FFFF_8000_0000);
        assert_eq!(cpu.system(8), 0x0010_0000); // BadVAddr
        assert_eq!(cpu.system(14), 0x0010_0000); // EPC
        assert_eq!((cpu.system(13) >> 2) & 0x1F, 2); // Cause.ExcCode == TLBL
    }

    #[test]
    fn hle_clear_icache_invalidates_stale_instruction_cache_tags() {
        let mut cpu = Vr4300::new();
        cpu.code.tags[0] = cache::VALID;
        cpu.code.tags[12] = 0x0000_1000 | cache::VALID;
        cpu.hle_clear_icache();
        assert!(cpu.code.tags.iter().all(|&t| t == 0));
    }

    #[test]
    fn hle_step_interp_marks_dcache_untouched_for_cop0_mfc0() {
        let mut cpu = Vr4300::new();
        let mut bus = DummyBus;
        let rdram = vec![0u8; 4096];
        // `MFC0 $v0, $9` (Count) at 0x8000_0000, followed by `NOP`.
        let mut mem = rdram;
        mem[0..4].copy_from_slice(&0x4002_4800u32.to_be_bytes());
        cpu.cop0.status &= !status::ERL;
        let _ = cpu.hle_attend(&mut bus, 100, KSEG0_BASE, 10, &mem);
        let (keep, touched_dcache) = cpu.hle_step_interp(&mut bus, 100);
        assert!(keep);
        assert!(!touched_dcache);
    }

    #[test]
    fn hle_mem_slow_charges_bus_wait_cycles_on_device_read_and_write() {
        struct SlowDeviceBus;
        impl Bus for SlowDeviceBus {
            fn read(&mut self, _: u64, _: u32, _: Size) -> (u64, u32) {
                (0x1234_5678, 120)
            }
            fn write(&mut self, _: u64, _: u32, _: Size, _: u64) -> u32 {
                45
            }
            fn write_masked(&mut self, _: u64, _: u32, _: u64, _: u8) -> u32 {
                1
            }
            fn read_line(&mut self, _: u64, _: u32, _: &mut [u32]) -> u32 {
                1
            }
            fn write_line(&mut self, _: u64, _: u32, _: &[u32; 4]) -> u32 {
                1
            }
            fn stop_at(&self) -> u64 {
                1000
            }
            fn interrupts(&self) -> u8 {
                0
            }
        }
        let mut cpu = Vr4300::new();
        cpu.cop0.status &= !status::ERL;
        cpu.now = 10;
        cpu.scratch.limit = 1000;
        let mut bus = SlowDeviceBus;
        let mut rdram = vec![0u8; 4096];
        let mut dirty = [0u64; 32];
        // LW $2, 0($0) from uncached device 0xA400_0000
        let status_r = cpu.hle_mem_slow(
            &mut bus,
            0x8C02_0000,
            0xFFFF_FFFF_A400_0000,
            KSEG0_BASE,
            KSEG0_BASE + 4,
            false,
            &mut rdram,
            &mut dirty,
            None,
        );
        assert_eq!(status_r, 0);
        assert_eq!(cpu.get(2), 0x1234_5678);
        assert_eq!(cpu.now(), 130);

        // SW $2, 0($0) to uncached device 0xA400_0000
        let status_w = cpu.hle_mem_slow(
            &mut bus,
            0xAC02_0000,
            0xFFFF_FFFF_A400_0000,
            KSEG0_BASE + 4,
            KSEG0_BASE + 8,
            false,
            &mut rdram,
            &mut dirty,
            None,
        );
        assert_eq!(status_w, 1);
        assert_eq!(cpu.now(), 175);
    }
}
