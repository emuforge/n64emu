//! **Fast HLE direct-RDRAM x86_64 dynarec (`FastmemJit`):** trades cycle-exact cache-tag simulation for a
//! Pentium-era-overhead direct-RDRAM fast path, flat 16 MiB demand-paged PC->code pointer table, inline SSE2 FPU,
//! 4 KiB dirty/SMC page bitmaps, and coarse RCP synchronization.

#![cfg(all(target_arch = "x86_64", unix))]

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{BuildHasherDefault, Hasher};
use std::time::Instant;

use crate::Error;
use n64_vr4300::recompile::{
    HleBusEvent, HleValues, Instruction, KSEG0_BASE, Layout, MODE_FR, MODE_WIDE_ADDR, layout,
};
use n64_vr4300::{Bus, Vr4300};

use crate::plan::{cycles, is_likely_branch, is_load, is_unconditional, is_wait, static_target};
use crate::x64::{Asm, Cc, DualCodeHeap, Label, Reg, patch_rel32};

/// Maximum guest instructions per compiled fastmem basic block.
const MAX_FAST_INSNS: usize = 32;

/// Executable code heap reserved for fast HLE blocks (8 MiB hot THP + 24 MiB cold).
const FAST_HEAP_BYTES: usize = 32 << 20;

/// Flat PC->code table size: 2,097,152 entries * 8 bytes = 16 MiB virtual (covers full 8 MiB RDRAM at 4-byte granularity).
const PC_TABLE_ENTRIES: usize = (8 << 20) / 4;
const PC_TABLE_BYTES: usize = PC_TABLE_ENTRIES * std::mem::size_of::<*const u8>();

/// How many 4 KiB pages 32-bit virtual addresses have.
const VIRTUAL_PAGES: usize = 1 << 20;
/// How many instructions a 4 KiB page has.
const PAGE_WORDS: usize = 1024;

// SysV callee-saved host registers pinned across ALL compiled blocks (survive C helper calls!):
const CPU: Reg = Reg::Rbx; // *mut Vr4300
const RDRAM: Reg = Reg::R15; // *mut u8 (direct contiguous RDRAM base)
const NOW: Reg = Reg::R14; // live emulated cycle counter
const GPR_SP: Reg = Reg::R12; // live Vr4300::general[29] ($sp)
const GPR_V0: Reg = Reg::R13; // live Vr4300::general[2]  ($v0)
const GPR_RA: Reg = Reg::Rbp; // live Vr4300::general[31] ($ra)

// Live inter-block context registers (caller-saved; reloaded from [rsp + STK_CTX] after C calls!):
const CTX: Reg = Reg::R10; // *mut FastCtx
const LIMIT: Reg = Reg::R11; // live cycle limit

const PINNED_GPRS: [(usize, Reg); 3] = [(29, GPR_SP), (2, GPR_V0), (31, GPR_RA)];

#[inline(always)]
const fn pinned_reg(r: usize) -> Option<Reg> {
    match r {
        29 => Some(GPR_SP),
        2 => Some(GPR_V0),
        31 => Some(GPR_RA),
        _ => None,
    }
}

// Stack slots relative to RSP inside compiled blocks (RSP % 16 == 0 everywhere!):
// [rsp + 0] = return address back to entry trampoline
const STK_CTX: i32 = 8; // *mut FastCtx
const STK_TARGET_PC: i32 = 16; // branch target PC across delay slot

// Exit reasons returned in `FastExit::kind`:
const EXIT_LIMIT: u32 = 0; // reached `until` or bus stop
const EXIT_MISS_PC: u32 = 1; // target PC not yet compiled (or outside RDRAM)
const EXIT_INTERP: u32 = 2; // execute non-compiled instruction (COP0/TLB/ERET/etc.) via interpreter
const EXIT_REENTER: u32 = 3; // exception/SMC/MMIO-sync occurred; re-dispatch at `exit.next_pc`

#[derive(Clone, Copy, Debug, Default)]
struct PhysHasher(u64);

impl Hasher for PhysHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type BuildPhysHasher = BuildHasherDefault<PhysHasher>;

/// Diagnostic counters for [`FastmemJit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastCounts {
    /// Calls to [`FastmemJit::run`].
    pub runs: u64,
    /// Entries from Rust into native code.
    pub entries: u64,
    /// Basic blocks compiled.
    pub blocks_compiled: u64,
    /// 4 KiB code pages invalidated by DMA or `CACHE` ops.
    pub page_invalidations: u64,
    /// Guest VR4300 instructions executed inside compiled code.
    pub compiled_instructions: u64,
    /// Guest instructions of loops that wait, which were passed and not executed.
    pub passed_instructions: u64,
    /// Guest VR4300 instructions stepped via interpreter fallback.
    pub interp_steps: u64,
    /// In-JIT cycle-limit sync hits.
    pub limit_hits: u64,
    /// Slow memory helper calls (MMIO, ROM, TLB, partial loads/stores).
    pub mem_slow_calls: u64,
    /// How often the TLB or the address space changed.
    pub tlb_changes: u64,
    /// Host nanoseconds spent compiling blocks.
    pub compile_nanos: u64,
    /// Bytes of hot machine code allocated.
    pub code_bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FastExit {
    kind: u32,
    pad: u32,
    next_pc: u64,
}

#[repr(C)]
struct FastHelpers {
    hle_limit: unsafe extern "C" fn(*mut c_void, *mut Vr4300, *mut c_void, u64) -> u32,
    hle_mem_slow:
        unsafe extern "C" fn(*mut c_void, *mut Vr4300, *mut c_void, u32, u64, u64, u64, u32) -> u32,
    float_op: unsafe extern "C" fn(*mut Vr4300, u32),
    mult_div: unsafe extern "C" fn(*mut Vr4300, u32),
    smc_inval: unsafe extern "C" fn(*mut c_void, u32),
    icache_inval: unsafe extern "C" fn(*mut c_void, *mut Vr4300, u64, u32),
    system: unsafe extern "C" fn(*mut c_void, *mut Vr4300, u32) -> u64,
    limit_trampoline: *const u8,
    mem_slow_trampoline: *const u8,
    exit_trampoline: *const u8,
}

const HLP_LIMIT: i32 = 0;
const HLP_MEM_SLOW: i32 = 8;
const HLP_FLOAT_OP: i32 = 16;
const HLP_MULT_DIV: i32 = 24;
const HLP_SMC_INVAL: i32 = 32;
const HLP_ICACHE_INVAL: i32 = 40;
const HLP_SYSTEM: i32 = 48;
const HLP_LIMIT_TRAMP: i32 = 56;
const HLP_MEM_TRAMP: i32 = 64;
const HLP_EXIT_TRAMP: i32 = 72;

/// Shared runtime context pointed to by `CTX` (`r10`) and `[rsp + STK_CTX]` during native execution.
#[repr(C)]
struct FastCtx {
    limit: u64,
    pc_table: *mut *const u8,
    rdram_size: u64,
    bus: *mut c_void,
    helpers: *const FastHelpers,
    exit: *mut FastExit,
    until: u64,
    expected_mode: u64,
    jit_ptr: *mut c_void,
    rdram_ptr: *mut u8,
    rdp_write_mask: u64,
    dirty_pages: [u64; 32],
    code_pages: [u64; 32],
    /// [`DataMap::read`] and [`DataMap::write`].
    read_map: *const u32,
    write_map: *const u32,
    /// [`CodeMap::pages`] of the active mode.
    code_map: *const *const CodePage,
    /// Not 0 when a device was read since a loop that waits set it to 0.
    device_reads: u64,
    /// [`FastCounts::passed_instructions`].
    passed: u64,
    /// The 4 KB pages of regions in `rdp_write_mask` that the RDP writes nothing to.
    rdp_spares: [u64; 32],
    /// It goes up with all that a loop that waits may not do ([`Round`]): what a device does or answers can be something else each time.
    effects: u64,
}

const CTX_LIMIT: i32 = 0;
const CTX_PC_TABLE: i32 = 8;
const CTX_RDRAM_SIZE: i32 = 16;
const CTX_BUS: i32 = 24;
const CTX_HELPERS: i32 = 32;
const CTX_EXIT: i32 = 40;
const CTX_JIT_PTR: i32 = 64;
const CTX_RDP_WRITE_MASK: i32 = 80;
const CTX_DIRTY: i32 = 88;
const CTX_CODE: i32 = 88 + 256;
const CTX_READ_MAP: i32 = 88 + 512;
const CTX_WRITE_MAP: i32 = 88 + 520;
const CTX_CODE_MAP: i32 = 88 + 528;
const CTX_DEVICE_READS: i32 = 88 + 536;
const CTX_PASSED: i32 = 88 + 544;
const CTX_RDP_SPARES: i32 = 88 + 552;
const CTX_EFFECTS: i32 = 88 + 808;

const _: () = {
    assert!(std::mem::offset_of!(FastCtx, limit) == CTX_LIMIT as usize);
    assert!(std::mem::offset_of!(FastCtx, pc_table) == CTX_PC_TABLE as usize);
    assert!(std::mem::offset_of!(FastCtx, rdram_size) == CTX_RDRAM_SIZE as usize);
    assert!(std::mem::offset_of!(FastCtx, bus) == CTX_BUS as usize);
    assert!(std::mem::offset_of!(FastCtx, helpers) == CTX_HELPERS as usize);
    assert!(std::mem::offset_of!(FastCtx, exit) == CTX_EXIT as usize);
    assert!(std::mem::offset_of!(FastCtx, jit_ptr) == CTX_JIT_PTR as usize);
    assert!(std::mem::offset_of!(FastCtx, rdp_write_mask) == CTX_RDP_WRITE_MASK as usize);
    assert!(std::mem::offset_of!(FastCtx, dirty_pages) == CTX_DIRTY as usize);
    assert!(std::mem::offset_of!(FastCtx, code_pages) == CTX_CODE as usize);
    assert!(std::mem::offset_of!(FastCtx, read_map) == CTX_READ_MAP as usize);
    assert!(std::mem::offset_of!(FastCtx, write_map) == CTX_WRITE_MAP as usize);
    assert!(std::mem::offset_of!(FastCtx, code_map) == CTX_CODE_MAP as usize);
    assert!(std::mem::offset_of!(FastCtx, device_reads) == CTX_DEVICE_READS as usize);
    assert!(std::mem::offset_of!(FastCtx, passed) == CTX_PASSED as usize);
    assert!(std::mem::offset_of!(FastCtx, rdp_spares) == CTX_RDP_SPARES as usize);
    assert!(std::mem::offset_of!(FastCtx, effects) == CTX_EFFECTS as usize);
};

type FastTrampolineFn = unsafe extern "C" fn(entry: *const u8, cpu: *mut Vr4300, ctx: *mut FastCtx);

unsafe extern "C" fn helper_float_op(cpu: *mut Vr4300, word: u32) {
    // SAFETY: valid pointer passed from `FastmemJit::run`.
    unsafe { (*cpu).hle_float_op(word) }
}

unsafe extern "C" fn helper_mult_div(cpu: *mut Vr4300, word: u32) {
    // SAFETY: valid pointer passed from `FastmemJit::run`.
    unsafe { (*cpu).hle_mult_div(word) }
}

unsafe extern "C" fn helper_smc_inval(jit_ptr: *mut c_void, page: u32) {
    // SAFETY: valid pointer to live `FastmemJit`.
    let jit = unsafe { &mut *jit_ptr.cast::<FastmemJit>() };
    jit.invalidate_page(page as usize);
}

unsafe extern "C" fn helper_icache_inval(
    jit_ptr: *mut c_void,
    cpu: *mut Vr4300,
    addr: u64,
    cache_op: u32,
) {
    // SAFETY: valid pointers to live `FastmemJit` and `Vr4300`.
    let (jit, cpu) = unsafe { (&mut *jit_ptr.cast::<FastmemJit>(), &mut *cpu) };
    jit.ctx.effects += 1;
    cpu.hle_clear_icache();
    if cache_op == 0x10 {
        // Hit_Invalidate_I: invalidate the specific virtual address's 4 KiB page.
        if let Some(phys) = cpu.hle_code_phys(addr & !3, jit.rdram_size) {
            jit.invalidate_page((phys >> 12) as usize);
        } else {
            jit.invalidate_written_code_pages();
        }
    } else {
        // Index_Invalidate_I (`0x00`, used by libultra `osInvalICache` for >=16 KiB overlays)
        // and Fill_I (`0x14`) can invalidate any physical line regardless of `addr` tags:
        // hash-verify all compiled code pages written since the last I-cache invalidation.
        jit.invalidate_written_code_pages();
    }
}

/// The instruction of CP0 that ends a block ([`FastOp::System`]). It returns where ERET goes.
unsafe extern "C" fn helper_system(jit_ptr: *mut c_void, cpu: *mut Vr4300, word: u32) -> u64 {
    // SAFETY: valid pointers to live `FastmemJit` and `Vr4300`.
    let (jit, cpu) = unsafe { (&mut *jit_ptr.cast::<FastmemJit>(), &mut *cpu) };
    let target = cpu.hle_system(word);
    // What the others change is in `HleValues`
    let i = Instruction(word);
    if !(i.rs() == 4 && matches!(i.rd(), STATUS | CAUSE | EPC)
        || i.rs() == 16 && i.function() == 0x18)
    {
        jit.ctx.effects += 1;
    }
    jit.follow_tlb(cpu);
    // The next block sees the limit first. So an interrupt is taken there, and a mode that it is not for leaves the compiled code.
    if u64::from(cpu.hle_mode()) == jit.ctx.expected_mode {
        jit.ctx.limit = cpu.limit();
    } else {
        jit.ctx.limit = 0;
    }
    target
}

/// The processor has come to the limit at `pc`. It returns 0 at the stop of the run, 1 if the compiled code goes on, and 2 if it is no more for
/// the state that the processor is in.
unsafe extern "C" fn helper_hle_limit<B: Bus>(
    jit_ptr: *mut c_void,
    cpu: *mut Vr4300,
    bus_ptr: *mut c_void,
    pc: u64,
) -> u32 {
    // SAFETY: valid pointers passed from `FastmemJit::run::<B>`.
    let (jit, cpu, bus) =
        unsafe { (&mut *jit_ptr.cast::<FastmemJit>(), &mut *cpu, &mut *bus_ptr.cast::<B>()) };
    jit.counts.limit_hits += 1;
    jit.ctx.effects += 1;
    jit.commit_dirty(bus);
    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus` for this call.
    let rdram_slice =
        unsafe { std::slice::from_raw_parts(jit.ctx.rdram_ptr, jit.rdram_size as usize) };
    let keep = cpu.hle_attend(bus, jit.ctx.until, pc, cpu.now(), rdram_slice);
    jit.sync_dma_dirty(bus);
    jit.see_rdp(bus);
    if !keep {
        return 0;
    }
    if jit.lockstep {
        bus.fastmem_prepare_rdp();
        return 0;
    }
    if !cpu.hle_can_enter() || u64::from(cpu.hle_mode()) != jit.ctx.expected_mode {
        return 2;
    }
    jit.follow_tlb(cpu);
    jit.ctx.limit = cpu.limit();
    1
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn helper_hle_mem_slow<B: Bus>(
    jit_ptr: *mut c_void,
    cpu: *mut Vr4300,
    bus_ptr: *mut c_void,
    word: u32,
    addr: u64,
    pc: u64,
    target_pc: u64,
    is_delay_slot: u32,
) -> u32 {
    // SAFETY: valid pointers passed from `FastmemJit::run::<B>`.
    let (jit, cpu, bus) =
        unsafe { (&mut *jit_ptr.cast::<FastmemJit>(), &mut *cpu, &mut *bus_ptr.cast::<B>()) };
    jit.counts.mem_slow_calls += 1;
    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus` for this call.
    let rdram_slice =
        unsafe { std::slice::from_raw_parts_mut(jit.ctx.rdram_ptr, jit.rdram_size as usize) };
    let op = Instruction(word).opcode();
    let is_write = matches!(
        op,
        0x28 | 0x29 | 0x2A | 0x2B | 0x2C | 0x2D | 0x2E | 0x38 | 0x39 | 0x3C | 0x3D | 0x3F
    );
    let reached = cpu.hle_reached(addr, is_write);
    let device = reached.filter(|&phys| phys >= jit.rdram_size);
    if device.is_some_and(|phys| jit.lockstep || !bus.fastmem_is_apart(phys, is_write)) {
        jit.commit_dirty(bus);
    }
    let bus_log = jit.lockstep.then_some(&mut jit.lockstep_bus_log);
    let status = cpu.hle_mem_slow(
        bus,
        word,
        addr,
        pc,
        target_pc,
        is_delay_slot != 0,
        rdram_slice,
        &mut jit.ctx.dirty_pages,
        bus_log,
    );
    let mut in_region = None;
    match reached {
        Some(phys) if phys < jit.rdram_size => {
            if status == 0 {
                jit.data_map.fill(addr, phys, is_write);
                in_region = (jit.ctx.rdp_write_mask >> (phys >> 17) & 1 != 0).then_some(phys);
            }
        }
        Some(phys) if !is_write && bus.fastmem_is_steady(cpu.now(), phys) => {}
        phys => {
            jit.ctx.device_reads += 1;
            // The mask is the processor's own, and an interrupt that comes changes the pins, which are in `HleValues`
            if phys != Some(MI_MASK) {
                jit.ctx.effects += 1;
            }
        }
    }
    if !jit.lockstep && status < 2 {
        jit.sync_dma_dirty(bus);
    }
    // Any access can bring a device up to now, and its interrupt with that. It comes before the next block: a game that reads that the RSP
    // has ended may not start it again before that.
    if status < 2 && device.is_some() {
        cpu.hle_see_pins(bus.interrupts());
    }
    // Also a read can bring the next stop nearer, as it brings the RSP up to now.
    cpu.hle_lower_limit(bus.stop_at().min(jit.ctx.until));
    if status == 3 {
        jit.ctx.effects += 1;
    } else if status < 2
        && is_write
        && reached == Some(MI_MASK)
        && jit.passes_waits
        && !jit.lockstep
    {
        pass_round(jit, cpu, bus, pc);
    }
    jit.ctx.limit = cpu.limit();
    jit.see_rdp(bus);
    if let Some(phys) = in_region
        && !bus.fastmem_rdp_writes(phys & !0xFFF, 1 << 12)
    {
        jit.ctx.rdp_spares[phys as usize >> 18] |= 1 << (phys >> 12 & 63);
    }
    status
}

/// The physical address of the MI's register that says which interrupts may come. Programs that keep interrupts away for a while write it.
const MI_MASK: u32 = 0x0430_000C;
/// How many pages a loop that waits may write to.
const ROUND_PAGES: usize = 4;

/// **A loop that waits, of any number of blocks.** An idle loop through a game's operating system keeps interrupts away and lets them come in each
/// round, so a round is looked at where it writes [`MI_MASK`].
///
/// If a round begins and ends with the same [`HleValues`], has the same bytes at both in all pages that it writes to, and has no effect in it
/// ([`FastCtx::effects`]), then the next one does the same, and so on up to the limit.
struct Round {
    /// The instruction that writes, and the processor there.
    pc: u64,
    values: Option<HleValues>,
    /// The cycle and the number of instructions there.
    at: (u64, u64),
    effects: u64,
    /// The pages that this round has written to and that were handed to the bus since. The others are in `FastCtx::dirty_pages`.
    written: [u64; 32],
    /// The pages that the last round wrote to, and their bytes after it. Empty before a whole round was seen.
    pages: Vec<(u32, Vec<u8>)>,
    seen: u8,
}

/// Looks at the round that ends with this write of [`MI_MASK`], and passes those after it that are the same.
fn pass_round<B: Bus>(jit: &mut FastmemJit, cpu: &mut Vr4300, bus: &mut B, pc: u64) {
    let values = cpu.hle_values();
    let at = (cpu.now(), cpu.instructions());
    let same = jit.round.pc == pc
        && jit.round.effects == jit.ctx.effects
        && jit.round.values.as_ref() == Some(&values);
    let before = std::mem::replace(&mut jit.round.at, at);
    if !same {
        jit.round.pc = pc;
        jit.round.effects = jit.ctx.effects;
        jit.round.values = Some(values);
        jit.round.seen = 0;
        return;
    }
    if jit.round.seen == 0 {
        // From here on, the written pages are those of one round
        jit.commit_dirty(bus);
        jit.round.written = [0; 32];
        jit.round.pages.clear();
        jit.round.seen = 1;
        return;
    }
    jit.commit_dirty(bus);
    let dirty = std::mem::take(&mut jit.round.written);
    let count: u32 = dirty.iter().map(|word| word.count_ones()).sum();
    if count as usize > ROUND_PAGES {
        jit.round.seen = 0;
        return;
    }
    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus` for this call.
    let rdram = unsafe { std::slice::from_raw_parts(jit.ctx.rdram_ptr, jit.rdram_size as usize) };
    let bytes = |page: u32| &rdram[(page as usize) << 12..(page as usize + 1) << 12];
    let written = |page: u32| dirty[page as usize >> 6] >> (page & 63) & 1 != 0;
    let is_same = jit.round.seen == 2
        && jit.round.pages.len() == count as usize
        && jit.round.pages.iter().all(|(page, old)| written(*page) && old == bytes(*page));
    if !is_same {
        jit.round.pages.clear();
        for page in (0..jit.rdram_size >> 12).filter(|&page| written(page)) {
            jit.round.pages.push((page, bytes(page).to_vec()));
        }
        jit.round.seen = 2;
        return;
    }
    let (cycles, instructions) = (at.0 - before.0, at.1 - before.1);
    let limit = cpu.limit();
    if cycles != 0 && at.0 < limit {
        // Each block of these rounds begins before the limit. The last one is run, so its accesses bring the RSP up to their time
        let rounds = ((limit - 1 - at.0) / cycles).saturating_sub(1);
        cpu.hle_pass(rounds * instructions, rounds * cycles);
        jit.ctx.passed += rounds * instructions;
        jit.round.at = (cpu.now(), cpu.instructions());
    }
}

/// Demand-paged 16 MiB flat PC -> native code pointer table covering 8 MiB of RDRAM.
struct PcTable {
    ptr: *mut *const u8,
}

impl PcTable {
    fn new() -> Option<Self> {
        // SAFETY: anonymous RW mmap; zero-initialized lazily by kernel.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PC_TABLE_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        Some(Self { ptr: ptr.cast::<*const u8>() })
    }

    #[inline(always)]
    fn get(&self, phys: u32) -> Option<*const u8> {
        let idx = (phys >> 2) as usize;
        if idx >= PC_TABLE_ENTRIES {
            return None;
        }
        // SAFETY: bounds checked above.
        let p = unsafe { *self.ptr.add(idx) };
        if p.is_null() { None } else { Some(p) }
    }

    #[inline(always)]
    fn set(&mut self, phys: u32, code: *const u8) {
        let idx = (phys >> 2) as usize;
        if idx < PC_TABLE_ENTRIES {
            // SAFETY: bounds checked above.
            unsafe {
                *self.ptr.add(idx) = code;
            }
        }
    }

    #[inline(always)]
    fn clear_entry(&mut self, phys: u32) {
        self.set(phys, std::ptr::null());
    }
}

impl Drop for PcTable {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` came from `libc::mmap` with `PC_TABLE_BYTES`.
        unsafe {
            libc::munmap(self.ptr.cast::<libc::c_void>(), PC_TABLE_BYTES);
        }
    }
}

/// An array of zeros that the host only gives memory for where it is written.
struct Zeroed<T> {
    ptr: *mut T,
    len: usize,
}

impl<T: Copy> Zeroed<T> {
    fn new(len: usize) -> Option<Self> {
        // SAFETY: an anonymous mapping, which is all zeros, and is checked below.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len * std::mem::size_of::<T>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        (ptr != libc::MAP_FAILED).then(|| Self { ptr: ptr.cast::<T>(), len })
    }

    fn get(&self, index: usize) -> T {
        assert!(index < self.len);
        // SAFETY: inside of the mapping. `T` is an integer or a raw pointer, for which zeros are a value.
        unsafe { *self.ptr.add(index) }
    }

    fn set(&mut self, index: usize, value: T) {
        assert!(index < self.len);
        // SAFETY: inside of the mapping.
        unsafe { *self.ptr.add(index) = value }
    }
}

impl<T> Drop for Zeroed<T> {
    fn drop(&mut self) {
        // SAFETY: the mapping that `new` made, with its size.
        unsafe {
            libc::munmap(self.ptr.cast::<c_void>(), self.len * std::mem::size_of::<T>());
        }
    }
}

/// The page number of an address that is a 32-bit one with its sign extended.
fn virtual_page(address: u64) -> Option<usize> {
    (address as i32 as u64 == address).then_some((address as u32 >> 12) as usize)
}

/// Whether the TLB maps this page of 32-bit addresses: all but kseg0 and kseg1.
const fn is_mapped(page: usize) -> bool {
    page < 0x8_0000 || page >= 0xC_0000
}

/// **Where loads and stores outside of kseg0 find RDRAM.** An entry is for one virtual page: the bits in which its address and the physical
/// one differ, and bit 0 set. 0 is a page that has to go to [`Vr4300::hle_mem_slow`]: one that was not used yet, that is no RDRAM, or
/// whose access raises an exception. All entries that depend on the TLB go when the processor's translations do ([`FastmemJit::follow_tlb`]).
struct DataMap {
    read: Zeroed<u32>,
    write: Zeroed<u32>,
    mapped: Vec<u32>,
    direct: Vec<u32>,
    epoch: u32,
}

impl DataMap {
    fn new() -> Option<Self> {
        Some(Self {
            read: Zeroed::new(VIRTUAL_PAGES)?,
            write: Zeroed::new(VIRTUAL_PAGES)?,
            mapped: Vec::new(),
            direct: Vec::new(),
            epoch: 0,
        })
    }

    fn fill(&mut self, address: u64, physical: u32, is_write: bool) {
        let Some(page) = virtual_page(address) else { return };
        let entry = (address as u32 ^ physical) & !0xFFF | 1;
        let map = if is_write { &mut self.write } else { &mut self.read };
        if map.get(page) != entry {
            map.set(page, entry);
            let list = if is_mapped(page) { &mut self.mapped } else { &mut self.direct };
            list.push(page as u32);
        }
    }

    fn forget_mapped(&mut self) {
        for page in self.mapped.drain(..) {
            self.read.set(page as usize, 0);
            self.write.set(page as usize, 0);
        }
    }

    fn forget_all(&mut self) {
        self.forget_mapped();
        for page in self.direct.drain(..) {
            self.read.set(page as usize, 0);
            self.write.set(page as usize, 0);
        }
    }
}

/// The compiled blocks that start in one page of code that the TLB maps, by the word that they start at.
type CodePage = [*const u8; PAGE_WORDS];

/// **Where jumps find code that the TLB maps.** A block knows its virtual address, and its words come from a physical page. So blocks are kept for
/// each pair of these, also while the TLB does not have it. `pages` has the pairs that the TLB has now, as far as they were used.
struct CodeMap {
    pages: Zeroed<*const CodePage>,
    filled: Vec<u32>,
    epoch: u32,
    kept: HashMap<u64, Box<CodePage>, BuildPhysHasher>,
}

impl CodeMap {
    fn new() -> Option<Self> {
        Some(Self {
            pages: Zeroed::new(VIRTUAL_PAGES)?,
            filled: Vec::new(),
            epoch: 0,
            kept: HashMap::default(),
        })
    }

    fn forget_pages(&mut self) {
        for page in self.filled.drain(..) {
            self.pages.set(page as usize, std::ptr::null());
        }
    }

    /// The block at a virtual page and a physical address. The TLB has this pair now, so jumps find it from now on.
    fn enter(&mut self, page: usize, physical: u32) -> *const u8 {
        let kept = self
            .kept
            .entry(link_key(Some(page as u32), physical & !0xFFF))
            .or_insert_with(|| Box::new([std::ptr::null(); PAGE_WORDS]));
        let found: *const CodePage = &raw const **kept;
        if self.pages.get(page) != found {
            self.pages.set(page, found);
            self.filled.push(page as u32);
        }
        kept[(physical >> 2) as usize % PAGE_WORDS]
    }

    fn set(&mut self, page: u32, physical: u32, code: *const u8) {
        if let Some(kept) = self.kept.get_mut(&link_key(Some(page), physical & !0xFFF)) {
            kept[(physical >> 2) as usize % PAGE_WORDS] = code;
        }
    }
}

/// What a block is found by: its physical address, and its virtual page if the TLB maps it.
fn link_key(page: Option<u32>, physical: u32) -> u64 {
    page.map_or(0, |page| (u64::from(page) + 1) << 32) | u64::from(physical)
}

/// Metadata for one compiled block in a 4 KiB page so unchanged blocks survive DMA / `CACHE` sweeps.
#[derive(Clone, Copy)]
struct CompiledBlockMeta {
    phys: u32,
    /// Its virtual page, if the TLB maps it.
    page: Option<u32>,
    len_words: u16,
    hash: u64,
}

#[inline]
fn hash_rdram_words(rdram: &[u8], phys: u32, len_words: usize) -> u64 {
    let start = phys as usize;
    let end = start + len_words * 4;
    if end > rdram.len() {
        return 0;
    }
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for chunk in rdram[start..end].as_chunks::<4>().0 {
        let w = u32::from_be_bytes(*chunk);
        h = (h ^ u64::from(w)).wrapping_mul(0x100_0000_01B3);
    }
    h
}

/// Maps `cpu.hle_mode()` (`MODE_WIDE_ADDR`, `MODE_FR`) to a dense `0..4` cache slot.
#[inline(always)]
const fn mode_index(mode: u8) -> usize {
    let wide = if mode & MODE_WIDE_ADDR != 0 { 1 } else { 0 };
    let fr = if mode & MODE_FR != 0 { 2 } else { 0 };
    wide | fr
}

/// Compiled block lookup tables and patch links for one `(wide_addr, fr)` CPU mode combination.
struct ModeCache {
    pc_table: PcTable,
    /// Compiled blocks per 4 KiB RDRAM page (`0..2048`) for O(touched) content-verified invalidation.
    page_pcs: Vec<Vec<CompiledBlockMeta>>,
    /// Code that the TLB maps.
    code_map: CodeMap,
    /// Direct `jmp rel32` patch sites by the block that they go to ([`link_key`]).
    incoming_links: HashMap<u64, Vec<(*mut u8, *const u8)>, BuildPhysHasher>,
}

impl ModeCache {
    fn new() -> Option<Self> {
        Some(Self {
            pc_table: PcTable::new()?,
            page_pcs: vec![Vec::new(); 2048],
            code_map: CodeMap::new()?,
            incoming_links: HashMap::default(),
        })
    }

    /// Takes a block away: nothing finds it any more, and what jumped to it leaves the compiled code there.
    fn unlink(&mut self, meta: CompiledBlockMeta) {
        match meta.page {
            Some(page) => self.code_map.set(page, meta.phys, std::ptr::null()),
            None => self.pc_table.clear_entry(meta.phys),
        }
        if let Some(links) = self.incoming_links.get(&link_key(meta.page, meta.phys)) {
            for &(site, miss) in links {
                // SAFETY: `site` and `miss` live in our `DualCodeHeap`.
                unsafe {
                    patch_rel32(site, miss);
                }
            }
        }
    }
}

/// Fast HLE direct-RDRAM native x86_64 dynarec.
pub struct FastmemJit {
    heap: DualCodeHeap,
    /// Per-`(wide_addr, fr)` block caches so games toggling `Status.FR` or `KX/UX` per thread never thrash the JIT cache.
    modes: [Option<Box<ModeCache>>; 4],
    trampoline: FastTrampolineFn,
    limit_trampoline: *const u8,
    mem_slow_trampoline: *const u8,
    exit_trampoline: *const u8,
    asm: Asm,
    ctx: Box<FastCtx>,
    rdram_size: u32,
    data_map: DataMap,
    active_mode: u8,
    active_mode_idx: usize,
    dcache_flushed: bool,
    /// Bitmap of 4 KiB RDRAM pages that had compiled code and were written by CPU JIT stores since
    /// the last `Index_Invalidate_I` (`osInvalICache` >=16 KiB overlay flush) or run boundary.
    written_code_pages: [u64; 32],
    /// Fast guard so `run()` and `follow_tlb()` skip scanning `written_code_pages` when empty.
    written_code_pages_any: bool,
    round: Round,
    /// What [`Bus::fastmem_rdp_changes`] was when `ctx.rdp_spares` began.
    rdp_changes: u64,
    counts: FastCounts,
    /// Whether loops that wait are passed ([`Vr4300::pass_waits`]).
    passes_waits: bool,
    /// Counter-factor scaling for compiled block cycle counts (`2` = default calibrated timing).
    count_per_op: u32,
    /// When true, exits after every single basic block and compares all registers & memory against LLE interpreter.
    lockstep: bool,
    /// First lockstep divergence observed, if any.
    lockstep_error: Option<String>,
    /// Number of basic blocks verified cleanly in lockstep mode.
    lockstep_checked_blocks: u64,
    /// Pre-block shadow copy of RDRAM used by lockstep replay.
    lockstep_shadow_rdram: Vec<u8>,
    /// Whether `lockstep_shadow_rdram` needs a full sync from RDRAM before the next checked block.
    lockstep_shadow_dirty: bool,
    /// Bus (MMIO/ROM) reads and writes observed during the currently checked block.
    lockstep_bus_log: Vec<HleBusEvent>,
    /// Block metadata `(words, ends_with_branch)` keyed by compiled code pointer address (lockstep only).
    lockstep_blocks: HashMap<usize, (Vec<u32>, bool)>,
}

impl std::fmt::Debug for FastmemJit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastmemJit").field("counts", &self.counts()).finish_non_exhaustive()
    }
}

impl FastmemJit {
    /// Creates a new fast HLE direct-RDRAM dynarec.
    ///
    /// # Errors
    /// Returns [`Error`] if executable code memory or the flat PC table cannot be mapped.
    pub fn new() -> Result<Self, Error> {
        let mut heap = DualCodeHeap::new(FAST_HEAP_BYTES).ok_or(Error::NoMemory)?;
        let default_mode = ModeCache::new().ok_or(Error::NoMemory)?;
        let default_pc_table_ptr = default_mode.pc_table.ptr;
        let data_map = DataMap::new().ok_or(Error::NoMemory)?;
        let mut asm = Asm::new();
        let l = layout();

        let load_pinned = |a: &mut Asm, l: &Layout| {
            for (gpr, reg) in PINNED_GPRS {
                a.mov64_rm(reg, CPU, (l.general + 8 * gpr) as i32);
            }
        };
        let flush_pinned = |a: &mut Asm, l: &Layout| {
            for (gpr, reg) in PINNED_GPRS {
                a.mov64_mr(CPU, (l.general + 8 * gpr) as i32, reg);
            }
        };

        // 1. Entry trampoline: rdi = entry, rsi = cpu, rdx = ctx
        asm.push(Reg::Rbx);
        asm.push(Reg::Rbp);
        asm.push(Reg::R12);
        asm.push(Reg::R13);
        asm.push(Reg::R14);
        asm.push(Reg::R15);
        // Entry rsp % 16 == 8; 6 pushes -> % 16 == 8; sub 32 -> % 16 == 8; `call rdi` pushes 8 -> % 16 == 0!
        asm.sub64_ri(Reg::Rsp, 32);
        asm.mov64_mr(Reg::Rsp, 0, Reg::Rdx); // -> [rsp + 8] = STK_CTX inside blocks!

        asm.mov64_rr(CPU, Reg::Rsi);
        asm.mov64_rr(CTX, Reg::Rdx);
        asm.mov64_rm(RDRAM, CTX, std::mem::offset_of!(FastCtx, rdram_ptr) as i32);
        asm.mov64_rm(NOW, CPU, l.now as i32);
        asm.mov64_rm(LIMIT, CTX, CTX_LIMIT);
        load_pinned(&mut asm, &l);

        asm.call_r(Reg::Rdi);

        // Flush NOW and pinned GPRs on every exit back to Rust!
        asm.mov64_mr(CPU, l.now as i32, NOW);
        flush_pinned(&mut asm, &l);

        asm.add64_ri(Reg::Rsp, 32);
        asm.pop(Reg::R15);
        asm.pop(Reg::R14);
        asm.pop(Reg::R13);
        asm.pop(Reg::R12);
        asm.pop(Reg::Rbp);
        asm.pop(Reg::Rbx);
        asm.ret();

        let ptr = heap.push_trampoline(asm.finish()).ok_or(Error::Full)?;
        // SAFETY: `ptr` points to the valid SysV x86_64 trampoline emitted above.
        let trampoline: FastTrampolineFn = unsafe { std::mem::transmute(ptr) };

        // 2. Shared `exit_trampoline`: jumped to (`jmp`) for any exit!
        //    Args: edi = exit_kind, rsi = next_pc.
        asm.clear();
        asm.mov64_rm(CTX, Reg::Rsp, STK_CTX);
        asm.mov64_rm(Reg::Rdx, CTX, CTX_EXIT);
        asm.mov32_mr(Reg::Rdx, 0, Reg::Rdi);
        asm.mov64_mr(Reg::Rdx, 8, Reg::Rsi);
        asm.ret();
        let exit_trampoline = heap.push_trampoline(asm.finish()).ok_or(Error::Full)?;

        // 3. Shared `limit_trampoline`: jumped to (`jmp`) when `NOW >= LIMIT`!
        //    Args: rdi = pc.
        asm.clear();
        asm.mov64_mr(CPU, l.now as i32, NOW);
        flush_pinned(&mut asm, &l);
        // Save pc in rcx -> call helper_hle_limit(jit_ptr, cpu, bus, pc)
        asm.mov64_rr(Reg::Rcx, Reg::Rdi);
        asm.mov64_rm(CTX, Reg::Rsp, STK_CTX);
        asm.mov64_rm(Reg::Rdi, CTX, CTX_JIT_PTR);
        asm.mov64_rr(Reg::Rsi, CPU);
        asm.mov64_rm(Reg::Rdx, CTX, CTX_BUS);
        asm.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
        asm.call_rm64(Reg::Rax, HLP_LIMIT);

        // Always reload pinned GPRs + NOW + CTX + LIMIT!
        load_pinned(&mut asm, &l);
        asm.mov64_rm(NOW, CPU, l.now as i32);
        asm.mov64_rm(CTX, Reg::Rsp, STK_CTX);
        asm.mov64_rm(LIMIT, CTX, CTX_LIMIT);

        let l_stop = asm.label();
        asm.test32_ri(Reg::Rax, 1);
        asm.jcc(Cc::E, l_stop);

        // Resume straight into `pc_table[cpu.pipe.pc]`!
        asm.mov64_rm(Reg::Rsi, CPU, l.pipe_pc as i32);
        asm.mov32_rr(Reg::Rcx, Reg::Rsi);
        asm.and32_ri(Reg::Rcx, 0xDFFF_FFFC_u32 as i32);
        asm.xor32_ri(Reg::Rcx, 0x8000_0000_u32 as i32);
        asm.cmp64_rm(Reg::Rcx, CTX, CTX_RDRAM_SIZE);
        let l_miss = asm.label();
        let l_mapped = asm.label();
        asm.jcc(Cc::AE, l_mapped);
        asm.mov64_rm(Reg::Rdx, CTX, CTX_PC_TABLE);
        asm.mov64_rm_idx(Reg::Rax, Reg::Rdx, Reg::Rcx, 2, 0);
        asm.test64_rr(Reg::Rax, Reg::Rax);
        asm.jcc(Cc::E, l_miss);
        asm.jmp_r(Reg::Rax);

        asm.bind(l_mapped);
        emit_mapped_lookup(&mut asm, Reg::Rsi, l_miss);

        asm.bind(l_miss);
        asm.mov64_rm(Reg::Rdx, CTX, CTX_EXIT);
        asm.mov32_mi(Reg::Rdx, 0, EXIT_MISS_PC);
        asm.mov64_mr(Reg::Rdx, 8, Reg::Rsi);
        asm.ret();

        asm.bind(l_stop);
        let l_reenter = asm.label();
        asm.mov64_rm(Reg::Rdx, CTX, CTX_EXIT);
        asm.test32_ri(Reg::Rax, 2);
        asm.jcc(Cc::NE, l_reenter);
        asm.mov32_mi(Reg::Rdx, 0, EXIT_LIMIT);
        asm.mov64_rm(Reg::Rsi, CPU, l.pipe_pc as i32);
        asm.mov64_mr(Reg::Rdx, 8, Reg::Rsi);
        asm.ret();
        asm.bind(l_reenter);
        asm.mov32_mi(Reg::Rdx, 0, EXIT_REENTER);
        asm.mov64_mi32(Reg::Rdx, 8, 0);
        asm.ret();
        let limit_trampoline = heap.push_trampoline(asm.finish()).ok_or(Error::Full)?;

        // 4. Shared `mem_slow_trampoline`: called via `call` from a block's cold mem-miss stub!
        //    Args: ecx = word, r8 = addr, r9 = pc, eax = is_delay_slot (0 or 1).
        //    Returns: eax = status (0=ok, 1=mmio_sync, 2=need_attend, 3=exception_exit).
        //    Always reloads pinned GPRs, CTX, and LIMIT!
        asm.clear();
        // `call` pushed 8 bytes -> rsp % 16 == 8.
        // We need 2 stack args for SysV 8-arg call (`target_pc`, `is_delay_slot`):
        // Push 24 bytes (16 bytes for args + 8 bytes alignment) -> total shift = +32 -> rsp % 16 == 0!
        // Caller's STK_CTX is at [rsp + STK_CTX + 32], STK_TARGET_PC is at [rsp + STK_TARGET_PC + 32].
        asm.sub64_ri(Reg::Rsp, 24);
        asm.mov64_mr(CPU, l.now as i32, NOW);
        flush_pinned(&mut asm, &l);

        // Set up 8 SysV args:
        // rdi=jit_ptr, rsi=cpu, rdx=bus, ecx=word (already in ecx!), r8=addr (already!), r9=pc (already!)
        // [rsp + 0] = target_pc, [rsp + 8] = is_delay_slot
        asm.mov64_rm(Reg::Rdi, Reg::Rsp, STK_TARGET_PC + 32);
        asm.mov64_mr(Reg::Rsp, 0, Reg::Rdi);
        asm.mov64_mr(Reg::Rsp, 8, Reg::Rax);

        asm.mov64_rm(CTX, Reg::Rsp, STK_CTX + 32);
        asm.mov64_rm(Reg::Rdi, CTX, CTX_JIT_PTR);
        asm.mov64_rr(Reg::Rsi, CPU);
        asm.mov64_rm(Reg::Rdx, CTX, CTX_BUS);
        asm.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
        asm.call_rm64(Reg::Rax, HLP_MEM_SLOW);

        load_pinned(&mut asm, &l);
        asm.mov64_rm(NOW, CPU, l.now as i32);
        asm.mov64_rm(CTX, Reg::Rsp, STK_CTX + 32);
        asm.mov64_rm(LIMIT, CTX, CTX_LIMIT);
        asm.add64_ri(Reg::Rsp, 24);
        asm.ret();
        let mem_slow_trampoline = heap.push_trampoline(asm.finish()).ok_or(Error::Full)?;

        let ctx = Box::new(FastCtx {
            limit: 0,
            pc_table: default_pc_table_ptr,
            rdram_size: 0,
            bus: std::ptr::null_mut(),
            helpers: std::ptr::null(),
            exit: std::ptr::null_mut(),
            until: u64::MAX,
            expected_mode: 0,
            jit_ptr: std::ptr::null_mut(),
            rdram_ptr: std::ptr::null_mut(),
            rdp_write_mask: 0,
            rdp_spares: [0; 32],
            effects: 0,
            dirty_pages: [0; 32],
            code_pages: [0; 32],
            read_map: data_map.read.ptr,
            write_map: data_map.write.ptr,
            code_map: default_mode.code_map.pages.ptr,
            device_reads: 0,
            passed: 0,
        });

        Ok(Self {
            heap,
            modes: [Some(Box::new(default_mode)), None, None, None],
            trampoline,
            limit_trampoline,
            mem_slow_trampoline,
            exit_trampoline,
            asm,
            ctx,
            rdram_size: 0,
            data_map,
            active_mode: u8::MAX,
            active_mode_idx: 0,
            dcache_flushed: false,
            written_code_pages: [0; 32],
            written_code_pages_any: false,
            round: Round {
                pc: 0,
                values: None,
                at: (0, 0),
                effects: 0,
                written: [0; 32],
                pages: Vec::new(),
                seen: 0,
            },
            rdp_changes: 0,
            counts: FastCounts::default(),
            passes_waits: true,
            count_per_op: 2,
            lockstep: false,
            lockstep_error: None,
            lockstep_checked_blocks: 0,
            lockstep_shadow_rdram: Vec::new(),
            lockstep_shadow_dirty: true,
            lockstep_bus_log: Vec::new(),
            lockstep_blocks: HashMap::new(),
        })
    }

    /// Creates a fast HLE dynarec in block-by-block lockstep mode, comparing every compiled block's registers,
    /// exceptions, bus writes, and RDRAM writes against the LLE VR4300 interpreter.
    ///
    /// # Errors
    /// Returns [`Error`] if executable code memory or the flat PC table cannot be mapped.
    pub fn new_lockstep() -> Result<Self, Error> {
        let mut jit = Self::new()?;
        jit.lockstep = true;
        Ok(jit)
    }

    /// First lockstep divergence reported, if any.
    #[must_use]
    pub fn lockstep_error(&self) -> Option<&str> {
        self.lockstep_error.as_deref()
    }

    /// Number of compiled basic blocks verified cleanly in lockstep mode.
    #[must_use]
    pub const fn lockstep_checked_blocks(&self) -> u64 {
        self.lockstep_checked_blocks
    }

    /// Clears all compiled code mappings (e.g. after loading a savestate or mode change).
    pub fn forget(&mut self) {
        self.clear_all_blocks();
        self.data_map.forget_all();
        self.ctx.rdram_ptr = std::ptr::null_mut();
        self.rdram_size = 0;
        self.dcache_flushed = false;
        self.active_mode = u8::MAX;
    }

    /// Sets the counter-factor scaling for compiled block cycle counts (`2` = default calibrated
    /// timing, `1` = faster CPU, `3`/`4` = slower CPU). Clears compiled blocks when changed.
    pub fn set_count_per_op(&mut self, factor: u32) {
        let cpo = factor.clamp(1, 8);
        if self.count_per_op != cpo {
            self.count_per_op = cpo;
            self.clear_all_blocks();
        }
    }

    fn clear_all_blocks(&mut self) {
        self.lockstep_blocks.clear();
        for mc in self.modes.iter_mut().flatten() {
            for page in 0..2048 {
                if self.ctx.code_pages[page >> 6] & (1u64 << (page & 63)) != 0 {
                    for meta in std::mem::take(&mut mc.page_pcs[page]) {
                        mc.unlink(meta);
                    }
                }
            }
            mc.code_map.forget_pages();
            mc.code_map.kept.clear();
        }
        self.ctx.code_pages = [0; 32];
        self.written_code_pages = [0; 32];
        self.written_code_pages_any = false;
    }

    /// Snapshot of diagnostic counters.
    #[must_use]
    pub fn counts(&self) -> FastCounts {
        let passed = self.ctx.passed;
        FastCounts {
            code_bytes: self.heap.hot_used() as u64,
            compiled_instructions: self.counts.compiled_instructions - passed,
            passed_instructions: passed,
            ..self.counts
        }
    }

    /// Invalidates ONLY compiled blocks in 4 KiB RDRAM `page` whose words in RDRAM actually changed!
    fn invalidate_page(&mut self, page: usize) {
        if page >= 2048 || self.ctx.rdram_ptr.is_null() {
            return;
        }
        let bit = 1u64 << (page & 63);
        if self.ctx.code_pages[page >> 6] & bit == 0 {
            return;
        }
        // SAFETY: `self.ctx.rdram_ptr` is valid for `self.rdram_size` bytes.
        let rdram =
            unsafe { std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize) };
        let mut invalidated_any = false;
        let mut still_has_code = false;
        for mc in self.modes.iter_mut().flatten() {
            let mut kept = std::mem::take(&mut mc.page_pcs[page]);
            kept.retain(|&meta| {
                let same =
                    hash_rdram_words(rdram, meta.phys, usize::from(meta.len_words)) == meta.hash;
                if !same {
                    invalidated_any = true;
                    mc.unlink(meta);
                }
                same
            });
            mc.page_pcs[page] = kept;
            if !mc.page_pcs[page].is_empty() {
                still_has_code = true;
            }
        }
        if invalidated_any {
            self.counts.page_invalidations += 1;
        }
        if !still_has_code {
            self.ctx.code_pages[page >> 6] &= !bit;
        }
        self.written_code_pages[page >> 6] &= !bit;
    }

    /// Hash-verifies and invalidates any compiled code pages written by CPU stores since the last
    /// check (e.g. `osInvalICache` overlays or CPU-decompressed overlays whose old lines would be
    /// naturally evicted from the VR4300's 16 KiB I-cache).
    fn invalidate_written_code_pages(&mut self) {
        self.written_code_pages_any = false;
        for chunk_idx in 0..32 {
            let mut bits = (self.written_code_pages[chunk_idx] | self.ctx.dirty_pages[chunk_idx])
                & self.ctx.code_pages[chunk_idx];
            self.written_code_pages[chunk_idx] = 0;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.invalidate_page(chunk_idx * 64 + b);
            }
        }
    }

    /// Drops what was remembered of the TLB, if the processor has dropped its own translations since: an entry of the TLB was written, or the
    /// address space or the size of addresses is another one.
    #[inline]
    fn follow_tlb(&mut self, cpu: &Vr4300) {
        let epoch = cpu.hle_translations();
        if self.data_map.epoch != epoch {
            self.data_map.epoch = epoch;
            self.data_map.forget_mapped();
            self.counts.tlb_changes += 1;
            if self.written_code_pages_any {
                self.invalidate_written_code_pages();
            }
        }
        if let Some(mc) = self.modes[self.active_mode_idx].as_mut()
            && mc.code_map.epoch != epoch
        {
            mc.code_map.epoch = epoch;
            mc.code_map.forget_pages();
        }
    }

    /// Compiled code knows what the RDP will still write to.
    #[inline]
    fn see_rdp<B: Bus>(&mut self, bus: &B) {
        self.ctx.rdp_write_mask = bus.fastmem_rdp_write_mask();
        let changes = bus.fastmem_rdp_changes();
        if self.rdp_changes != changes {
            self.rdp_changes = changes;
            self.ctx.rdp_spares = [0; 32];
        }
    }

    /// The bus learns which pages the processor wrote. **Code in them is noted too,** for the next CACHE instruction that drops it.
    #[inline]
    fn commit_dirty<B: Bus>(&mut self, bus: &mut B) {
        let mut any = false;
        for i in 0..32 {
            let d = self.ctx.dirty_pages[i];
            self.round.written[i] |= d;
            if d != 0 {
                any = true;
                let code_hit = d & self.ctx.code_pages[i];
                if code_hit != 0 {
                    self.written_code_pages[i] |= code_hit;
                    self.written_code_pages_any = true;
                }
            }
        }
        if any {
            bus.fastmem_commit_dirty(&mut self.ctx.dirty_pages);
        }
    }

    #[inline]
    fn sync_dma_dirty<B: Bus>(&mut self, bus: &mut B) -> [u64; 32] {
        let Some(dirty) = bus.fastmem_take_dma_dirty() else {
            return [0; 32];
        };
        if self.lockstep && dirty.iter().any(|&w| w != 0) {
            self.lockstep_shadow_dirty = true;
        }
        for (chunk_idx, bits_ref) in dirty.into_iter().enumerate() {
            let mut bits = bits_ref & self.ctx.code_pages[chunk_idx];
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.invalidate_page(chunk_idx * 64 + b);
            }
        }
        dirty
    }

    /// Runs `cpu` until `until` or `bus.stop_at()` using the fast HLE direct-RDRAM dynarec.
    pub fn run<B: Bus>(&mut self, cpu: &mut Vr4300, bus: &mut B, until: u64) {
        self.counts.runs += 1;

        // Acquire direct RDRAM pointer once RDRAM chips are initialized (`straight && plain`).
        if self.ctx.rdram_ptr.is_null() {
            let Some((ptr, size)) = bus.fastmem_rdram() else {
                // Still in early boot before RDRAM chips are configured: run exact interpreter.
                cpu.run(bus, until);
                return;
            };
            self.ctx.rdram_ptr = ptr;
            self.ctx.rdram_size = u64::from(size);
            self.rdram_size = size;
            self.dcache_flushed = false;
        }

        if !self.dcache_flushed {
            cpu.flush_and_clear_dcache(bus);
            self.dcache_flushed = true;
            self.lockstep_shadow_dirty = true;
        }
        self.ctx.effects += 1;
        // The pins and the stop can be others since the last run.
        cpu.hle_lower_limit(0);
        if self.passes_waits != cpu.hle_passes_waits() {
            self.passes_waits = !self.passes_waits;
            self.clear_all_blocks();
        }

        if self.lockstep {
            bus.fastmem_prepare_rdp();
        }
        self.sync_dma_dirty(bus);
        if self.written_code_pages_any {
            self.invalidate_written_code_pages();
        }

        if self.lockstep {
            if self.lockstep_error.is_some() {
                return;
            }
            if self.lockstep_shadow_rdram.len() != self.rdram_size as usize {
                self.lockstep_shadow_dirty = true;
            }
        }

        let helpers = FastHelpers {
            hle_limit: helper_hle_limit::<B>,
            hle_mem_slow: helper_hle_mem_slow::<B>,
            float_op: helper_float_op,
            mult_div: helper_mult_div,
            smc_inval: helper_smc_inval,
            icache_inval: helper_icache_inval,
            system: helper_system,
            limit_trampoline: self.limit_trampoline,
            mem_slow_trampoline: self.mem_slow_trampoline,
            exit_trampoline: self.exit_trampoline,
        };

        loop {
            if !cpu.hle_can_enter() || cpu.hle_code_phys(cpu.pc(), self.rdram_size).is_none() {
                self.commit_dirty(bus);
                let (keep, dirty_dc) = cpu.hle_step_interp(bus, until);
                if !keep {
                    return;
                }
                if dirty_dc {
                    self.dcache_flushed = false;
                }
                self.sync_dma_dirty(bus);
                self.counts.interp_steps += 1;
                self.ctx.effects += 1;
                continue;
            }

            if !self.dcache_flushed {
                cpu.flush_and_clear_dcache(bus);
                self.dcache_flushed = true;
                self.lockstep_shadow_dirty = true;
                self.sync_dma_dirty(bus);
            }

            // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus` for this call.
            let rdram_slice =
                unsafe { std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize) };
            let pc = cpu.pc();
            if cpu.now() >= cpu.limit() {
                self.commit_dirty(bus);
                if !cpu.hle_attend(bus, until, pc, cpu.now(), rdram_slice) {
                    return;
                }
                if self.lockstep {
                    bus.fastmem_prepare_rdp();
                }
                self.sync_dma_dirty(bus);
                if !cpu.hle_can_enter() {
                    continue;
                }
            }

            let pc = cpu.pc();
            let mode = cpu.hle_mode();
            let mode_idx = mode_index(mode);
            if self.active_mode != mode {
                if self.modes[mode_idx].is_none() {
                    if let Some(mc) = ModeCache::new() {
                        self.modes[mode_idx] = Some(Box::new(mc));
                    } else {
                        self.commit_dirty(bus);
                        let (keep, dirty_dc) = cpu.hle_step_interp(bus, until);
                        if !keep {
                            return;
                        }
                        if dirty_dc {
                            self.dcache_flushed = false;
                        }
                        self.sync_dma_dirty(bus);
                        self.counts.interp_steps += 1;
                        self.ctx.effects += 1;
                        continue;
                    }
                }
                self.active_mode = mode;
                self.active_mode_idx = mode_idx;
                if let Some(mc) = self.modes[mode_idx].as_ref() {
                    self.ctx.pc_table = mc.pc_table.ptr;
                    self.ctx.code_map = mc.code_map.pages.ptr;
                }
            }

            let Some(phys) = cpu.hle_code_phys(pc, self.rdram_size) else {
                continue;
            };

            self.follow_tlb(cpu);
            // `None` is an address with 64 bits, which is left to the interpreter.
            let place = match virtual_page(pc) {
                Some(page) if is_mapped(page) => Some(Some(page as u32)),
                Some(_) => Some(None),
                None => None,
            };
            let existing = match (place, self.modes[self.active_mode_idx].as_mut()) {
                (Some(Some(page)), Some(mc)) => {
                    let code = mc.code_map.enter(page as usize, phys);
                    (!code.is_null()).then_some(code)
                }
                (Some(None), Some(mc)) => mc.pc_table.get(phys),
                _ => None,
            };
            let code = if let Some(c) = existing {
                c
            } else if let Some(c) = place.and_then(|page| self.compile_block(pc, phys, mode, page))
            {
                c
            } else {
                // Non-compiled instruction at `pc` (COP0, TLB, ERET, SYSCALL, CTC1, etc.): step 1 insn in interpreter.
                self.commit_dirty(bus);
                let (keep, dirty_dc) = cpu.hle_step_interp(bus, until);
                if !keep {
                    return;
                }
                if dirty_dc {
                    self.dcache_flushed = false;
                }
                self.sync_dma_dirty(bus);
                self.counts.interp_steps += 1;
                self.ctx.effects += 1;
                continue;
            };

            let mut exit = FastExit::default();
            self.ctx.limit = cpu.limit();
            self.ctx.bus = (bus as *mut B).cast::<c_void>();
            self.ctx.helpers = &helpers;
            self.ctx.exit = &mut exit;
            self.ctx.until = until;
            self.ctx.expected_mode = u64::from(mode);
            self.ctx.jit_ptr = (self as *mut Self).cast::<c_void>();
            self.see_rdp(bus);

            let lockstep_before = if self.lockstep {
                self.commit_dirty(bus);
                bus.fastmem_prepare_rdp();
                self.sync_dma_dirty(bus);
                self.lockstep_bus_log.clear();
                if self.lockstep_shadow_dirty {
                    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus`.
                    let rdram = unsafe {
                        std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize)
                    };
                    if self.lockstep_shadow_rdram.len() != rdram.len() {
                        self.lockstep_shadow_rdram = rdram.to_vec();
                    } else {
                        self.lockstep_shadow_rdram.copy_from_slice(rdram);
                    }
                    self.lockstep_shadow_dirty = false;
                }
                Some(cpu.clone())
            } else {
                None
            };

            let before_insns = cpu.instructions();
            self.counts.entries += 1;
            let ctx_ptr: *mut FastCtx = &mut *self.ctx;
            // SAFETY: `code` is valid x86_64 code in `self.heap`, and `cpu`/`ctx_ptr` live for the call.
            unsafe {
                (self.trampoline)(code, cpu as *mut Vr4300, ctx_ptr);
            }
            let ran_insns = cpu.instructions().saturating_sub(before_insns);
            self.counts.compiled_instructions += ran_insns;

            if let Some(mut before_cpu) = lockstep_before {
                let mid_block_dma = self.sync_dma_dirty(bus);
                let is_exception = exit.kind == EXIT_REENTER && exit.next_pc == 0;
                let mid_block_stop =
                    exit.kind == EXIT_INTERP || (exit.kind == EXIT_REENTER && exit.next_pc != 0);
                if exit.kind != EXIT_LIMIT
                    && (ran_insns > 0 || is_exception)
                    && let Some((b_words, b_branch)) =
                        self.lockstep_blocks.get(&(code as usize)).cloned()
                {
                    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus`.
                    let actual_rdram = unsafe {
                        std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize)
                    };
                    if let Err(why) = Vr4300::hle_lockstep_compare(
                        &mut before_cpu,
                        cpu,
                        exit.next_pc,
                        pc,
                        &b_words,
                        b_branch,
                        mid_block_stop,
                        is_exception,
                        &mut self.lockstep_shadow_rdram,
                        actual_rdram,
                        &self.ctx.dirty_pages,
                        &mid_block_dma,
                        &self.lockstep_bus_log,
                    ) {
                        self.lockstep_error = Some(why);
                        self.commit_dirty(bus);
                        return;
                    }
                    self.lockstep_checked_blocks += 1;
                    // `hle_lockstep_compare` already synced `mid_block_dma` pages into `lockstep_shadow_rdram`.
                    self.lockstep_shadow_dirty = false;
                    // Keep shadow RDRAM coherent for any pages written by JIT or MMIO DMA.
                    if self.lockstep_bus_log.iter().any(|ev| ev.write) {
                        self.lockstep_shadow_rdram.copy_from_slice(actual_rdram);
                    } else {
                        for chunk in 0..32 {
                            let mut bits = self.ctx.dirty_pages[chunk];
                            while bits != 0 {
                                let b = bits.trailing_zeros() as usize;
                                bits &= bits - 1;
                                let start = (chunk * 64 + b) * 4096;
                                let end = (start + 4096).min(actual_rdram.len());
                                if start < end {
                                    self.lockstep_shadow_rdram[start..end]
                                        .copy_from_slice(&actual_rdram[start..end]);
                                }
                            }
                        }
                    }
                }
            }

            // Sync `pipe.pc` to `exit.next_pc` unless exception handler already set it.
            match exit.kind {
                EXIT_LIMIT => {
                    if self.lockstep {
                        self.lockstep_shadow_dirty = true;
                    }
                    self.commit_dirty(bus);
                    return;
                }
                EXIT_MISS_PC => {
                    // Target PC wasn't compiled yet; update cpu.pipe.pc so next loop iteration compiles it!
                    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus`.
                    let rdram_slice = unsafe {
                        std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize)
                    };
                    let _ = cpu.hle_attend(bus, until, exit.next_pc, cpu.now(), rdram_slice);
                    self.sync_dma_dirty(bus);
                    if cpu.now() >= bus.stop_at().min(until) {
                        self.commit_dirty(bus);
                        return;
                    }
                }
                EXIT_INTERP => {
                    // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus`.
                    let rdram_slice = unsafe {
                        std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize)
                    };
                    if !cpu.hle_attend(bus, until, exit.next_pc, cpu.now(), rdram_slice) {
                        self.commit_dirty(bus);
                        return;
                    }
                    self.commit_dirty(bus);
                    let (keep, dirty_dc) = cpu.hle_step_interp(bus, until);
                    if !keep {
                        return;
                    }
                    if dirty_dc {
                        self.dcache_flushed = false;
                    }
                    self.sync_dma_dirty(bus);
                    self.counts.interp_steps += 1;
                    self.ctx.effects += 1;
                    self.lockstep_shadow_dirty = true;
                }
                EXIT_REENTER => {
                    self.sync_dma_dirty(bus);
                    self.lockstep_shadow_dirty = true;
                    if exit.next_pc != 0 {
                        // SAFETY: `rdram_ptr` points to contiguous RDRAM of length `rdram_size` owned by `bus`.
                        let rdram_slice = unsafe {
                            std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize)
                        };
                        if !cpu.hle_attend(bus, until, exit.next_pc, cpu.now(), rdram_slice) {
                            self.commit_dirty(bus);
                            return;
                        }
                    }
                }
                _ => {
                    self.commit_dirty(bus);
                    return;
                }
            }
        }
    }

    /// Plans and compiles one fastmem basic block starting at `(start_pc, start_phys, mode)`.
    fn compile_block(
        &mut self,
        start_pc: u64,
        start_phys: u32,
        mode: u8,
        page: Option<u32>,
    ) -> Option<*const u8> {
        // SAFETY: `self.ctx.rdram_ptr` is valid for `self.rdram_size` bytes.
        let rdram =
            unsafe { std::slice::from_raw_parts(self.ctx.rdram_ptr, self.rdram_size as usize) };
        let read_be32 = |p: u32| -> Option<u32> {
            let i = p as usize;
            if i + 4 <= rdram.len() {
                Some(u32::from_be_bytes([rdram[i], rdram[i + 1], rdram[i + 2], rdram[i + 3]]))
            } else {
                None
            }
        };

        let start_page = start_phys >> 12;
        let mut words = Vec::with_capacity(MAX_FAST_INSNS);
        let mut ends_with_branch = false;
        let mut ends_with_system = false;

        for k in 0..MAX_FAST_INSNS {
            let p = start_phys.wrapping_add((k as u32) * 4);
            if k > 0 && (p >> 12) != start_page {
                break;
            }
            let word = read_be32(p)?;
            let kind = match classify_fast(word) {
                // What changes the TLB or the address space can take away the page that the block is in.
                FastOp::System if page.is_some() && !is_status(word) => FastOp::Interp,
                // The interpreter counts cycles in another way.
                FastOp::ReadSystem if self.lockstep && Instruction(word).rd() == COUNT => {
                    FastOp::Interp
                }
                kind => kind,
            };
            match kind {
                FastOp::System => {
                    words.push(word);
                    ends_with_system = true;
                    break;
                }
                FastOp::Interp => {
                    if k == 0 {
                        return None;
                    }
                    break;
                }
                FastOp::Branch => {
                    // Need delay slot too!
                    let dp = p.wrapping_add(4);
                    // The next page of code that the TLB maps can be anywhere, and change on its own.
                    if page.is_some() && dp >> 12 != start_page {
                        if k == 0 {
                            return None;
                        }
                        break;
                    }
                    let delay_word = read_be32(dp)?;
                    if matches!(
                        classify_fast(delay_word),
                        FastOp::Interp | FastOp::Branch | FastOp::System | FastOp::ReadSystem
                    ) {
                        if k == 0 {
                            return None;
                        }
                        break;
                    }
                    words.push(word);
                    words.push(delay_word);
                    ends_with_branch = true;
                    break;
                }
                _ => {
                    words.push(word);
                }
            }
        }

        if words.is_empty() {
            return None;
        }

        let t0 = Instant::now();
        self.asm.clear();
        let mut compiler = FastCompiler {
            a: &mut self.asm,
            l: layout(),
            start_pc,
            wide_addr: mode & MODE_WIDE_ADDR != 0,
            fr: mode & MODE_FR != 0,
            rdram_size: self.rdram_size,
            page: page.map(|page| (page, start_phys & !0xFFF)),
            words: &words,
            ends_with_branch,
            ends_with_system,
            lockstep: self.lockstep,
            count_per_op: self.count_per_op,
            waits: self.passes_waits
                && !self.lockstep
                && ends_with_branch
                && static_target(
                    words[words.len() - 2],
                    start_pc.wrapping_add(words.len() as u64 * 4 - 8),
                ) == Some(start_pc)
                && is_wait(&words),
            cu1_checked: false,
            rax_holds_gpr: None,
            stubs: Vec::new(),
        };
        compiler.emit();
        let (code, links) = match self.heap.commit(&mut self.asm) {
            Some(pair) => pair,
            None => {
                // Code heap full: clear all blocks across all modes and re-commit into a fresh arena!
                self.clear_all_blocks();
                for mc in self.modes.iter_mut().flatten() {
                    mc.incoming_links.clear();
                }
                self.heap.reset_blocks();
                self.heap.commit(&mut self.asm)?
            }
        };
        self.counts.compile_nanos += t0.elapsed().as_nanos() as u64;
        self.counts.blocks_compiled += 1;

        // Register in flat PC table (KSEG0/KSEG1) or `kuseg_blocks` (TLB-mapped KUSEG) and mark code page(s)!
        let block_hash = hash_rdram_words(rdram, start_phys, words.len());
        let meta = CompiledBlockMeta {
            phys: start_phys,
            page,
            len_words: words.len() as u16,
            hash: block_hash,
        };
        if self.lockstep {
            self.lockstep_blocks.insert(code as usize, (words.clone(), ends_with_branch));
        }
        let mc = self.modes[self.active_mode_idx].as_mut()?;
        match page {
            Some(page) => {
                // The heap was full if its page is not there any more.
                mc.code_map.enter(page as usize, start_phys);
                mc.code_map.set(page, start_phys, code);
            }
            None => mc.pc_table.set(start_phys, code),
        }
        let last_phys = start_phys.wrapping_add(((words.len() - 1) as u32) * 4);
        let p0 = (start_phys >> 12) as usize;
        let p1 = (last_phys >> 12) as usize;
        for pg in p0..=p1.min(2047) {
            self.ctx.code_pages[pg >> 6] |= 1u64 << (pg & 63);
            if let Some(existing) =
                mc.page_pcs[pg].iter_mut().find(|m| m.phys == start_phys && m.page == page)
            {
                *existing = meta;
            } else {
                mc.page_pcs[pg].push(meta);
            }
        }

        // Patch any existing incoming direct links targeting this block!
        if let Some(in_list) = mc.incoming_links.get(&link_key(page, start_phys)) {
            for &(site, _) in in_list {
                // SAFETY: `site` and `code` live in our `DualCodeHeap`.
                unsafe {
                    patch_rel32(site, code);
                }
            }
        }

        // Link outgoing direct jumps from this new block!
        for link in links {
            let target_phys = link.target_key as u32;
            let target_page = (link.target_key >> 32).checked_sub(1).map(|p| p as u32);
            let target = match target_page {
                Some(tp) => mc.code_map.enter(tp as usize, target_phys),
                None => mc.pc_table.get(target_phys).unwrap_or(std::ptr::null()),
            };
            if !target.is_null() {
                // SAFETY: `link.patch_site` and `target` live in our `DualCodeHeap`.
                unsafe {
                    patch_rel32(link.patch_site, target);
                }
            }
            mc.incoming_links
                .entry(link.target_key)
                .or_default()
                .push((link.patch_site, link.miss_target));
        }

        Some(code)
    }
}

/// Jumps to the block at the 32-bit address in `target`, if [`CodeMap`] has it. It uses `rax`, `rcx` and `rdx`.
fn emit_mapped_lookup(a: &mut Asm, target: Reg, miss: Label) {
    a.mov32_rr(Reg::Rcx, target);
    a.shr32_imm(Reg::Rcx, 12);
    a.mov64_rm(Reg::Rdx, CTX, CTX_CODE_MAP);
    a.mov64_rm_idx(Reg::Rdx, Reg::Rdx, Reg::Rcx, 8, 0);
    a.test64_rr(Reg::Rdx, Reg::Rdx);
    a.jcc(Cc::E, miss);
    a.mov32_rr(Reg::Rcx, target);
    a.and32_ri(Reg::Rcx, 0xFFC);
    a.mov64_rm_idx(Reg::Rax, Reg::Rdx, Reg::Rcx, 2, 0);
    a.test64_rr(Reg::Rax, Reg::Rax);
    a.jcc(Cc::E, miss);
    a.jmp_r(Reg::Rax);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FastOp {
    Alu,
    Load(u8, bool),
    Store(u8),
    FloatLoad(u8),
    FloatStore(u8),
    PartMem,
    FloatOp,
    MultDiv,
    CacheOp,
    Branch,
    /// MFC0 of a register that [`FastCompiler::emit_read_system`] knows.
    ReadSystem,
    /// MTC0, ERET and the instructions of the TLB, which [`Vr4300::hle_system`] does. It ends a block.
    System,
    Interp,
}

/// Registers of CP0 (NEC's manual, table 1-2).
const COUNT: usize = 9;
const STATUS: usize = 12;
const CAUSE: usize = 13;
const EPC: usize = 14;

/// Whether an instruction that is [`FastOp::System`] is MTC0 to a register that has nothing to do with the TLB, or ERET.
const fn is_status(word: u32) -> bool {
    let i = Instruction(word);
    if i.rs() == 4 { matches!(i.rd(), COUNT | 11..=14) } else { i.function() == 0x18 }
}

#[inline]
const fn is_cp1_word(word: u32) -> bool {
    matches!(Instruction(word).opcode(), 0x11 | 0x31 | 0x35 | 0x39 | 0x3D)
}

#[inline]
const fn classify_fast(word: u32) -> FastOp {
    let i = Instruction(word);
    match i.opcode() {
        0x00 => match i.function() {
            0x00
            | 0x02
            | 0x03
            | 0x04
            | 0x06
            | 0x07
            | 0x0F
            | 0x10..=0x14
            | 0x16
            | 0x17
            | 0x20..=0x27
            | 0x2A..=0x2F
            | 0x38
            | 0x3A..=0x3C
            | 0x3E
            | 0x3F => FastOp::Alu,
            0x08 | 0x09 => FastOp::Branch,
            0x18..=0x1F => FastOp::MultDiv,
            _ => FastOp::Interp,
        },
        0x01 => match i.rt() {
            0x00..=0x03 | 0x10..=0x13 => FastOp::Branch,
            _ => FastOp::Interp,
        },
        0x02..=0x07 | 0x14..=0x17 => FastOp::Branch,
        0x08..=0x0F | 0x18 | 0x19 => FastOp::Alu,
        0x10 => match i.rs() {
            0 if matches!(i.rd(), COUNT | STATUS | CAUSE | EPC) => FastOp::ReadSystem,
            4 => FastOp::System,
            16.. if matches!(i.function(), 0x01 | 0x02 | 0x06 | 0x08 | 0x18) => FastOp::System,
            _ => FastOp::Interp,
        },
        0x11 => match i.rs() {
            0 | 1 | 2 | 4 | 5 => FastOp::Alu,
            8 => FastOp::Branch,
            16 | 17 | 20 | 21 => FastOp::FloatOp,
            _ => FastOp::Interp,
        },
        0x1A | 0x1B | 0x22 | 0x26 | 0x2A | 0x2C | 0x2D | 0x2E => FastOp::PartMem,
        0x20 => FastOp::Load(1, true),
        0x21 => FastOp::Load(2, true),
        0x23 => FastOp::Load(4, true),
        0x24 => FastOp::Load(1, false),
        0x25 => FastOp::Load(2, false),
        0x27 => FastOp::Load(4, false),
        0x37 => FastOp::Load(8, false),
        0x28 => FastOp::Store(1),
        0x29 => FastOp::Store(2),
        0x2B => FastOp::Store(4),
        0x3F => FastOp::Store(8),
        0x2F => {
            // `Index_Load_Tag_I` (0x04) / `Index_Load_Tag_D` (0x05) write `CP0 TagLo`; route to interpreter.
            if matches!(i.rt(), 0x04 | 0x05) { FastOp::Interp } else { FastOp::CacheOp }
        }
        0x31 => FastOp::FloatLoad(4),
        0x35 => FastOp::FloatLoad(8),
        0x39 => FastOp::FloatStore(4),
        0x3D => FastOp::FloatStore(8),
        _ => FastOp::Interp,
    }
}

#[inline]
const fn fp_half_offset(l: &Layout, reg: usize, fr: bool) -> i32 {
    if fr || (reg & 1) == 0 {
        (l.cop1_registers + 8 * reg) as i32
    } else {
        (l.cop1_registers + 8 * (reg & 30) + 4) as i32
    }
}

#[inline]
const fn fp_double_offset(l: &Layout, reg: usize, fr: bool) -> i32 {
    let idx = if fr { reg } else { reg & 30 };
    (l.cop1_registers + 8 * idx) as i32
}

#[allow(dead_code)]
enum FastStub {
    Limit {
        label: Label,
        pc: u64,
    },
    Exit {
        label: Label,
        kind: u32,
        next_pc: u64,
    },
    ExitAt {
        label: Label,
        kind: u32,
        k: usize,
        next_pc: u64,
    },
    ExitDynamic {
        label: Label,
        kind: u32,
    },
    MemSlow {
        label: Label,
        resume: Label,
        k: usize,
        word: u32,
        is_delay_slot: bool,
        reload_gpr: Option<usize>,
    },
    SmcInval {
        label: Label,
        k: usize,
        next_pc: u64,
    },
}

struct FastCompiler<'a> {
    a: &'a mut Asm,
    l: Layout,
    start_pc: u64,
    wide_addr: bool,
    fr: bool,
    rdram_size: u32,
    count_per_op: u32,
    /// The virtual page and the physical address of the page that the block is in, if the TLB maps it.
    page: Option<(u32, u32)>,
    words: &'a [u32],
    ends_with_branch: bool,
    ends_with_system: bool,
    lockstep: bool,
    /// Whether the block is a loop that waits ([`is_wait`]).
    waits: bool,
    cu1_checked: bool,
    rax_holds_gpr: Option<usize>,
    stubs: Vec<FastStub>,
}

impl FastCompiler<'_> {
    #[inline]
    fn gpr_off(&self, r: usize) -> i32 {
        (self.l.general + 8 * r) as i32
    }

    fn load_gpr(&mut self, dst: Reg, r: usize) {
        if r == 0 {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.xor32_rr(dst, dst);
        } else if let Some(preg) = pinned_reg(r) {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.mov64_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) {
            if dst != Reg::Rax {
                self.a.mov64_rr(dst, Reg::Rax);
            }
        } else {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.mov64_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn load_gpr32(&mut self, dst: Reg, r: usize) {
        if r == 0 {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.xor32_rr(dst, dst);
        } else if let Some(preg) = pinned_reg(r) {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.mov32_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) {
            self.a.mov32_rr(dst, Reg::Rax);
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
        } else {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.mov32_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn load_gpr_sxd(&mut self, dst: Reg, r: usize) {
        if r == 0 {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.xor32_rr(dst, dst);
        } else if let Some(preg) = pinned_reg(r) {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.movsxd(dst, preg);
        } else if self.rax_holds_gpr == Some(r) {
            self.a.movsxd(dst, Reg::Rax);
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
        } else {
            if dst == Reg::Rax {
                self.rax_holds_gpr = None;
            }
            self.a.movsxd_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn store_gpr(&mut self, r: usize, src: Reg) {
        if r == 0 {
            return;
        }
        if let Some(preg) = pinned_reg(r) {
            self.a.mov64_rr(preg, src);
        } else {
            self.a.mov64_mr(CPU, self.gpr_off(r), src);
            if src == Reg::Rax {
                self.rax_holds_gpr = Some(r);
            } else if self.rax_holds_gpr == Some(r) {
                self.rax_holds_gpr = None;
            }
        }
    }

    fn add32_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.add32_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.add32_rr(dst, Reg::Rax);
        } else {
            self.a.add32_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn sub32_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.sub32_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.sub32_rr(dst, Reg::Rax);
        } else {
            self.a.sub32_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn add64_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.add64_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.add64_rr(dst, Reg::Rax);
        } else {
            self.a.add64_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn sub64_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.sub64_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.sub64_rr(dst, Reg::Rax);
        } else {
            self.a.sub64_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn and64_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.and64_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.and64_rr(dst, Reg::Rax);
        } else {
            self.a.and64_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn or64_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.or64_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.or64_rr(dst, Reg::Rax);
        } else {
            self.a.or64_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn xor64_with_gpr(&mut self, dst: Reg, r: usize) {
        if let Some(preg) = pinned_reg(r) {
            self.a.xor64_rr(dst, preg);
        } else if self.rax_holds_gpr == Some(r) && dst != Reg::Rax {
            self.a.xor64_rr(dst, Reg::Rax);
        } else {
            self.a.xor64_rm(dst, CPU, self.gpr_off(r));
        }
    }

    fn emit(&mut self) {
        let n = self.words.len();
        let total_cycles = self.time(n);

        // 1. Entry cycle-limit check: 9 bytes (`cmp r14, r11; jae l_limit`)!
        let l_limit = self.a.label();
        self.stubs.push(FastStub::Limit { label: l_limit, pc: self.start_pc });
        self.a.cmp64_rr(NOW, LIMIT);
        self.a.jcc(Cc::AE, l_limit);
        if self.waits && self.words.iter().any(|&word| is_load(word)) {
            self.a.mov64_mi32(CTX, CTX_DEVICE_READS, 0);
        }

        // 2. Emit main body instructions!
        let main_end = if self.ends_with_branch {
            n - 2
        } else if self.ends_with_system {
            n - 1
        } else {
            n
        };
        for k in 0..main_end {
            self.emit_insn(k, false);
        }

        // 3. Emit block terminator + advance NOW & instructions ONCE!
        if self.ends_with_system {
            self.a.add64_ri(NOW, total_cycles);
            self.a.add64_mi(CPU, self.l.instructions as i32, n as i32);
            self.emit_system(self.words[n - 1], self.start_pc.wrapping_add((n as u64) * 4));
        } else if !self.ends_with_branch {
            self.a.add64_ri(NOW, total_cycles);
            self.a.add64_mi(CPU, self.l.instructions as i32, n as i32);
            let fall_pc = self.start_pc.wrapping_add((n as u64) * 4);
            self.emit_static_chain(fall_pc, self.direct_physical(fall_pc));
        } else {
            self.emit_branch_and_delay_slot(total_cycles, n as i32);
        }

        // 4. Emit cold stubs into the separate cold arena!
        self.emit_stubs();
    }

    /// The cycles of the block's first `n` instructions.
    fn time(&self, n: usize) -> i32 {
        let base: i32 = self.words[..n].iter().map(|&word| cycles(word)).sum();
        if self.count_per_op == 2 { base } else { (base * self.count_per_op as i32 + 1) / 2 }
    }

    /// The physical address of code in kseg0 or kseg1, or `u32::MAX`.
    fn direct_physical(&self, pc: u64) -> u32 {
        let offset = pc.wrapping_sub(KSEG0_BASE) & !0x2000_0000;
        if offset < u64::from(self.rdram_size) { offset as u32 } else { u32::MAX }
    }

    /// The instruction of CP0 that ends the block, after the time of the whole block, and where the program goes on.
    fn emit_system(&mut self, word: u32, next_pc: u64) {
        let i = Instruction(word);
        let (l_call, l_done) = (self.a.label(), self.a.label());
        let is_status = i.rs() == 4 && i.rd() == STATUS;
        if is_status {
            // The same as in `Vr4300::hle_system`, if no interrupt can come now.
            self.load_gpr(Reg::Rax, i.rt());
            self.a.mov32_rm(Reg::Rcx, CPU, self.l.cop0_status as i32);
            self.a.xor32_rr(Reg::Rcx, Reg::Rax);
            self.a.test32_ri(Reg::Rcx, !0xFF01);
            self.a.jcc(Cc::NE, l_call);
            self.a.mov32_rm(Reg::Rcx, CPU, self.l.cop0_cause as i32);
            self.a.or32_rm(Reg::Rcx, CPU, self.l.cop0_pins as i32);
            self.a.and32_rr(Reg::Rcx, Reg::Rax);
            self.a.test32_ri(Reg::Rcx, 0xFF00);
            self.a.jcc(Cc::NE, l_call);
            self.a.mov32_mr(CPU, self.l.cop0_status as i32, Reg::Rax);
            self.a.enter_cold();
            self.a.bind(l_call);
        }
        if i.rs() == 4
            && let Some(preg) = pinned_reg(i.rt())
        {
            self.a.mov64_mr(CPU, self.gpr_off(i.rt()), preg);
        }
        self.a.mov64_mr(CPU, self.l.now as i32, NOW);
        self.a.mov64_rm(Reg::Rdi, CTX, CTX_JIT_PTR);
        self.a.mov64_rr(Reg::Rsi, CPU);
        self.a.mov32_ri(Reg::Rdx, word);
        self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
        self.a.call_rm64(Reg::Rax, HLP_SYSTEM);
        self.a.mov64_rm(CTX, Reg::Rsp, STK_CTX);
        self.a.mov64_rm(LIMIT, CTX, CTX_LIMIT);
        if is_status {
            self.a.jmp(l_done);
            self.a.enter_hot();
        }
        self.a.bind(l_done);
        self.rax_holds_gpr = None;
        if i.rs() == 16 && i.function() == 0x18 {
            self.a.mov64_rr(Reg::Rdi, Reg::Rax);
            self.emit_dynamic_chain(Reg::Rdi);
        } else {
            self.emit_static_chain(next_pc, self.direct_physical(next_pc));
        }
    }

    /// MFC0 of Count, Status, Cause and EPC.
    fn emit_read_system(&mut self, k: usize, word: u32) {
        let i = Instruction(word);
        if i.rt() == 0 {
            return;
        }
        let dst = pinned_reg(i.rt()).unwrap_or(Reg::Rax);
        self.rax_holds_gpr = None;
        match i.rd() {
            COUNT => {
                self.a.add64_mi(CTX, CTX_EFFECTS, 1);
                self.a.lea64(dst, NOW, self.time(k));
                self.a.shr64_imm(dst, 1);
                self.a.add32_rm(dst, CPU, self.l.cop0_count_base as i32);
                self.a.movsxd(dst, dst);
            }
            CAUSE => {
                self.a.mov32_rm(dst, CPU, self.l.cop0_cause as i32);
                self.a.or32_rm(dst, CPU, self.l.cop0_pins as i32);
                self.a.movsxd(dst, dst);
            }
            STATUS => self.a.movsxd_rm(dst, CPU, self.l.cop0_status as i32),
            // The low half of its 64 bits
            EPC => self.a.movsxd_rm(dst, CPU, self.l.cop0_epc as i32),
            _ => unreachable!(),
        }
        self.store_gpr(i.rt(), dst);
    }

    /// **At the end of a round of a loop that waits,** passes the rounds that start before the limit: nothing changes what they load before that,
    /// as only this processor and the bus's events write to RDRAM, and a device is asked only if its answer stays the same
    /// ([`Bus::fastmem_is_steady`]). What is left is as if each round had been run. A round that loads and that the limit is in is run, as a
    /// device answers in the middle of it.
    fn emit_pass_rounds(&mut self, cycles: i32, instructions: i32) {
        let l_chain = self.a.label();
        let loads = self.words.iter().any(|&word| is_load(word));
        if loads {
            self.a.mov64_rm(Reg::Rax, CTX, CTX_DEVICE_READS);
            self.a.test64_rr(Reg::Rax, Reg::Rax);
            self.a.jcc(Cc::NE, l_chain);
        }
        self.a.mov64_rr(Reg::Rax, LIMIT);
        self.a.sub64_rr(Reg::Rax, NOW);
        self.a.jcc(Cc::BE, l_chain);
        if !loads {
            self.a.add64_ri(Reg::Rax, cycles - 1);
        }
        self.a.xor32_rr(Reg::Rdx, Reg::Rdx);
        self.a.mov32_ri(Reg::Rcx, cycles as u32);
        self.a.div64_r(Reg::Rcx);
        self.a.mov64_rr(Reg::R8, Reg::Rax);
        self.a.mov32_ri(Reg::Rcx, instructions as u32);
        self.a.mul64_r(Reg::Rcx);
        self.a.add64_mr(CPU, self.l.instructions as i32, Reg::Rax);
        self.a.add64_mr(CTX, CTX_PASSED, Reg::Rax);
        self.a.mov32_ri(Reg::Rax, cycles as u32);
        self.a.mul64_r(Reg::R8);
        self.a.add64_rr(NOW, Reg::Rax);
        self.a.bind(l_chain);
    }

    /// The chain to the target of the branch that ends the block.
    fn emit_taken_chain(&mut self, pc: u64, phys: u32, cycles: i32, instructions: i32) {
        if self.waits {
            self.emit_pass_rounds(cycles, instructions);
        }
        self.emit_static_chain(pc, phys);
    }

    /// Emits a single 5-byte patchable `jmp rel32` to static KSEG0/KSEG1 RDRAM target.
    fn emit_static_chain(&mut self, target_pc: u64, target_phys: u32) {
        let l_miss = self.a.label();
        self.stubs.push(FastStub::Exit { label: l_miss, kind: EXIT_MISS_PC, next_pc: target_pc });
        let target_page = virtual_page(target_pc).filter(|&page| is_mapped(page));
        if self.lockstep {
            self.a.jmp(l_miss);
        } else if target_phys < self.rdram_size && (target_pc & 3) == 0 {
            self.a.jmp_link(u64::from(target_phys), l_miss);
        } else if let (Some((page, physical)), Some(target)) = (self.page, target_page)
            && page as usize == target
        {
            // While this block runs, the TLB has its page. So it also has the target, which is in the same one.
            let key = link_key(Some(page), physical | target_pc as u32 & 0xFFC);
            self.a.jmp_link(key, l_miss);
        } else if let Some(target) = target_page {
            self.a.mov64_rm(Reg::Rdx, CTX, CTX_CODE_MAP);
            self.a.mov64_rm(Reg::Rdx, Reg::Rdx, (target * 8) as i32);
            self.a.test64_rr(Reg::Rdx, Reg::Rdx);
            self.a.jcc(Cc::E, l_miss);
            self.a.mov64_rm(Reg::Rax, Reg::Rdx, (target_pc as i32 & 0xFFC) * 2);
            self.a.test64_rr(Reg::Rax, Reg::Rax);
            self.a.jcc(Cc::E, l_miss);
            self.a.jmp_r(Reg::Rax);
        } else {
            self.a.jmp(l_miss);
        }
    }

    /// Emits 8-instruction flat PC-table lookup jump for dynamic `JR`/`JALR` (target in `Rdi`!).
    fn emit_dynamic_chain(&mut self, target: Reg) {
        let l_miss = self.a.label();
        self.stubs.push(FastStub::ExitDynamic { label: l_miss, kind: EXIT_MISS_PC });
        if self.lockstep {
            self.a.jmp(l_miss);
            return;
        }
        if self.wide_addr {
            self.a.movsxd(Reg::Rax, target);
            self.a.cmp64_rr(Reg::Rax, target);
            self.a.jcc(Cc::NE, l_miss);
        }
        // Mapped code mostly jumps to mapped code, and the other way around.
        let l_other = self.a.label();
        if self.page.is_some() {
            self.a.cmp32_ri(target, 0);
            self.a.jcc(Cc::L, l_other);
            emit_mapped_lookup(self.a, target, l_miss);
            self.a.bind(l_other);
        }
        let l_mapped = self.a.label();
        self.a.mov32_rr(Reg::Rcx, target);
        self.a.and32_ri(Reg::Rcx, 0xDFFF_FFFC_u32 as i32);
        self.a.xor32_ri(Reg::Rcx, 0x8000_0000_u32 as i32);
        self.a.cmp32_ri(Reg::Rcx, self.rdram_size as i32);
        self.a.jcc(Cc::AE, l_mapped);
        self.a.mov64_rm(Reg::Rdx, CTX, CTX_PC_TABLE);
        self.a.mov64_rm_idx(Reg::Rax, Reg::Rdx, Reg::Rcx, 2, 0);
        self.a.test64_rr(Reg::Rax, Reg::Rax);
        self.a.jcc(Cc::E, l_miss);
        self.a.jmp_r(Reg::Rax);
        self.a.enter_cold();
        self.a.bind(l_mapped);
        emit_mapped_lookup(self.a, target, l_miss);
        self.a.enter_hot();
    }

    fn emit_cu1_guard(&mut self, k: usize) {
        if self.cu1_checked {
            return;
        }
        self.cu1_checked = true;
        // Check `Status.CU1` (bit 29) once before first CP1 instruction in block; if clear, exit to interpreter
        // so libultra's lazy FP thread-switch `CpU` exception fires at the exact PC!
        let l_cpu_unusable = self.a.label();
        let pc = self.start_pc.wrapping_add((k as u64) * 4);
        self.stubs.push(FastStub::ExitAt {
            label: l_cpu_unusable,
            kind: EXIT_INTERP,
            k,
            next_pc: pc,
        });
        self.a.mov32_rm(Reg::Rcx, CPU, self.l.cop0_status as i32);
        self.a.test32_ri(Reg::Rcx, 1 << 29);
        self.a.jcc(Cc::E, l_cpu_unusable);
    }

    fn emit_insn(&mut self, k: usize, is_delay_slot: bool) {
        let word = self.words[k];
        if is_cp1_word(word) && !is_delay_slot {
            self.emit_cu1_guard(k);
        }
        match classify_fast(word) {
            FastOp::Alu => self.emit_alu(word),
            FastOp::Load(bytes, signed) => {
                self.emit_fast_mem(k, word, bytes, signed, false, false, is_delay_slot);
            }
            FastOp::Store(bytes) => {
                self.emit_fast_mem(k, word, bytes, false, true, false, is_delay_slot);
            }
            FastOp::FloatLoad(bytes) => {
                self.emit_fast_mem(k, word, bytes, false, false, true, is_delay_slot);
            }
            FastOp::FloatStore(bytes) => {
                self.emit_fast_mem(k, word, bytes, false, true, true, is_delay_slot);
            }
            FastOp::PartMem => self.emit_part_mem(k, word, is_delay_slot),
            FastOp::FloatOp => self.emit_sse2_float(word),
            FastOp::MultDiv => self.emit_mult_div(word),
            FastOp::CacheOp => {
                let i = Instruction(word);
                // Only I-cache invalidation (rt & 3 == 0) matters; D-cache ops are 0-cost no-ops!
                if (i.rt() & 3) == 0 {
                    self.calc_addr(Reg::Rdx, i.rs(), i.signed());
                    if !self.wide_addr {
                        self.a.movsxd(Reg::Rdx, Reg::Rdx);
                    }
                    self.a.mov64_rr(Reg::Rsi, CPU);
                    self.a.mov64_rm(Reg::Rdi, CTX, CTX_JIT_PTR);
                    self.a.mov32_ri(Reg::Rcx, i.rt() as u32);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.call_rm64(Reg::Rax, HLP_ICACHE_INVAL);
                    self.a.mov64_rm(CTX, Reg::Rsp, STK_CTX);
                    self.a.mov64_rm(LIMIT, CTX, CTX_LIMIT);
                    self.rax_holds_gpr = None;
                }
            }
            FastOp::ReadSystem => self.emit_read_system(k, word),
            FastOp::Branch | FastOp::System | FastOp::Interp => unreachable!(),
        }
    }

    fn calc_addr(&mut self, dst: Reg, base_reg: usize, offset: u64) {
        let imm = offset as i32;
        if base_reg == 0 {
            let val = if self.wide_addr { offset } else { i64::from(imm) as u64 };
            self.a.mov64_ri(dst, val);
        } else if !self.wide_addr {
            if let Some(preg) = pinned_reg(base_reg) {
                if imm == 0 {
                    self.a.movsxd(dst, preg);
                } else {
                    self.a.lea32(dst, preg, imm);
                    self.a.movsxd(dst, dst);
                }
            } else if self.rax_holds_gpr == Some(base_reg) {
                if imm == 0 {
                    self.a.movsxd(dst, Reg::Rax);
                } else {
                    self.a.lea32(dst, Reg::Rax, imm);
                    self.a.movsxd(dst, dst);
                }
            } else {
                self.a.mov32_rm(dst, CPU, self.gpr_off(base_reg));
                self.a.add32_ri(dst, imm);
                self.a.movsxd(dst, dst);
            }
        } else {
            self.load_gpr(dst, base_reg);
            self.a.add64_ri(dst, imm);
        }
    }

    /// `rcx` gets the physical address in RDRAM of a load or store that is aligned to `1 << shift` bytes. All others are left to the helper,
    /// which goes on at the label that this returns. `r8` has the address, and `rax` stays.
    fn emit_find_ram(
        &mut self,
        k: usize,
        word: u32,
        shift: u8,
        is_store: bool,
        reload_gpr: Option<usize>,
        is_delay_slot: bool,
    ) -> Label {
        let i = Instruction(word);
        let l_slow = self.a.label();
        let l_resume = self.a.label();
        let l_other = self.a.label();
        let l_found = self.a.label();
        self.stubs.push(FastStub::MemSlow {
            label: l_slow,
            resume: l_resume,
            k,
            word,
            is_delay_slot,
            reload_gpr,
        });

        // 1. Compute effective address in R8 (for cold slow path) and KSEG0 offset in Rcx!
        if !self.wide_addr {
            let imm = i.signed() as i32;
            if i.rs() == 0 {
                self.a.mov32_ri(Reg::R8, imm as u32);
            } else if let Some(preg) = pinned_reg(i.rs()) {
                if imm == 0 {
                    self.a.mov32_rr(Reg::R8, preg);
                } else {
                    self.a.lea32(Reg::R8, preg, imm);
                }
            } else if self.rax_holds_gpr == Some(i.rs()) {
                if imm == 0 {
                    self.a.mov32_rr(Reg::R8, Reg::Rax);
                } else {
                    self.a.lea32(Reg::R8, Reg::Rax, imm);
                }
            } else {
                self.a.mov32_rm(Reg::R8, CPU, self.gpr_off(i.rs()));
                self.a.add32_ri(Reg::R8, imm);
            }
            // Fast check for KSEG0 RDRAM (0x8000_0000..0x8000_0000 + rdram_size) & alignment!
            self.a.lea32(Reg::Rcx, Reg::R8, i32::MIN); // ecx = addr32 ^ 0x8000_0000
            if shift == 0 {
                self.a.cmp32_ri(Reg::Rcx, self.rdram_size as i32);
                self.a.jcc(Cc::AE, l_other);
            } else {
                self.a.mov32_rr(Reg::Rdx, Reg::Rcx);
                self.a.ror32_imm(Reg::Rdx, shift);
                self.a.cmp32_ri(Reg::Rdx, (self.rdram_size >> shift) as i32);
                self.a.jcc(Cc::AE, l_other);
            }
        } else {
            self.calc_addr(Reg::R8, i.rs(), i.signed());
            self.a.mov64_rr(Reg::Rcx, Reg::R8);
            self.a.sub64_ri(Reg::Rcx, i32::MIN);
            if shift == 0 {
                self.a.cmp64_ri(Reg::Rcx, self.rdram_size as i32);
                self.a.jcc(Cc::AE, l_other);
            } else {
                self.a.mov64_rr(Reg::Rdx, Reg::Rcx);
                self.a.ror64_imm(Reg::Rdx, shift);
                self.a.cmp64_ri(Reg::Rdx, (self.rdram_size >> shift) as i32);
                self.a.jcc(Cc::AE, l_other);
            }
        }

        // Other addresses find their RDRAM in the maps. `rax` can hold a register here.
        self.a.enter_cold();
        self.a.bind(l_other);
        if shift != 0 {
            self.a.test32_ri(Reg::R8, (1 << shift) - 1);
            self.a.jcc(Cc::NE, l_slow);
        }
        if self.wide_addr {
            self.a.movsxd(Reg::Rdx, Reg::R8);
            self.a.cmp64_rr(Reg::Rdx, Reg::R8);
            self.a.jcc(Cc::NE, l_slow);
        }
        self.a.mov32_rr(Reg::Rdx, Reg::R8);
        self.a.shr32_imm(Reg::Rdx, 12);
        self.a.mov64_rm(Reg::R9, CTX, if is_store { CTX_WRITE_MAP } else { CTX_READ_MAP });
        self.a.mov32_rm_idx(Reg::Rcx, Reg::R9, Reg::Rdx, 4, 0);
        self.a.test32_ri(Reg::Rcx, 1);
        self.a.jcc(Cc::E, l_slow);
        self.a.and32_ri(Reg::Rcx, !1);
        self.a.xor32_rr(Reg::Rcx, Reg::R8);
        self.a.jmp(l_found);
        self.a.enter_hot();
        self.a.bind(l_found);

        // 1b. If the RDP has pending GPU writes to this 128 KiB RDRAM region, route through `l_slow`
        // so `Memory::prepare` finishes the GPU pass once before the CPU reads/writes framebuffer memory.
        self.a.mov64_rm(Reg::R9, CTX, CTX_RDP_WRITE_MASK);
        self.a.mov32_rr(Reg::Rdx, Reg::Rcx);
        self.a.shr32_imm(Reg::Rdx, 17);
        self.a.bt64_rr(Reg::R9, Reg::Rdx);
        let (l_region, l_free) = (self.a.label(), self.a.label());
        self.a.jcc(Cc::B, l_region);
        self.a.enter_cold();
        self.a.bind(l_region);
        self.a.mov32_rr(Reg::Rdx, Reg::Rcx);
        self.a.shr32_imm(Reg::Rdx, 12);
        self.a.bt32_mr(CTX, CTX_RDP_SPARES, Reg::Rdx);
        self.a.jcc(Cc::AE, l_slow);
        self.a.jmp(l_free);
        self.a.enter_hot();
        self.a.bind(l_free);
        l_resume
    }

    /// LWL, LWR, LDL, LDR, SWL, SWR, SDL and SDR. **What is moved is shifted to its place, and the rest stays as it was.**
    fn emit_part_mem(&mut self, k: usize, word: u32, is_delay_slot: bool) {
        let i = Instruction(word);
        let op = i.opcode();
        let is_store = op >= 0x28;
        let wide = matches!(op, 0x1A | 0x1B | 0x2C | 0x2D);
        // The ones that begin at the end of the word count the shift from there
        let from_end = matches!(op, 0x26 | 0x1B | 0x2E | 0x2D);
        let up = from_end == is_store;
        let l_resume = self.emit_find_ram(k, word, 0, is_store, None, is_delay_slot);
        self.rax_holds_gpr = None;
        let last = if wide { 7 } else { 3 };
        self.a.mov32_rr(Reg::Rdx, Reg::Rcx);
        self.a.and32_ri(Reg::Rdx, !last);
        self.a.and32_ri(Reg::Rcx, last);
        if from_end {
            self.a.xor32_ri(Reg::Rcx, last);
        }
        self.a.shl32_imm(Reg::Rcx, 3);
        // `rax` is moved into `r8`, where `r9` has ones
        let (register, memory) = if is_store { (Reg::Rax, Reg::R8) } else { (Reg::R8, Reg::Rax) };
        self.load_gpr(register, i.rt());
        if wide {
            self.a.mov64_rm_idx(memory, RDRAM, Reg::Rdx, 1, 0);
            self.a.bswap64(memory);
        } else {
            self.a.mov32_rm_idx(memory, RDRAM, Reg::Rdx, 1, 0);
            self.a.bswap32(memory);
        }
        self.a.mov64_ri(Reg::R9, if wide { u64::MAX } else { u64::from(u32::MAX) });
        for reg in [Reg::Rax, Reg::R9] {
            match (wide, up) {
                (true, true) => self.a.shl64_cl(reg),
                (true, false) => self.a.shr64_cl(reg),
                (false, true) => self.a.shl32_cl(reg),
                (false, false) => self.a.shr32_cl(reg),
            }
        }
        self.a.not64(Reg::R9);
        self.a.and64_rr(Reg::R8, Reg::R9);
        self.a.or64_rr(Reg::Rax, Reg::R8);
        if is_store {
            if wide {
                self.a.bswap64(Reg::Rax);
                self.a.mov64_mr_idx(RDRAM, Reg::Rdx, 1, 0, Reg::Rax);
            } else {
                self.a.bswap32(Reg::Rax);
                self.a.mov32_mr_idx(RDRAM, Reg::Rdx, 1, 0, Reg::Rax);
            }
            self.a.shr32_imm(Reg::Rdx, 12);
            self.a.bts32_mr(CTX, CTX_DIRTY, Reg::Rdx);
        } else if i.rt() != 0 {
            let l_kept = self.a.label();
            if op == 0x26 && !self.wide_addr {
                // LWR of less than the whole word leaves the upper 32 bits as they are, in 32-bit mode
                self.a.test32_ri(Reg::Rcx, 31);
                self.a.jcc(Cc::NE, l_kept);
            }
            if !wide {
                self.a.movsxd(Reg::Rax, Reg::Rax);
            }
            self.a.bind(l_kept);
            match pinned_reg(i.rt()) {
                Some(reg) => self.a.mov64_rr(reg, Reg::Rax),
                None => self.a.mov64_mr(CPU, self.gpr_off(i.rt()), Reg::Rax),
            }
        }
        self.a.bind(l_resume);
        self.rax_holds_gpr = None;
    }

    /// Emits ~32-48 byte direct-RDRAM fastmem load/store (KSEG0 -> `[RDRAM + phys]` with `bswap` + dirty/SMC bitmaps!).
    #[allow(clippy::too_many_arguments)]
    fn emit_fast_mem(
        &mut self,
        k: usize,
        word: u32,
        bytes: u8,
        signed: bool,
        is_store: bool,
        is_float: bool,
        is_delay_slot: bool,
    ) {
        let i = Instruction(word);
        let shift = bytes.trailing_zeros() as u8;
        let reload_gpr = if !is_store && !is_float && i.rt() != 0 && pinned_reg(i.rt()).is_none() {
            Some(i.rt())
        } else {
            None
        };
        let l_resume = self.emit_find_ram(k, word, shift, is_store, reload_gpr, is_delay_slot);

        // 2. Direct host-memory access on `[RDRAM + rcx]` (big-endian RDRAM -> bswap)!
        if is_store {
            if is_float {
                self.rax_holds_gpr = None;
                if bytes == 4 {
                    self.a.mov32_rm(Reg::Rax, CPU, fp_half_offset(&self.l, i.rt(), self.fr));
                    self.a.bswap32(Reg::Rax);
                    self.a.mov32_mr_idx(RDRAM, Reg::Rcx, 1, 0, Reg::Rax);
                } else {
                    self.a.mov64_rm(Reg::Rax, CPU, fp_double_offset(&self.l, i.rt(), self.fr));
                    self.a.bswap64(Reg::Rax);
                    self.a.mov64_mr_idx(RDRAM, Reg::Rcx, 1, 0, Reg::Rax);
                }
            } else if bytes == 1 {
                if let Some(preg) = pinned_reg(i.rt()) {
                    self.a.mov8_mr_idx(RDRAM, Reg::Rcx, 1, 0, preg);
                } else {
                    self.load_gpr(Reg::Rax, i.rt());
                    self.a.mov8_mr_idx(RDRAM, Reg::Rcx, 1, 0, Reg::Rax);
                }
            } else {
                self.load_gpr(Reg::Rax, i.rt());
                self.rax_holds_gpr = None;
                match bytes {
                    2 => {
                        self.a.bswap16(Reg::Rax);
                        self.a.mov16_mr_idx(RDRAM, Reg::Rcx, 1, 0, Reg::Rax);
                    }
                    4 => {
                        self.a.bswap32(Reg::Rax);
                        self.a.mov32_mr_idx(RDRAM, Reg::Rcx, 1, 0, Reg::Rax);
                    }
                    8 => {
                        self.a.bswap64(Reg::Rax);
                        self.a.mov64_mr_idx(RDRAM, Reg::Rcx, 1, 0, Reg::Rax);
                    }
                    _ => unreachable!(),
                }
            }
            // Mark 4 KiB page dirty for RDP coherence (N64 I-cache is non-coherent: only DMA & CACHE ops invalidate code!).
            self.a.shr32_imm(Reg::Rcx, 12);
            self.a.bts32_mr(CTX, CTX_DIRTY, Reg::Rcx);
            self.a.bind(l_resume);
            self.rax_holds_gpr = None;
        } else {
            // Load directly from `[RDRAM + rcx]`!
            if is_float {
                self.rax_holds_gpr = None;
                if bytes == 4 {
                    self.a.mov32_rm_idx(Reg::Rax, RDRAM, Reg::Rcx, 1, 0);
                    self.a.bswap32(Reg::Rax);
                    self.a.mov32_mr(CPU, fp_half_offset(&self.l, i.rt(), self.fr), Reg::Rax);
                } else {
                    self.a.mov64_rm_idx(Reg::Rax, RDRAM, Reg::Rcx, 1, 0);
                    self.a.bswap64(Reg::Rax);
                    self.a.mov64_mr(CPU, fp_double_offset(&self.l, i.rt(), self.fr), Reg::Rax);
                }
            } else if i.rt() != 0 {
                let dst = pinned_reg(i.rt()).unwrap_or(Reg::Rax);
                if dst == Reg::Rax {
                    self.rax_holds_gpr = None;
                }
                match (bytes, signed) {
                    (1, true) => self.a.movsx8_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0),
                    (1, false) => self.a.movzx8_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0),
                    (2, true) => {
                        self.a.movzx16_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0);
                        self.a.bswap16(dst);
                        self.a.shl32_imm(dst, 16);
                        self.a.sar32_imm(dst, 16);
                        self.a.movsxd(dst, dst);
                    }
                    (2, false) => {
                        self.a.movzx16_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0);
                        self.a.bswap16(dst);
                    }
                    (4, true) => {
                        self.a.mov32_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0);
                        self.a.bswap32(dst);
                        self.a.movsxd(dst, dst);
                    }
                    (4, false) => {
                        self.a.mov32_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0);
                        self.a.bswap32(dst);
                    }
                    (8, _) => {
                        self.a.mov64_rm_idx(dst, RDRAM, Reg::Rcx, 1, 0);
                        self.a.bswap64(dst);
                    }
                    _ => unreachable!(),
                }
                if dst == Reg::Rax {
                    self.a.mov64_mr(CPU, self.gpr_off(i.rt()), Reg::Rax);
                }
            }
            self.a.bind(l_resume);
            self.rax_holds_gpr = reload_gpr;
        }
    }

    /// Inline x86_64 SSE2 floating-point execution for all common CP1 single/double ops (zero C call!).
    fn emit_sse2_float(&mut self, word: u32) {
        let i = Instruction(word);
        let fmt = i.rs();
        let func = i.function();
        // Rounding-sensitive SSE2 ops assume IEEE round-to-nearest (`FCR31.RM == 0`). When a game sets a
        // non-default rounding mode via `CTC1`, fall through to exact `helper_float_op` without flushing JIT code.
        let rm_sensitive = matches!(
            (fmt, func),
            (16 | 17, 0x00..=0x04 | 0x20 | 0x21 | 0x24) | (20 | 21, 0x20 | 0x21)
        );
        let l_fallback = self.a.label();
        let l_done = self.a.label();
        if rm_sensitive {
            self.a.mov32_rm(Reg::Rcx, CPU, self.l.cop1_control as i32);
            self.a.test32_ri(Reg::Rcx, 3);
            self.a.jcc(Cc::NE, l_fallback);
        }
        if self.emit_sse2_float_fast(word) {
            if rm_sensitive {
                self.a.jmp(l_done);
                self.a.bind(l_fallback);
                self.emit_float_helper_call(word);
                self.a.bind(l_done);
                self.rax_holds_gpr = None;
            }
            return;
        }
        if rm_sensitive {
            self.a.bind(l_fallback);
        }
        self.emit_float_helper_call(word);
    }

    fn emit_float_helper_call(&mut self, word: u32) {
        self.a.mov64_mr(CPU, self.l.now as i32, NOW);
        self.a.mov64_rr(Reg::Rdi, CPU);
        self.a.mov32_ri(Reg::Rsi, word);
        self.a.xor32_rr(Reg::Rdx, Reg::Rdx);
        self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
        self.a.call_rm64(Reg::Rax, HLP_FLOAT_OP);
        self.a.mov64_rm(CTX, Reg::Rsp, STK_CTX);
        self.a.mov64_rm(LIMIT, CTX, CTX_LIMIT);
        self.rax_holds_gpr = None;
    }

    fn emit_sse2_float_fast(&mut self, word: u32) -> bool {
        let i = Instruction(word);
        let fmt = i.rs();
        let ft = i.rt();
        let fs = i.rd();
        let fd = i.sa() as usize;
        let func = i.function();
        let fs_off = fp_double_offset(&self.l, fs, self.fr);
        let ft_off = fp_double_offset(&self.l, ft, self.fr);
        let fd_off = fp_double_offset(&self.l, fd, self.fr);

        // Single-precision (`fmt == 16`)
        if fmt == 16 {
            match func {
                0x00 => {
                    // ADD.S
                    self.a.movss_xm(0, CPU, fs_off);
                    self.a.addss_xm(0, CPU, ft_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x01 => {
                    // SUB.S
                    self.a.movss_xm(0, CPU, fs_off);
                    self.a.subss_xm(0, CPU, ft_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x02 => {
                    // MUL.S
                    self.a.movss_xm(0, CPU, fs_off);
                    self.a.mulss_xm(0, CPU, ft_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x03 => {
                    // DIV.S
                    self.a.movss_xm(0, CPU, fs_off);
                    self.a.divss_xm(0, CPU, ft_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x04 => {
                    // SQRT.S
                    self.a.sqrtss_xm(0, CPU, fs_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x05 => {
                    // ABS.S
                    self.rax_holds_gpr = None;
                    self.a.mov32_rm(Reg::Rax, CPU, fs_off);
                    self.a.and32_ri(Reg::Rax, 0x7FFF_FFFF);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x06 => {
                    // MOV.S
                    self.rax_holds_gpr = None;
                    self.a.mov32_rm(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x07 => {
                    // NEG.S
                    self.rax_holds_gpr = None;
                    self.a.mov32_rm(Reg::Rax, CPU, fs_off);
                    self.a.xor32_ri(Reg::Rax, 0x8000_0000_u32 as i32);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x0C => {
                    // ROUND.W.S
                    self.rax_holds_gpr = None;
                    self.a.cvtss2si_r32m(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x0D => {
                    // TRUNC.W.S
                    self.rax_holds_gpr = None;
                    self.a.cvttss2si_r32m(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x21 => {
                    // CVT.D.S
                    self.a.cvtss2sd_xm(0, CPU, fs_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                0x24 => {
                    // CVT.W.S (default round-to-nearest matches SSE2 cvtss2si!)
                    self.rax_holds_gpr = None;
                    self.a.cvtss2si_r32m(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x30..=0x3F => {
                    // C.cond.S
                    self.a.movss_xm(0, CPU, fs_off);
                    self.a.ucomiss_xm(0, CPU, ft_off);
                    self.emit_fp_cond_write(func & 7);
                    return true;
                }
                _ => {}
            }
        } else if fmt == 17 {
            // Double-precision (`fmt == 17`)
            match func {
                0x00 => {
                    self.a.movsd_xm(0, CPU, fs_off);
                    self.a.addsd_xm(0, CPU, ft_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                0x01 => {
                    self.a.movsd_xm(0, CPU, fs_off);
                    self.a.subsd_xm(0, CPU, ft_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                0x02 => {
                    self.a.movsd_xm(0, CPU, fs_off);
                    self.a.mulsd_xm(0, CPU, ft_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                0x03 => {
                    self.a.movsd_xm(0, CPU, fs_off);
                    self.a.divsd_xm(0, CPU, ft_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                0x04 => {
                    self.a.sqrtsd_xm(0, CPU, fs_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                0x05 => {
                    // ABS.D
                    self.rax_holds_gpr = None;
                    self.a.mov64_rm(Reg::Rax, CPU, fs_off);
                    self.a.mov64_ri(Reg::Rcx, 0x7FFF_FFFF_FFFF_FFFF);
                    self.a.and64_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov64_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x06 => {
                    // MOV.D
                    self.rax_holds_gpr = None;
                    self.a.mov64_rm(Reg::Rax, CPU, fs_off);
                    self.a.mov64_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x07 => {
                    // NEG.D
                    self.rax_holds_gpr = None;
                    self.a.mov64_rm(Reg::Rax, CPU, fs_off);
                    self.a.mov64_ri(Reg::Rcx, 0x8000_0000_0000_0000);
                    self.a.xor64_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov64_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x0C => {
                    self.rax_holds_gpr = None;
                    self.a.cvtsd2si_r32m(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x0D => {
                    self.rax_holds_gpr = None;
                    self.a.cvttsd2si_r32m(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x20 => {
                    // CVT.S.D
                    self.a.cvtsd2ss_xm(0, CPU, fs_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x24 => {
                    self.rax_holds_gpr = None;
                    self.a.cvtsd2si_r32m(Reg::Rax, CPU, fs_off);
                    self.a.mov32_mr(CPU, fd_off, Reg::Rax);
                    return true;
                }
                0x30..=0x3F => {
                    self.a.movsd_xm(0, CPU, fs_off);
                    self.a.ucomisd_xm(0, CPU, ft_off);
                    self.emit_fp_cond_write(func & 7);
                    return true;
                }
                _ => {}
            }
        } else if fmt == 20 {
            // Word fixed-point (`fmt == 20`): CVT.S.W / CVT.D.W
            match func {
                0x20 => {
                    self.a.cvtsi2ss_xm32(0, CPU, fs_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x21 => {
                    self.a.cvtsi2sd_xm32(0, CPU, fs_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                _ => {}
            }
        } else if fmt == 21 {
            // Long fixed-point (`fmt == 21`): CVT.S.L / CVT.D.L
            match func {
                0x20 => {
                    self.a.cvtsi2ss_xm64(0, CPU, fs_off);
                    self.a.movss_mx(CPU, fd_off, 0);
                    return true;
                }
                0x21 => {
                    self.a.cvtsi2sd_xm64(0, CPU, fs_off);
                    self.a.movsd_mx(CPU, fd_off, 0);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Updates FCR31 bit 23 from x86 EFLAGS after `ucomiss` / `ucomisd` (`cond_bits = func & 7 = (lt<<2)|(eq<<1)|un`).
    fn emit_fp_cond_write(&mut self, cond_bits: u32) {
        self.rax_holds_gpr = None;
        let fcr_off = self.l.cop1_control as i32;
        if cond_bits == 0 {
            self.a.and32_mi(CPU, fcr_off, !(1u32 << 23));
            return;
        }
        let want_un = (cond_bits & 1) != 0;
        let want_eq = (cond_bits & 2) != 0;
        let want_lt = (cond_bits & 4) != 0;

        // Compute condition result (0 or 1) in `eax`!
        match (want_lt, want_eq, want_un) {
            (false, true, false) => {
                // C.EQ: ZF && !PF
                self.a.setcc(Cc::E, Reg::Rax);
                self.a.setcc(Cc::NP, Reg::Rcx);
                self.a.and32_rr(Reg::Rax, Reg::Rcx);
            }
            (true, false, false) => {
                // C.OLT / C.LT: CF && !PF
                self.a.setcc(Cc::B, Reg::Rax);
                self.a.setcc(Cc::NP, Reg::Rcx);
                self.a.and32_rr(Reg::Rax, Reg::Rcx);
            }
            (true, true, false) => {
                // C.OLE / C.LE: (CF || ZF) && !PF
                self.a.setcc(Cc::BE, Reg::Rax);
                self.a.setcc(Cc::NP, Reg::Rcx);
                self.a.and32_rr(Reg::Rax, Reg::Rcx);
            }
            (false, false, true) => {
                // C.UN: PF
                self.a.setcc(Cc::P, Reg::Rax);
            }
            (false, true, true) => {
                // C.UEQ: ZF || PF (ucomiss sets ZF=1 when PF=1 too!)
                self.a.setcc(Cc::E, Reg::Rax);
            }
            (true, false, true) => {
                // C.ULT: CF || PF (ucomiss sets CF=1 when PF=1 too!)
                self.a.setcc(Cc::B, Reg::Rax);
            }
            (true, true, true) => {
                // C.ULE: CF || ZF || PF
                self.a.setcc(Cc::BE, Reg::Rax);
            }
            (false, false, false) => unreachable!(),
        }
        self.a.movzx64_r8(Reg::Rax, Reg::Rax);
        self.a.shl32_imm(Reg::Rax, 23);
        self.a.mov32_rm(Reg::Rcx, CPU, fcr_off);
        self.a.and32_ri(Reg::Rcx, !(1u32 << 23) as i32);
        self.a.or32_rr(Reg::Rcx, Reg::Rax);
        self.a.mov32_mr(CPU, fcr_off, Reg::Rcx);
    }

    fn emit_mult_div(&mut self, word: u32) {
        let i = Instruction(word);
        match i.function() {
            0x18 => {
                // MULT (signed 32x32 -> 64)
                self.load_gpr_sxd(Reg::Rdx, i.rt());
                self.load_gpr_sxd(Reg::Rax, i.rs());
                self.rax_holds_gpr = None;
                self.a.imul64_r(Reg::Rdx);
                self.a.movsxd(Reg::Rdx, Reg::Rax);
                self.a.mov64_mr(CPU, self.l.lo as i32, Reg::Rdx);
                self.a.sar64_imm(Reg::Rax, 32);
                self.a.mov64_mr(CPU, self.l.hi as i32, Reg::Rax);
            }
            0x19 => {
                // MULTU (unsigned 32x32 -> 64)
                self.load_gpr32(Reg::Rdx, i.rt());
                self.load_gpr32(Reg::Rax, i.rs());
                self.rax_holds_gpr = None;
                self.a.mul64_r(Reg::Rdx);
                self.a.movsxd(Reg::Rdx, Reg::Rax);
                self.a.mov64_mr(CPU, self.l.lo as i32, Reg::Rdx);
                self.a.shr64_imm(Reg::Rax, 32);
                self.a.movsxd(Reg::Rax, Reg::Rax);
                self.a.mov64_mr(CPU, self.l.hi as i32, Reg::Rax);
            }
            _ => {
                // DIV / DIVU / DMULT / DMULTU / DDIV / DDIVU -> exact helper!
                if let Some(preg) = pinned_reg(i.rs()) {
                    self.a.mov64_mr(CPU, self.gpr_off(i.rs()), preg);
                }
                if i.rt() != i.rs()
                    && let Some(preg) = pinned_reg(i.rt())
                {
                    self.a.mov64_mr(CPU, self.gpr_off(i.rt()), preg);
                }
                self.a.mov64_mr(CPU, self.l.now as i32, NOW);
                self.a.mov64_rr(Reg::Rdi, CPU);
                self.a.mov32_ri(Reg::Rsi, word);
                self.a.xor32_rr(Reg::Rdx, Reg::Rdx);
                self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                self.a.call_rm64(Reg::Rax, HLP_MULT_DIV);
                self.a.mov64_rm(CTX, Reg::Rsp, STK_CTX);
                self.a.mov64_rm(LIMIT, CTX, CTX_LIMIT);
                self.rax_holds_gpr = None;
            }
        }
    }

    fn emit_alu(&mut self, word: u32) {
        let i = Instruction(word);
        match i.opcode() {
            0x00 => match i.function() {
                0x00 => {
                    if i.rd() != 0 {
                        if let Some(preg) = pinned_reg(i.rd()) {
                            self.load_gpr(preg, i.rt());
                            self.a.shl32_imm(preg, i.sa() as u8);
                            self.a.movsxd(preg, preg);
                        } else {
                            self.load_gpr(Reg::Rax, i.rt());
                            self.rax_holds_gpr = None;
                            self.a.shl32_imm(Reg::Rax, i.sa() as u8);
                            self.a.movsxd(Reg::Rax, Reg::Rax);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x02 => {
                    if i.rd() != 0 {
                        if let Some(preg) = pinned_reg(i.rd()) {
                            self.load_gpr(preg, i.rt());
                            self.a.shr32_imm(preg, i.sa() as u8);
                            self.a.movsxd(preg, preg);
                        } else {
                            self.load_gpr(Reg::Rax, i.rt());
                            self.rax_holds_gpr = None;
                            self.a.shr32_imm(Reg::Rax, i.sa() as u8);
                            self.a.movsxd(Reg::Rax, Reg::Rax);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x03 => {
                    if i.rd() != 0 {
                        if let Some(preg) = pinned_reg(i.rd()) {
                            self.load_gpr(preg, i.rt());
                            self.a.sar32_imm(preg, i.sa() as u8);
                            self.a.movsxd(preg, preg);
                        } else {
                            self.load_gpr(Reg::Rax, i.rt());
                            self.rax_holds_gpr = None;
                            self.a.sar32_imm(Reg::Rax, i.sa() as u8);
                            self.a.movsxd(Reg::Rax, Reg::Rax);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x04 => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rcx, i.rs());
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.shl32_cl(Reg::Rax);
                        self.a.movsxd(Reg::Rax, Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x06 => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rcx, i.rs());
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.shr32_cl(Reg::Rax);
                        self.a.movsxd(Reg::Rax, Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x07 => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rcx, i.rs());
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.sar32_cl(Reg::Rax);
                        self.a.movsxd(Reg::Rax, Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x0F => {} // SYNC
                0x10 => {
                    if i.rd() != 0 {
                        if let Some(preg) = pinned_reg(i.rd()) {
                            self.a.mov64_rm(preg, CPU, self.l.hi as i32);
                        } else {
                            self.rax_holds_gpr = None;
                            self.a.mov64_rm(Reg::Rax, CPU, self.l.hi as i32);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x11 => {
                    if let Some(preg) = pinned_reg(i.rs()) {
                        self.a.mov64_mr(CPU, self.l.hi as i32, preg);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.a.mov64_mr(CPU, self.l.hi as i32, Reg::Rax);
                    }
                }
                0x12 => {
                    if i.rd() != 0 {
                        if let Some(preg) = pinned_reg(i.rd()) {
                            self.a.mov64_rm(preg, CPU, self.l.lo as i32);
                        } else {
                            self.rax_holds_gpr = None;
                            self.a.mov64_rm(Reg::Rax, CPU, self.l.lo as i32);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x13 => {
                    if let Some(preg) = pinned_reg(i.rs()) {
                        self.a.mov64_mr(CPU, self.l.lo as i32, preg);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.a.mov64_mr(CPU, self.l.lo as i32, Reg::Rax);
                    }
                }
                0x14 => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rcx, i.rs());
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.shl64_cl(Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x16 => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rcx, i.rs());
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.shr64_cl(Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x17 => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rcx, i.rs());
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.sar64_cl(Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x20 | 0x21 => {
                    // ADD / ADDU
                    if i.rd() != 0 {
                        if i.rt() == 0 {
                            if let Some(preg) = pinned_reg(i.rd()) {
                                self.load_gpr_sxd(preg, i.rs());
                            } else {
                                self.load_gpr_sxd(Reg::Rax, i.rs());
                                self.rax_holds_gpr = None;
                                self.store_gpr(i.rd(), Reg::Rax);
                            }
                        } else if i.rs() == 0 {
                            if let Some(preg) = pinned_reg(i.rd()) {
                                self.load_gpr_sxd(preg, i.rt());
                            } else {
                                self.load_gpr_sxd(Reg::Rax, i.rt());
                                self.rax_holds_gpr = None;
                                self.store_gpr(i.rd(), Reg::Rax);
                            }
                        } else if let Some(preg) = pinned_reg(i.rd())
                            && (i.rd() == i.rs() || i.rd() == i.rt())
                        {
                            let other = if i.rd() == i.rs() { i.rt() } else { i.rs() };
                            self.add32_with_gpr(preg, other);
                            self.a.movsxd(preg, preg);
                        } else {
                            let (a, b) = if self.rax_holds_gpr == Some(i.rt()) {
                                (i.rt(), i.rs())
                            } else {
                                (i.rs(), i.rt())
                            };
                            self.load_gpr(Reg::Rax, a);
                            self.rax_holds_gpr = None;
                            self.add32_with_gpr(Reg::Rax, b);
                            self.a.movsxd(Reg::Rax, Reg::Rax);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x22 | 0x23 => {
                    // SUB / SUBU
                    if i.rd() != 0 {
                        if let Some(preg) = pinned_reg(i.rd())
                            && i.rd() == i.rs()
                            && i.rt() != 0
                        {
                            self.sub32_with_gpr(preg, i.rt());
                            self.a.movsxd(preg, preg);
                        } else {
                            self.load_gpr(Reg::Rax, i.rs());
                            self.rax_holds_gpr = None;
                            if i.rt() != 0 {
                                self.sub32_with_gpr(Reg::Rax, i.rt());
                            }
                            self.a.movsxd(Reg::Rax, Reg::Rax);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x24 => {
                    if i.rd() != 0 {
                        if i.rs() == 0 || i.rt() == 0 {
                            if let Some(preg) = pinned_reg(i.rd()) {
                                self.a.xor32_rr(preg, preg);
                            } else {
                                self.rax_holds_gpr = None;
                                self.a.xor32_rr(Reg::Rax, Reg::Rax);
                                self.store_gpr(i.rd(), Reg::Rax);
                            }
                        } else {
                            let (a, b) = if self.rax_holds_gpr == Some(i.rt()) {
                                (i.rt(), i.rs())
                            } else {
                                (i.rs(), i.rt())
                            };
                            self.load_gpr(Reg::Rax, a);
                            self.rax_holds_gpr = None;
                            self.and64_with_gpr(Reg::Rax, b);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x25 => {
                    if i.rd() != 0 {
                        if i.rs() == 0 {
                            if let Some(preg) = pinned_reg(i.rd()) {
                                self.load_gpr(preg, i.rt());
                            } else {
                                self.load_gpr(Reg::Rax, i.rt());
                                self.store_gpr(i.rd(), Reg::Rax);
                            }
                        } else if i.rt() == 0 {
                            if let Some(preg) = pinned_reg(i.rd()) {
                                self.load_gpr(preg, i.rs());
                            } else {
                                self.load_gpr(Reg::Rax, i.rs());
                                self.store_gpr(i.rd(), Reg::Rax);
                            }
                        } else {
                            let (a, b) = if self.rax_holds_gpr == Some(i.rt()) {
                                (i.rt(), i.rs())
                            } else {
                                (i.rs(), i.rt())
                            };
                            self.load_gpr(Reg::Rax, a);
                            self.rax_holds_gpr = None;
                            self.or64_with_gpr(Reg::Rax, b);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x26 => {
                    if i.rd() != 0 {
                        let (a, b) = if self.rax_holds_gpr == Some(i.rt()) && i.rs() != 0 {
                            (i.rt(), i.rs())
                        } else {
                            (i.rs(), i.rt())
                        };
                        self.load_gpr(Reg::Rax, a);
                        self.rax_holds_gpr = None;
                        if b != 0 {
                            self.xor64_with_gpr(Reg::Rax, b);
                        }
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x27 => {
                    if i.rd() != 0 {
                        let (a, b) = if self.rax_holds_gpr == Some(i.rt()) && i.rs() != 0 {
                            (i.rt(), i.rs())
                        } else {
                            (i.rs(), i.rt())
                        };
                        self.load_gpr(Reg::Rax, a);
                        self.rax_holds_gpr = None;
                        if b != 0 {
                            self.or64_with_gpr(Reg::Rax, b);
                        }
                        self.a.not64(Reg::Rax);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x2A | 0x2B => {
                    if i.rd() != 0 {
                        let cc = if i.function() == 0x2A { Cc::L } else { Cc::B };
                        if i.rt() == 0 {
                            self.load_gpr(Reg::Rax, i.rs());
                            self.a.cmp64_ri(Reg::Rax, 0);
                        } else if let Some(pt) = pinned_reg(i.rt()) {
                            self.load_gpr(Reg::Rax, i.rs());
                            self.a.cmp64_rr(Reg::Rax, pt);
                        } else {
                            self.load_gpr(Reg::Rcx, i.rt());
                            self.load_gpr(Reg::Rax, i.rs());
                            self.a.cmp64_rr(Reg::Rax, Reg::Rcx);
                        }
                        if let Some(pd) = pinned_reg(i.rd()) {
                            self.a.setcc(cc, pd);
                            self.a.movzx64_r8(pd, pd);
                        } else {
                            self.rax_holds_gpr = None;
                            self.a.setcc(cc, Reg::Rax);
                            self.a.movzx64_r8(Reg::Rax, Reg::Rax);
                            self.store_gpr(i.rd(), Reg::Rax);
                        }
                    }
                }
                0x2C | 0x2D => {
                    if i.rd() != 0 {
                        let (a, b) = if self.rax_holds_gpr == Some(i.rt()) && i.rs() != 0 {
                            (i.rt(), i.rs())
                        } else {
                            (i.rs(), i.rt())
                        };
                        self.load_gpr(Reg::Rax, a);
                        self.rax_holds_gpr = None;
                        if b != 0 {
                            self.add64_with_gpr(Reg::Rax, b);
                        }
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x2E | 0x2F => {
                    if i.rd() != 0 {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.rax_holds_gpr = None;
                        if i.rt() != 0 {
                            self.sub64_with_gpr(Reg::Rax, i.rt());
                        }
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x38 | 0x3C => {
                    if i.rd() != 0 {
                        let sh = i.sa() as u8 + if i.function() == 0x3C { 32 } else { 0 };
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.shl64_imm(Reg::Rax, sh);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x3A | 0x3E => {
                    if i.rd() != 0 {
                        let sh = i.sa() as u8 + if i.function() == 0x3E { 32 } else { 0 };
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.shr64_imm(Reg::Rax, sh);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                0x3B | 0x3F => {
                    if i.rd() != 0 {
                        let sh = i.sa() as u8 + if i.function() == 0x3F { 32 } else { 0 };
                        self.load_gpr(Reg::Rax, i.rt());
                        self.rax_holds_gpr = None;
                        self.a.sar64_imm(Reg::Rax, sh);
                        self.store_gpr(i.rd(), Reg::Rax);
                    }
                }
                _ => unreachable!(),
            },
            0x08 | 0x09 => {
                // ADDI / ADDIU
                if i.rt() != 0 {
                    let imm = i.signed() as i32;
                    if let Some(preg) = pinned_reg(i.rt()) {
                        if i.rs() == 0 {
                            self.a.mov64_ri(preg, i.signed());
                        } else if i.rs() == i.rt() {
                            self.a.add32_ri(preg, imm);
                            self.a.movsxd(preg, preg);
                        } else {
                            self.load_gpr(preg, i.rs());
                            self.a.add32_ri(preg, imm);
                            self.a.movsxd(preg, preg);
                        }
                    } else if i.rs() == 0 {
                        self.rax_holds_gpr = None;
                        self.a.mov64_ri(Reg::Rax, i.signed());
                        self.store_gpr(i.rt(), Reg::Rax);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.rax_holds_gpr = None;
                        self.a.add32_ri(Reg::Rax, imm);
                        self.a.movsxd(Reg::Rax, Reg::Rax);
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x0A | 0x0B => {
                if i.rt() != 0 {
                    let cc = if i.opcode() == 0x0A { Cc::L } else { Cc::B };
                    if let Some(ps) = pinned_reg(i.rs()) {
                        self.a.cmp64_ri(ps, i.signed() as i32);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.a.cmp64_ri(Reg::Rax, i.signed() as i32);
                    }
                    if let Some(pd) = pinned_reg(i.rt()) {
                        self.a.setcc(cc, pd);
                        self.a.movzx64_r8(pd, pd);
                    } else {
                        self.rax_holds_gpr = None;
                        self.a.setcc(cc, Reg::Rax);
                        self.a.movzx64_r8(Reg::Rax, Reg::Rax);
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x0C => {
                if i.rt() != 0 {
                    if let Some(preg) = pinned_reg(i.rt()) {
                        self.load_gpr(preg, i.rs());
                        self.a.and32_ri(preg, i.unsigned() as i32);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.rax_holds_gpr = None;
                        self.a.and32_ri(Reg::Rax, i.unsigned() as i32);
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x0D => {
                if i.rt() != 0 {
                    let imm = i.unsigned() as i32;
                    if let Some(preg) = pinned_reg(i.rt()) {
                        if i.rs() == 0 {
                            self.a.mov32_ri(preg, imm as u32);
                        } else {
                            self.load_gpr(preg, i.rs());
                            if imm != 0 {
                                self.a.or64_ri(preg, imm);
                            }
                        }
                    } else if i.rs() == 0 {
                        self.rax_holds_gpr = None;
                        self.a.mov32_ri(Reg::Rax, imm as u32);
                        self.store_gpr(i.rt(), Reg::Rax);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.rax_holds_gpr = None;
                        if imm != 0 {
                            self.a.or64_ri(Reg::Rax, imm);
                        }
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x0E => {
                if i.rt() != 0 {
                    let imm = i.unsigned() as i32;
                    if let Some(preg) = pinned_reg(i.rt()) {
                        self.load_gpr(preg, i.rs());
                        if imm != 0 {
                            self.a.xor64_ri(preg, imm);
                        }
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.rax_holds_gpr = None;
                        if imm != 0 {
                            self.a.xor64_ri(Reg::Rax, imm);
                        }
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x0F => {
                if i.rt() != 0 {
                    let val = i64::from((i.unsigned() << 16) as i32) as u64;
                    if let Some(preg) = pinned_reg(i.rt()) {
                        self.a.mov64_ri(preg, val);
                    } else {
                        self.rax_holds_gpr = None;
                        self.a.mov64_ri(Reg::Rax, val);
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x18 | 0x19 => {
                if i.rt() != 0 {
                    if let Some(preg) = pinned_reg(i.rt()) {
                        if i.rs() == 0 {
                            self.a.mov64_ri(preg, i.signed());
                        } else {
                            self.load_gpr(preg, i.rs());
                            self.a.add64_ri(preg, i.signed() as i32);
                        }
                    } else if i.rs() == 0 {
                        self.rax_holds_gpr = None;
                        self.a.mov64_ri(Reg::Rax, i.signed());
                        self.store_gpr(i.rt(), Reg::Rax);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.rax_holds_gpr = None;
                        self.a.add64_ri(Reg::Rax, i.signed() as i32);
                        self.store_gpr(i.rt(), Reg::Rax);
                    }
                }
            }
            0x11 => match i.rs() {
                0 => {
                    if i.rt() != 0 {
                        if let Some(preg) = pinned_reg(i.rt()) {
                            self.a.movsxd_rm(preg, CPU, fp_half_offset(&self.l, i.rd(), self.fr));
                        } else {
                            self.rax_holds_gpr = None;
                            self.a.movsxd_rm(
                                Reg::Rax,
                                CPU,
                                fp_half_offset(&self.l, i.rd(), self.fr),
                            );
                            self.store_gpr(i.rt(), Reg::Rax);
                        }
                    }
                }
                1 => {
                    if i.rt() != 0 {
                        if let Some(preg) = pinned_reg(i.rt()) {
                            self.a.mov64_rm(preg, CPU, fp_double_offset(&self.l, i.rd(), self.fr));
                        } else {
                            self.rax_holds_gpr = None;
                            self.a.mov64_rm(
                                Reg::Rax,
                                CPU,
                                fp_double_offset(&self.l, i.rd(), self.fr),
                            );
                            self.store_gpr(i.rt(), Reg::Rax);
                        }
                    }
                }
                2 => {
                    if i.rt() != 0 {
                        let dst = pinned_reg(i.rt()).unwrap_or(Reg::Rax);
                        if dst == Reg::Rax {
                            self.rax_holds_gpr = None;
                        }
                        match i.rd() {
                            0 => self.a.mov32_ri(dst, 0x0A00),
                            31 => self.a.movsxd_rm(dst, CPU, self.l.cop1_control as i32),
                            _ => self.a.xor32_rr(dst, dst),
                        }
                        if dst == Reg::Rax {
                            self.store_gpr(i.rt(), Reg::Rax);
                        }
                    }
                }
                4 => {
                    if let Some(preg) = pinned_reg(i.rt()) {
                        self.a.mov32_mr(CPU, fp_half_offset(&self.l, i.rd(), self.fr), preg);
                    } else {
                        self.load_gpr(Reg::Rax, i.rt());
                        self.a.mov32_mr(CPU, fp_half_offset(&self.l, i.rd(), self.fr), Reg::Rax);
                    }
                }
                5 => {
                    if let Some(preg) = pinned_reg(i.rt()) {
                        self.a.mov64_mr(CPU, fp_double_offset(&self.l, i.rd(), self.fr), preg);
                    } else {
                        self.load_gpr(Reg::Rax, i.rt());
                        self.a.mov64_mr(CPU, fp_double_offset(&self.l, i.rd(), self.fr), Reg::Rax);
                    }
                }
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    }

    fn emit_branch_and_delay_slot(&mut self, total_cycles: i32, total_insns: i32) {
        let b_idx = self.words.len() - 2;
        let s_idx = self.words.len() - 1;
        let b_word = self.words[b_idx];
        if is_cp1_word(b_word) || is_cp1_word(self.words[s_idx]) {
            self.emit_cu1_guard(b_idx);
        }
        let b_pc = self.start_pc.wrapping_add((b_idx as u64) * 4);
        let fall_pc = b_pc.wrapping_add(8);
        let i = Instruction(b_word);
        let likely = is_likely_branch(b_word);

        let link_reg = match i.opcode() {
            0x00 if i.function() == 0x09 => Some(i.rd()),
            0x03 => Some(31),
            0x01 if matches!(i.rt(), 0x10..=0x13) => Some(31),
            _ => None,
        };

        let target_phys_for = |pc: u64| -> u32 {
            let off = pc.wrapping_sub(KSEG0_BASE) & !0x2000_0000;
            if off < u64::from(self.rdram_size) { off as u32 } else { u32::MAX }
        };

        if let Some(st) = static_target(b_word, b_pc) {
            let st_phys = target_phys_for(st);
            let fall_phys = target_phys_for(fall_pc);

            if is_unconditional(b_word) {
                if let Some(lr) = link_reg
                    && lr != 0
                {
                    if let Some(preg) = pinned_reg(lr) {
                        self.a.mov64_ri(preg, fall_pc);
                    } else {
                        self.rax_holds_gpr = None;
                        self.a.mov64_ri(Reg::Rax, fall_pc);
                        self.store_gpr(lr, Reg::Rax);
                    }
                }
                if self.words[s_idx] != 0 {
                    self.a.mov64_ri(Reg::Rcx, st);
                    self.a.mov64_mr(Reg::Rsp, STK_TARGET_PC, Reg::Rcx);
                    self.emit_insn(s_idx, true);
                }
                self.a.add64_ri(NOW, total_cycles);
                self.a.add64_mi(CPU, self.l.instructions as i32, total_insns);
                self.emit_taken_chain(st, st_phys, total_cycles, total_insns);
            } else if !likely && self.words[s_idx] != 0 {
                // Non-likely conditional branch with non-NOP delay slot: evaluate condition into STK_TARGET_PC,
                // run delay slot ONCE, then branch to static `st` or `fall_pc`!
                let cc_taken = self.emit_branch_cond(b_word);
                self.a.mov64_ri(Reg::Rcx, fall_pc);
                self.a.mov64_ri(Reg::Rdx, st);
                self.a.cmov64(cc_taken, Reg::Rcx, Reg::Rdx);
                self.a.mov64_mr(Reg::Rsp, STK_TARGET_PC, Reg::Rcx);
                if let Some(lr) = link_reg
                    && lr != 0
                {
                    if let Some(preg) = pinned_reg(lr) {
                        self.a.mov64_ri(preg, fall_pc);
                    } else {
                        self.rax_holds_gpr = None;
                        self.a.mov64_ri(Reg::Rax, fall_pc);
                        self.store_gpr(lr, Reg::Rax);
                    }
                }
                self.emit_insn(s_idx, true);
                self.a.add64_ri(NOW, total_cycles);
                self.a.add64_mi(CPU, self.l.instructions as i32, total_insns);

                let l_taken = self.a.label();
                self.a.cmp32_mi(Reg::Rsp, STK_TARGET_PC, st as u32);
                self.a.jcc(Cc::E, l_taken);
                self.emit_static_chain(fall_pc, fall_phys);
                self.a.bind(l_taken);
                self.emit_taken_chain(st, st_phys, total_cycles, total_insns);
            } else {
                // Conditional branch (either likely OR NOP delay slot): tightest possible branch!
                let cc_taken = self.emit_branch_cond(b_word);
                let l_not_taken = self.a.label();
                self.a.jcc(invert_cc(cc_taken), l_not_taken);

                // Taken
                if let Some(lr) = link_reg
                    && lr != 0
                {
                    if let Some(preg) = pinned_reg(lr) {
                        self.a.mov64_ri(preg, fall_pc);
                    } else {
                        self.rax_holds_gpr = None;
                        self.a.mov64_ri(Reg::Rax, fall_pc);
                        self.store_gpr(lr, Reg::Rax);
                    }
                }
                if self.words[s_idx] != 0 {
                    self.a.mov64_ri(Reg::Rcx, st);
                    self.a.mov64_mr(Reg::Rsp, STK_TARGET_PC, Reg::Rcx);
                    self.emit_insn(s_idx, true);
                }
                self.a.add64_ri(NOW, total_cycles);
                self.a.add64_mi(CPU, self.l.instructions as i32, total_insns);
                self.emit_taken_chain(st, st_phys, total_cycles, total_insns);

                // Not taken (delay slot is either nullified for likely or NOP!)
                self.a.bind(l_not_taken);
                self.rax_holds_gpr = None;
                if let Some(lr) = link_reg
                    && lr != 0
                {
                    if let Some(preg) = pinned_reg(lr) {
                        self.a.mov64_ri(preg, fall_pc);
                    } else {
                        self.a.mov64_ri(Reg::Rax, fall_pc);
                        self.store_gpr(lr, Reg::Rax);
                    }
                }
                self.a.add64_ri(NOW, total_cycles);
                self.a.add64_mi(CPU, self.l.instructions as i32, total_insns);
                self.emit_static_chain(fall_pc, fall_phys);
            }
        } else {
            // Dynamic indirect jump: JR / JALR (e.g. `jr $ra` reads `rbp` directly!)
            if !self.wide_addr {
                self.load_gpr_sxd(Reg::Rdi, i.rs());
            } else {
                self.load_gpr(Reg::Rdi, i.rs());
            }
            self.a.mov64_mr(Reg::Rsp, STK_TARGET_PC, Reg::Rdi);
            if let Some(lr) = link_reg
                && lr != 0
            {
                if let Some(preg) = pinned_reg(lr) {
                    self.a.mov64_ri(preg, fall_pc);
                } else {
                    self.rax_holds_gpr = None;
                    self.a.mov64_ri(Reg::Rax, fall_pc);
                    self.store_gpr(lr, Reg::Rax);
                }
            }
            if self.words[s_idx] != 0 {
                self.emit_insn(s_idx, true);
            }
            self.a.add64_ri(NOW, total_cycles);
            self.a.add64_mi(CPU, self.l.instructions as i32, total_insns);
            self.a.mov64_rm(Reg::Rdi, Reg::Rsp, STK_TARGET_PC);
            self.emit_dynamic_chain(Reg::Rdi);
        }
    }

    fn emit_branch_cond(&mut self, word: u32) -> Cc {
        let i = Instruction(word);
        match i.opcode() {
            0x04 | 0x14 | 0x05 | 0x15 => {
                let cc = if matches!(i.opcode(), 0x04 | 0x14) { Cc::E } else { Cc::NE };
                if i.rt() == 0 {
                    if let Some(preg) = pinned_reg(i.rs()) {
                        self.a.cmp64_ri(preg, 0);
                    } else {
                        self.load_gpr(Reg::Rax, i.rs());
                        self.a.cmp64_ri(Reg::Rax, 0);
                    }
                } else if i.rs() == 0 {
                    if let Some(preg) = pinned_reg(i.rt()) {
                        self.a.cmp64_ri(preg, 0);
                    } else {
                        self.load_gpr(Reg::Rax, i.rt());
                        self.a.cmp64_ri(Reg::Rax, 0);
                    }
                } else if let (Some(ps), Some(pt)) = (pinned_reg(i.rs()), pinned_reg(i.rt())) {
                    self.a.cmp64_rr(ps, pt);
                } else if let Some(pt) = pinned_reg(i.rt()) {
                    self.load_gpr(Reg::Rax, i.rs());
                    self.a.cmp64_rr(Reg::Rax, pt);
                } else if let Some(ps) = pinned_reg(i.rs()) {
                    self.load_gpr(Reg::Rax, i.rt());
                    self.a.cmp64_rr(ps, Reg::Rax);
                } else if self.rax_holds_gpr == Some(i.rt()) {
                    self.load_gpr(Reg::Rcx, i.rs());
                    self.a.cmp64_rr(Reg::Rcx, Reg::Rax);
                } else {
                    self.load_gpr(Reg::Rax, i.rs());
                    self.a.cmp64_rm(Reg::Rax, CPU, self.gpr_off(i.rt()));
                }
                cc
            }
            0x06 | 0x16 => {
                if let Some(preg) = pinned_reg(i.rs()) {
                    self.a.cmp64_ri(preg, 0);
                } else {
                    self.load_gpr(Reg::Rax, i.rs());
                    self.a.cmp64_ri(Reg::Rax, 0);
                }
                Cc::LE
            }
            0x07 | 0x17 => {
                if let Some(preg) = pinned_reg(i.rs()) {
                    self.a.cmp64_ri(preg, 0);
                } else {
                    self.load_gpr(Reg::Rax, i.rs());
                    self.a.cmp64_ri(Reg::Rax, 0);
                }
                Cc::G
            }
            0x01 => {
                if let Some(preg) = pinned_reg(i.rs()) {
                    self.a.cmp64_ri(preg, 0);
                } else {
                    self.load_gpr(Reg::Rax, i.rs());
                    self.a.cmp64_ri(Reg::Rax, 0);
                }
                match i.rt() {
                    0x00 | 0x02 | 0x10 | 0x12 => Cc::L,
                    0x01 | 0x03 | 0x11 | 0x13 => Cc::GE,
                    _ => unreachable!(),
                }
            }
            0x11 => {
                self.rax_holds_gpr = None;
                self.a.mov32_rm(Reg::Rax, CPU, self.l.cop1_control as i32);
                self.a.test32_ri(Reg::Rax, 1 << 23);
                if (i.rt() & 1) != 0 { Cc::NE } else { Cc::E }
            }
            _ => unreachable!(),
        }
    }

    fn emit_stubs(&mut self) {
        self.a.enter_cold();
        let stubs = std::mem::take(&mut self.stubs);
        for stub in stubs {
            match stub {
                FastStub::Limit { label, pc } => {
                    self.a.bind(label);
                    self.a.mov64_ri(Reg::Rdi, pc);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_LIMIT_TRAMP);
                }
                FastStub::Exit { label, kind, next_pc } => {
                    self.a.bind(label);
                    self.a.mov32_ri(Reg::Rdi, kind);
                    self.a.mov64_ri(Reg::Rsi, next_pc);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);
                }
                FastStub::ExitAt { label, kind, k, next_pc } => {
                    self.a.bind(label);
                    if k > 0 {
                        self.a.add64_ri(NOW, self.time(k));
                        self.a.add64_mi(CPU, self.l.instructions as i32, k as i32);
                    }
                    self.a.mov32_ri(Reg::Rdi, kind);
                    self.a.mov64_ri(Reg::Rsi, next_pc);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);
                }
                FastStub::ExitDynamic { label, kind } => {
                    self.a.bind(label);
                    // Target PC is already in `Rdi`!
                    self.a.mov64_rr(Reg::Rsi, Reg::Rdi);
                    self.a.mov32_ri(Reg::Rdi, kind);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);
                }
                FastStub::MemSlow { label, resume, k, word, is_delay_slot, reload_gpr } => {
                    self.a.bind(label);
                    let pc = self.start_pc.wrapping_add((k as u64) * 4);
                    // Sign-extend 32-bit addr in R8 when !wide_addr (MMIO/KSEG1 needs 0xFFFF_FFFF_Axxx_xxxx!)
                    if !self.wide_addr {
                        self.a.movsxd(Reg::R8, Reg::R8);
                    }
                    // Call `mem_slow_trampoline(ecx=word, r8=addr, r9=pc, eax=is_delay_slot)` -> eax = 0/1/2/3
                    self.a.mov32_ri(Reg::Rcx, word);
                    self.a.mov64_ri(Reg::R9, pc);
                    self.a.mov32_ri(Reg::Rax, u32::from(is_delay_slot));
                    self.a.mov64_rm(Reg::Rdx, CTX, CTX_HELPERS);
                    self.a.call_rm64(Reg::Rdx, HLP_MEM_TRAMP);

                    let l_reenter_ex = self.a.label();
                    let l_need_attend = self.a.label();
                    let l_mmio_sync = self.a.label();
                    self.a.cmp32_ri(Reg::Rax, 3);
                    self.a.jcc(Cc::E, l_reenter_ex);
                    self.a.cmp32_ri(Reg::Rax, 2);
                    self.a.jcc(Cc::E, l_need_attend);
                    self.a.cmp32_ri(Reg::Rax, 1);
                    self.a.jcc(Cc::E, l_mmio_sync);

                    if let Some(rt) = reload_gpr {
                        self.a.mov64_rm(Reg::Rax, CPU, self.gpr_off(rt));
                    }
                    self.a.jmp(resume);

                    // Status 1: MMIO write/sync completed; if NOW >= LIMIT, exit cleanly AFTER `k` to attend!
                    self.a.bind(l_mmio_sync);
                    let l_ok_continue = self.a.label();
                    self.a.cmp64_rr(NOW, LIMIT);
                    self.a.jcc(Cc::B, l_ok_continue);
                    // Charge cycles up to & including `k`, exit at next instruction!
                    self.a.add64_ri(NOW, self.time(k + 1));
                    self.a.add64_mi(CPU, self.l.instructions as i32, (k + 1) as i32);
                    if is_delay_slot {
                        self.a.mov64_rm(Reg::Rsi, Reg::Rsp, STK_TARGET_PC);
                    } else {
                        self.a.mov64_ri(Reg::Rsi, pc.wrapping_add(4));
                    }
                    self.a.mov32_ri(Reg::Rdi, EXIT_REENTER);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);

                    self.a.bind(l_ok_continue);
                    if let Some(rt) = reload_gpr {
                        self.a.mov64_rm(Reg::Rax, CPU, self.gpr_off(rt));
                    }
                    self.a.jmp(resume);

                    // Status 2: `now >= stop_at` before MMIO; charge `k` insns and exit to interpreter/attend BEFORE `k`!
                    self.a.bind(l_need_attend);
                    if k > 0 {
                        self.a.add64_ri(NOW, self.time(k));
                        self.a.add64_mi(CPU, self.l.instructions as i32, k as i32);
                    }
                    self.a.mov32_ri(Reg::Rdi, EXIT_INTERP);
                    self.a.mov64_ri(Reg::Rsi, pc);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);

                    // Status 3: Exception raised (pipe.pc already set by `hle_raise_at`); exit immediately!
                    self.a.bind(l_reenter_ex);
                    if k > 0 {
                        self.a.add64_ri(NOW, self.time(k));
                        self.a.add64_mi(CPU, self.l.instructions as i32, k as i32);
                    }
                    self.a.mov32_ri(Reg::Rdi, EXIT_REENTER);
                    self.a.xor32_rr(Reg::Rsi, Reg::Rsi); // next_pc = 0 -> keep cpu.pipe.pc as exception vector!
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);
                }
                FastStub::SmcInval { label, k, next_pc } => {
                    self.a.bind(label);
                    // `ecx` already holds `phys >> 12` (page index)!
                    self.a.mov64_rm(Reg::Rdi, CTX, CTX_JIT_PTR);
                    self.a.mov32_rr(Reg::Rsi, Reg::Rcx);
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.call_rm64(Reg::Rax, HLP_SMC_INVAL);
                    self.a.mov64_rm(CTX, Reg::Rsp, STK_CTX);
                    self.a.mov64_rm(LIMIT, CTX, CTX_LIMIT);
                    self.a.add64_ri(NOW, self.time(k + 1));
                    self.a.add64_mi(CPU, self.l.instructions as i32, (k + 1) as i32);
                    self.a.mov32_ri(Reg::Rdi, EXIT_REENTER);
                    if next_pc == 0 {
                        self.a.mov64_rm(Reg::Rsi, Reg::Rsp, STK_TARGET_PC);
                    } else {
                        self.a.mov64_ri(Reg::Rsi, next_pc);
                    }
                    self.a.mov64_rm(Reg::Rax, CTX, CTX_HELPERS);
                    self.a.jmp_rm64(Reg::Rax, HLP_EXIT_TRAMP);
                }
            }
        }
    }
}

#[inline]
const fn invert_cc(cc: Cc) -> Cc {
    match cc {
        Cc::O => Cc::NO,
        Cc::NO => Cc::O,
        Cc::B => Cc::AE,
        Cc::AE => Cc::B,
        Cc::E => Cc::NE,
        Cc::NE => Cc::E,
        Cc::BE => Cc::A,
        Cc::A => Cc::BE,
        Cc::S => Cc::NS,
        Cc::NS => Cc::S,
        Cc::P => Cc::NP,
        Cc::NP => Cc::P,
        Cc::L => Cc::GE,
        Cc::GE => Cc::L,
        Cc::LE => Cc::G,
        Cc::G => Cc::LE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use n64_vr4300::Size;

    struct RamBus {
        ram: Vec<u8>,
        stop: u64,
        pins: u8,
        /// When a device was last written to.
        written_at: u64,
        /// The part that the RDP will still write, all in the first region of 128 KB.
        rdp_writes: std::ops::Range<u32>,
        /// What the device at `STEADY` answers, which changes between runs only.
        steady: u64,
    }

    /// The physical address of a device whose reads do nothing.
    const STEADY: u32 = 0x0470_0000;

    /// The physical address of a device that is brought up to now by a read of it: it is found to have ended, and raises its interrupt.
    const ENDS: u32 = 0x0404_0010;

    impl RamBus {
        fn new(size: usize) -> Self {
            Self {
                ram: vec![0; size],
                stop: u64::MAX,
                pins: 0,
                written_at: 0,
                rdp_writes: 0..0,
                steady: 0,
            }
        }
        fn write_word(&mut self, phys: usize, word: u32) {
            self.ram[phys..phys + 4].copy_from_slice(&word.to_be_bytes());
        }
    }

    impl Bus for RamBus {
        fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
            let p = address as usize;
            if address == STEADY {
                return (self.steady, 0);
            }
            if address == MI_MASK {
                return (0, 0);
            }
            if address == ENDS {
                // It has ended by itself, and its interrupt came with that
                self.pins = 1;
                return (1, 0);
            }
            if p >= self.ram.len() {
                // A device whose next event is 100 cycles after a read of it
                self.stop = at + 100;
                return (0, 0);
            }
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
            (v, 0)
        }
        fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
            let p = address as usize;
            if address == MI_MASK {
                return 0;
            }
            if p >= self.ram.len() {
                // A device that takes its interrupt back, and that has its next event 100 cycles after a write to its first register
                self.written_at = at;
                if p & 4 == 0 {
                    self.stop = at + 100;
                } else {
                    self.pins = 0;
                }
                return 0;
            }
            match size {
                Size::Byte => self.ram[p] = value as u8,
                Size::Half => self.ram[p..p + 2].copy_from_slice(&(value as u16).to_be_bytes()),
                Size::Word => self.ram[p..p + 4].copy_from_slice(&(value as u32).to_be_bytes()),
                Size::Double => self.ram[p..p + 8].copy_from_slice(&value.to_be_bytes()),
            }
            0
        }
        fn write_masked(&mut self, _at: u64, address: u32, value: u64, mask: u8) -> u32 {
            let start = address as usize & !7;
            for (i, byte) in value.to_be_bytes().into_iter().enumerate() {
                if mask & 0x80 >> i != 0 {
                    self.ram[start + i] = byte;
                }
            }
            0
        }
        fn read_line(&mut self, _at: u64, address: u32, line: &mut [u32]) -> u32 {
            let base = address as usize;
            for (i, w) in line.iter_mut().enumerate() {
                let o = base + i * 4;
                *w = u32::from_be_bytes([
                    self.ram[o],
                    self.ram[o + 1],
                    self.ram[o + 2],
                    self.ram[o + 3],
                ]);
            }
            0
        }
        fn write_line(&mut self, _at: u64, address: u32, line: &[u32; 4]) -> u32 {
            let base = address as usize;
            for (i, &w) in line.iter().enumerate() {
                self.ram[base + i * 4..base + i * 4 + 4].copy_from_slice(&w.to_be_bytes());
            }
            0
        }
        fn stop_at(&self) -> u64 {
            self.stop
        }
        fn interrupts(&self) -> u8 {
            self.pins
        }
        fn fastmem_is_steady(&self, _at: u64, phys: u32) -> bool {
            phys == STEADY
        }
        fn fastmem_rdp_write_mask(&self) -> u64 {
            u64::from(!self.rdp_writes.is_empty())
        }
        fn fastmem_rdp_changes(&self) -> u64 {
            u64::from(self.rdp_writes.start) << 32 | u64::from(self.rdp_writes.end)
        }
        fn fastmem_rdp_writes(&self, phys: u32, len: u32) -> bool {
            phys < self.rdp_writes.end && self.rdp_writes.start < phys + len
        }
        fn fastmem_commit_dirty(&mut self, dirty_pages: &mut [u64; 32]) {
            *dirty_pages = [0; 32];
        }
        fn fastmem_rdram(&mut self) -> Option<(*mut u8, u32)> {
            Some((self.ram.as_mut_ptr(), self.ram.len() as u32))
        }
    }

    #[test]
    fn fastmem_lockstep_matches_lle_under_non_default_fcr31_rounding_mode() {
        let mut bus = RamBus::new(0x10000);
        // Program at KSEG0 0x8000_0000:
        //   0x00: ADD.S $f6, $f2, $f4  (0x4604_1180)
        //   0x04: BEQ $zero, $zero, 0x00 (self-loop, 0x1000_FFFF)
        //   0x08: NOP
        bus.write_word(0x00, 0x4604_1180);
        bus.write_word(0x04, 0x1000_FFFF);
        bus.write_word(0x08, 0x0000_0000);

        let mut cpu = Vr4300::new();
        cpu.set_system(12, 0x2400_0000); // CU1 enabled, ERL=0, FR=0
        // Set FCR31 RM = 3 (round toward -inf) via CTC1-equivalent state.
        // 1.0f (0x3F800000) + -1e-8f (0xB22BCC77): under RN gives 0x3F800000, under RM=3 gives 0x3F7FFFFF.
        cpu.set_float(2, u64::from(0x3F80_0000u32));
        cpu.set_float(4, u64::from(0xB22B_CC77u32));
        // Execute `CTC1 $t0, $31` first so FCR31.RM = 3.
        bus.write_word(0x00, 0x3408_0003); // ORI $t0, $zero, 3
        bus.write_word(0x04, 0x44C8_F800); // CTC1 $t0, $31
        bus.write_word(0x08, 0x4604_1180); // ADD.S $f6, $f2, $f4
        bus.write_word(0x0C, 0x1000_FFFF); // BEQ $zero, $zero, .
        bus.write_word(0x10, 0x0000_0000); // NOP
        cpu.set_pc(KSEG0_BASE);

        let mut jit = FastmemJit::new_lockstep().expect("lockstep jit");
        jit.run(&mut cpu, &mut bus, 40);
        assert_eq!(jit.lockstep_error(), None);
        assert!(jit.lockstep_checked_blocks() >= 2);
        assert_eq!(cpu.float(6) as u32, 0x3F7F_FFFF);
    }

    fn processor() -> Vr4300 {
        let mut cpu = Vr4300::new();
        cpu.set_system(12, 0x2400_0000);
        cpu.set_pc(KSEG0_BASE);
        cpu
    }

    /// The word of an instruction with an immediate.
    const fn immediate(op: u32, rs: u32, rt: u32, value: u16) -> u32 {
        op << 26 | rs << 21 | rt << 16 | value as u32
    }

    #[test]
    fn code_and_data_that_the_tlb_maps_follow_each_change_of_an_entry() {
        const NOP: u32 = 0;
        let mut bus = RamBus::new(0x10000);
        // The same virtual page is at 0x2000 and at 0x4000 in turn. Each has a function that adds its own number to $5, and what a word of
        // its page has to $6, and that has a branch and a jump inside of the page.
        for (at, number) in [(0x2000, 1), (0x4000, 0x100)] {
            let function = [
                immediate(0x0D, 0, 7, 2),      // ori $7, $0, 2
                immediate(0x09, 5, 5, number), // addiu $5, $5, number
                immediate(0x09, 7, 7, 0xFFFF), // addiu $7, $7, -1
                immediate(0x05, 7, 0, 0xFFFD), // bne $7, $0, -3
                NOP,
                immediate(0x23, 4, 8, 0x800), // lw $8, 0x800($4)
                0x00C8_3021,                  // addu $6, $6, $8
                immediate(0x2B, 4, 6, 0x804), // sw $6, 0x804($4)
                0x03E0_0008,                  // jr $31
                NOP,
            ];
            for (i, word) in function.into_iter().enumerate() {
                bus.write_word(at + i * 4, word);
            }
            bus.write_word(at + 0x800, u32::from(number) * 3);
        }
        let entry = |physical: u32| (physical >> 6 | 7) as u16;
        let main = [
            immediate(0x0F, 0, 4, 0x0010),        // lui $4, 0x0010
            0x4084_5000,                          // mtc0 $4, EntryHi
            0x4080_2800,                          // mtc0 $0, PageMask
            immediate(0x0D, 0, 3, 1),             // ori $3, $0, 1
            0x4083_1800,                          // mtc0 $3, EntryLo1
            immediate(0x0D, 0, 9, entry(0x2000)), // ori $9, $0, the first page
            immediate(0x0D, 0, 11, 6),            // ori $11, $0, 6
            0x4089_1000,                          // loop: mtc0 $9, EntryLo0
            NOP,
            NOP,
            0x4200_0002, // tlbwi
            NOP,
            NOP,
            0x0080_F809, // jalr $4
            NOP,
            immediate(0x0E, 9, 9, entry(0x2000) ^ entry(0x4000)), // xori: the other page
            immediate(0x09, 11, 11, 0xFFFF),                      // addiu $11, $11, -1
            immediate(0x05, 11, 0, 0xFFF5),                       // bne $11, $0, loop
            NOP,
            0x1000_FFFF, // beq $0, $0, .
            NOP,
        ];
        for (i, word) in main.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }

        let mut jit = FastmemJit::new().expect("jit");
        let mut cpu = processor();
        jit.run(&mut cpu, &mut bus, 20_000);
        assert_eq!(cpu.register(11), 0);
        assert_eq!(cpu.register(5), 3 * 2 * (1 + 0x100));
        assert_eq!(cpu.register(6), 3 * 3 * (1 + 0x100));
        // The sums that each page kept
        assert_eq!(bus.ram[0x2804..0x2808], (3 * 3 + 2 * 3 * 0x100_u32).to_be_bytes());
        assert_eq!(bus.ram[0x4804..0x4808], (3 * 3 + 3 * 3 * 0x100_u32).to_be_bytes());
        assert!(jit.counts().blocks_compiled < 30, "blocks are kept for both pages");
    }

    #[test]
    fn a_read_that_brings_the_next_stop_nearer_ends_the_run_there() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x0F, 0, 4, 0xA400), // lui $4, 0xA400
            immediate(0x23, 4, 8, 0),      // lw $8, 0($4)
            immediate(0x09, 5, 5, 1),      // addiu $5, $5, 1
            0x1000_FFFE,                   // beq $0, $0, the one before
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        let mut cpu = processor();
        FastmemJit::new().expect("jit").run(&mut cpu, &mut bus, 100_000);
        assert!(cpu.now() < bus.stop + 64, "{} after {}", cpu.now(), bus.stop);
    }

    #[test]
    fn passing_a_loop_that_waits_leaves_what_running_each_round_does() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x0D, 0, 5, 7),      // ori $5, $0, 7
            immediate(0x23, 4, 8, 0x100),  // lw $8, 0x100($4)
            immediate(0x0C, 8, 8, 1),      // andi $8, $8, 1
            immediate(0x04, 8, 0, 0xFFFD), // beq $8, $0, the load
            0,
            immediate(0x09, 5, 5, 1), // addiu $5, $5, 1
            0x1000_FFFF,              // beq $0, $0, .
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        let run = |bus: &mut RamBus, passes: bool| {
            let mut cpu = processor();
            cpu.set_register(4, KSEG0_BASE);
            cpu.pass_waits(passes);
            let mut jit = FastmemJit::new().expect("jit");
            let mut places = Vec::new();
            for (until, flag) in [(1001, 0), (1002, 0), (50_001, 1), (90_003, 1)] {
                bus.write_word(0x100, flag);
                jit.run(&mut cpu, bus, until);
                places.push((cpu.now(), cpu.instructions(), cpu.pc()));
            }
            (places, cpu.register(5), cpu.register(8), jit.counts().passed_instructions)
        };
        let (each, passed) = (run(&mut bus, false), run(&mut bus, true));
        assert_eq!((&each.0, each.1, each.2), (&passed.0, passed.1, passed.2));
        assert_eq!((each.1, each.2), (8, 1));
        assert_eq!(each.3, 0);
        assert!(passed.3 > 40_000);
    }

    #[test]
    fn an_interrupt_that_a_read_of_a_device_brings_comes_before_the_next_block() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x23, 4, 8, 0),      // lw $8, 0($4)
            immediate(0x04, 8, 0, 0xFFFE), // beq $8, $0, the load
            0,
            immediate(0x09, 0, 9, 1), // addiu $9, $0, 1
            0x1000_FFFF,              // beq $0, $0, .
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        bus.write_word(0x180, 0x1000_FFFF); // the handler: beq $0, $0, .
        // The first run links the blocks: one that is new is looked for with the pins as they are
        let mut jit = FastmemJit::new().expect("jit");
        for (status, came) in [(0x400, false), (0x401, true)] {
            bus.pins = 0;
            let mut cpu = processor();
            cpu.set_system(12, status);
            cpu.set_register(4, 0xFFFF_FFFF_A000_0000 | u64::from(ENDS));
            jit.run(&mut cpu, &mut bus, 2000);
            assert_eq!((cpu.register(8), cpu.register(9)), (1, u64::from(!came)));
            assert_eq!(cpu.pc() == KSEG0_BASE + 0x180, came);
        }
    }

    #[test]
    fn loads_and_stores_of_a_part_of_a_word_do_as_the_exact_processor_does() {
        // How they run: in the exact processor, in compiled code, and in the helper, as the RDP has drawn there
        let run = |way: usize, status: u64, op: u32, at: u16, register: u32| {
            let mut bus = RamBus::new(0x10000);
            let program = [
                immediate(op, 4, register, 0x100 + at),
                immediate(0x37, 4, 9, 0x100), // ld $9, 0x100($4)
                0x1000_FFFF,                  // beq $0, $0, .
                0,
            ];
            for (i, word) in program.into_iter().enumerate() {
                bus.write_word(i * 4, word);
            }
            bus.write_word(0x100, 0x8192_A3B4);
            bus.write_word(0x104, 0xC5D6_E7F8);
            bus.rdp_writes = if way == 2 { 0..0x1000 } else { 0..0 };
            let mut cpu = processor();
            cpu.set_system(12, status);
            cpu.set_register(4, KSEG0_BASE);
            cpu.set_register(register as usize, 0x0102_0304_F506_0708);
            if way == 0 {
                cpu.run(&mut bus, 1000);
            } else {
                let mut jit = FastmemJit::new().expect("jit");
                jit.run(&mut cpu, &mut bus, 100);
                assert_eq!(jit.counts().mem_slow_calls != 0, way == 2);
            }
            (cpu.register(register as usize), cpu.register(9))
        };
        // Addresses of 32 and of 64 bits
        for status in [0x2400_0000, 0x2400_0080] {
            // LDL, LDR, LWL, LWR, SWL, SDL, SDR and SWR
            for op in [0x1A, 0x1B, 0x22, 0x26, 0x2A, 0x2C, 0x2D, 0x2E] {
                // $29 has a host register of its own
                for (at, register) in (0..8).flat_map(|at| [(at, 8), (at, 29)]) {
                    let [exact, compiled, helped] =
                        [0, 1, 2].map(|way| run(way, status, op, at, register));
                    let what = format!("{status:x} {op:x} {at} {register}");
                    assert_eq!(exact, compiled, "{what}");
                    assert_eq!(exact, helped, "{what}");
                }
            }
        }
    }

    /// A loop of two blocks that adds `step` to a word, reads and writes the MI's mask, and leaves all registers as they were. It gives where
    /// the processor is and the word after two runs up to `until`, and how many instructions were passed.
    fn mask_loop(step: u16, passes: bool, until: u64) -> (Vec<(u64, u64, u64, u32)>, u64) {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x23, 4, 8, 0x100), // lw $8, 0x100($4)
            immediate(0x09, 8, 8, step),  // addiu $8, $8, step
            immediate(0x2B, 4, 8, 0x100), // sw $8, 0x100($4)
            0x1000_0001,                  // beq $0, $0, past the slot
            immediate(0x23, 5, 9, 0),     // lw $9, 0($5)
            immediate(0x09, 0, 8, 0),     // addiu $8, $0, 0
            immediate(0x2B, 5, 9, 0),     // sw $9, 0($5)
            0x1000_FFF8,                  // beq $0, $0, the start
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        let mut cpu = processor();
        cpu.set_register(4, KSEG0_BASE);
        cpu.set_register(5, 0xFFFF_FFFF_A000_0000 | u64::from(MI_MASK));
        cpu.pass_waits(passes);
        let mut jit = FastmemJit::new().expect("jit");
        let mut places = Vec::new();
        for until in [until, 2 * until] {
            jit.run(&mut cpu, &mut bus, until);
            let word = u32::from_be_bytes(bus.ram[0x100..0x104].try_into().unwrap());
            places.push((cpu.now(), cpu.instructions(), cpu.pc(), word));
        }
        (places, jit.counts().passed_instructions)
    }

    #[test]
    fn a_loop_of_blocks_that_writes_the_interrupt_mask_is_passed_and_ends_where_running_it_does() {
        for until in 20_000..20_024 {
            let (each, passed) = (mask_loop(0, false, until), mask_loop(0, true, until));
            assert_eq!(each.0, passed.0);
            assert_eq!(each.1, 0);
            assert!(passed.1 > 10_000, "{}", passed.1);
        }
    }

    #[test]
    fn a_loop_of_blocks_that_changes_memory_before_it_reads_the_interrupt_mask_is_not_passed() {
        let (each, passed) = (mask_loop(1, false, 20_000), mask_loop(1, true, 20_000));
        assert_eq!(each.0, passed.0);
        assert_eq!(passed.1, 0);
        assert!(each.0[1].3 > 1000);
    }

    #[test]
    fn a_block_takes_the_time_of_each_kind_of_instruction_in_it() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x09, 0, 5, 7),     // addiu $5, $0, 7
            immediate(0x23, 4, 8, 0x100), // lw $8, 0x100($4)
            immediate(0x2B, 4, 8, 0x104), // sw $8, 0x104($4)
            0x00A8_0018,                  // mult $5, $8
            0x1000_0002,                  // beq $0, $0, past the next two
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        let mut cpu = processor();
        cpu.set_register(4, KSEG0_BASE);
        let mut jit = FastmemJit::new().expect("jit");
        jit.run(&mut cpu, &mut bus, 1);
        assert_eq!((cpu.now(), cpu.instructions()), (1 + 3 + 4 + 5 + 2 + 1, 6));
    }

    #[test]
    fn a_loop_that_waits_for_a_steady_device_is_passed_and_ends_where_running_it_does() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x23, 4, 8, 0),      // lw $8, 0($4)
            immediate(0x04, 8, 0, 0xFFFE), // beq $8, $0, the load
            0,
            immediate(0x09, 5, 5, 1), // addiu $5, $5, 1
            0x1000_FFFF,              // beq $0, $0, .
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        for until in 5000..5012 {
            let mut run = |passes: bool| {
                let mut cpu = processor();
                cpu.set_register(4, 0xFFFF_FFFF_A000_0000 | u64::from(STEADY));
                cpu.pass_waits(passes);
                let mut jit = FastmemJit::new().expect("jit");
                let mut places = Vec::new();
                for (until, answer) in [(until, 0), (2 * until, 1)] {
                    bus.steady = answer;
                    jit.run(&mut cpu, &mut bus, until);
                    places.push((cpu.now(), cpu.instructions(), cpu.pc(), cpu.register(5)));
                }
                (places, jit.counts().mem_slow_calls)
            };
            let (each, passed) = (run(false), run(true));
            assert_eq!(each.0, passed.0);
            assert!(passed.1 < 5 && each.1 > 500, "{} and {}", passed.1, each.1);
        }
    }

    #[test]
    fn a_loop_that_reads_a_device_is_not_passed() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x23, 4, 8, 0),      // lw $8, 0($4)
            immediate(0x04, 8, 0, 0xFFFE), // beq $8, $0, the load
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        let mut cpu = processor();
        cpu.set_register(4, 0xFFFF_FFFF_A400_0000);
        let mut jit = FastmemJit::new().expect("jit");
        jit.run(&mut cpu, &mut bus, 10_000);
        assert!(jit.counts().mem_slow_calls > 0);
        assert_eq!(jit.counts().passed_instructions, 0);
    }

    #[test]
    fn an_interrupt_that_comes_between_two_runs_is_taken_at_once_and_compiled_code_handles_it() {
        let mut bus = RamBus::new(0x10000);
        let main = [
            immediate(0x0F, 0, 4, 0xA400), // lui $4, 0xA400
            immediate(0x0F, 0, 9, 0x2400), // lui $9, 0x2400
            immediate(0x0D, 9, 9, 0x0401), // ori $9, $9, 0x0401
            0x4089_6000,                   // mtc0 $9, Status
            immediate(0x2B, 4, 0, 0),      // sw $0, 0($4)
            0x1000_FFFF,                   // beq $0, $0, .
            0,
        ];
        let handler = [
            immediate(0x09, 5, 5, 1), // addiu $5, $5, 1
            0x4006_6800,              // mfc0 $6, Cause
            0x4007_7000,              // mfc0 $7, EPC
            immediate(0x2B, 4, 0, 4), // sw $0, 4($4)
            0x4008_6800,              // mfc0 $8, Cause
            0x400A_6000,              // mfc0 $10, Status
            0x4200_0018,              // eret
        ];
        for (at, words) in [(0, &main[..]), (0x180, &handler[..])] {
            for (i, &word) in words.iter().enumerate() {
                bus.write_word(at + i * 4, word);
            }
        }
        let mut cpu = processor();
        let mut jit = FastmemJit::new().expect("jit");
        // The write brings the first stop nearer than it was when the block began
        bus.stop = 5000;
        jit.run(&mut cpu, &mut bus, u64::MAX);
        let first = cpu.now();
        assert!(first < 200, "it stopped at {first}");
        (bus.pins, bus.stop) = (1, 5000);
        jit.run(&mut cpu, &mut bus, u64::MAX);
        assert_eq!(cpu.register(5), 1);
        assert_eq!(cpu.register(6) & 0xFF7C, 0x400);
        assert_eq!(cpu.register(7), KSEG0_BASE + 5 * 4);
        assert_eq!(cpu.register(8) & 0xFF7C, 0);
        assert_eq!(cpu.register(10) & 3, 3);
        assert_eq!(cpu.system(12) & 3, 1);
        assert_eq!(cpu.pc(), KSEG0_BASE + 5 * 4);
        assert!(bus.written_at < first + 50, "{} after {first}", bus.written_at);
        assert_eq!(jit.counts().interp_steps, 0);
    }

    #[test]
    fn code_that_was_written_before_an_access_to_a_device_is_dropped_by_the_next_cache_instruction()
    {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x0F, 0, 4, 0xA400),    // lui $4, 0xA400
            immediate(0x0F, 0, 5, 0x8000),    // lui $5, 0x8000
            immediate(0x0F, 0, 6, 0x2407),    // lui $6, 0x2407
            immediate(0x0D, 6, 6, 2),         // ori $6, $6, 2
            0x0C00_0400,                      // jal 0x1000
            0,                                //
            immediate(0x2B, 5, 6, 0x1000),    // sw $6, 0x1000($5): addiu $7, $0, 2
            immediate(0x2B, 4, 0, 4),         // sw $0, 4($4)
            immediate(0x2F, 5, 0x00, 0),      // cache Index_Invalidate_I, 0($5)
            immediate(0x2F, 5, 0x00, 0x1000), // cache Index_Invalidate_I, 0x1000($5)
            0x0C00_0400,                      // jal 0x1000
            0,
            0x1000_FFFF, // beq $0, $0, .
            0,
        ];
        for (i, &word) in program.iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        bus.write_word(0x1000, 0x2407_0001); // addiu $7, $0, 1
        bus.write_word(0x1004, 0x03E0_0008); // jr $31
        let mut cpu = processor();
        let mut jit = FastmemJit::new().expect("jit");
        jit.run(&mut cpu, &mut bus, 2000);
        assert_eq!(cpu.register(7), 2);
    }

    /// A program calls a function, writes to it, does `cache` at `cache_at`, and calls it again. This is what each call gave.
    fn calls_around_a_write_to_code(
        way: usize,
        store: (u32, u16, u64),
        store_at: u64,
        cache: Option<u32>,
        cache_at: u64,
    ) -> (u64, u64) {
        let (op, offset, value) = store;
        let mut bus = RamBus::new(0x10000);
        let program = [
            0x4200_0002, // tlbwi
            0,
            0,
            0x0C00_0400, // jal 0x1000
            0,
            0x00E0_6025,                                      // or $12, $7, $0
            immediate(op, 5, 6, offset),                      // the store of $6 at $5
            immediate(0x2F, 10, 0x19, 0),                     // cache Hit_Write_Back_D, 0($10)
            cache.map_or(0, |op| immediate(0x2F, 11, op, 0)), // cache op, 0($11)
            0x0C00_0400,                                      // jal 0x1000
            0,
            0x1000_FFFF, // beq $0, $0, .
            0,
        ];
        for (i, word) in program.into_iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        bus.write_word(0x1000, 0x2407_0001); // addiu $7, $0, 1
        bus.write_word(0x1004, 0x03E0_0008); // jr $31
        bus.rdp_writes = if way == 2 { 0..0x10000 } else { 0..0 };
        let mut cpu = processor();
        // The page at 0x0010_1000 is the function's
        for (register, value) in [(0, 0), (2, 1), (3, 0x1000 >> 6 | 7), (5, 0), (10, 0x0010_0000)] {
            cpu.set_system(register, value);
        }
        cpu.set_register(5, store_at);
        cpu.set_register(6, value);
        cpu.set_register(10, KSEG0_BASE + 0x1000);
        cpu.set_register(11, cache_at);
        if way == 0 {
            cpu.run(&mut bus, 5000);
        } else {
            FastmemJit::new().expect("jit").run(&mut cpu, &mut bus, 5000);
        }
        assert!((11 * 4..=12 * 4).contains(&(cpu.pc() - KSEG0_BASE)), "the program has ended");
        (cpu.register(12), cpu.register(7))
    }

    #[test]
    fn code_that_any_store_changes_runs_after_each_cache_instruction_that_drops_it() {
        const KSEG1: u64 = 0xFFFF_FFFF_A000_1000;
        const MAPPED: u64 = 0x0010_1000;
        const KSEG0: u64 = KSEG0_BASE + 0x1000;
        // The function gives 2 after these, or 0x101. The last four leave a part of the word as it was.
        let stores = [
            ((0x2B, 0, 0x2407_0002), 2),           // SW
            ((0x3F, 0, 0x2407_0002_03E0_0008), 2), // SD
            ((0x29, 2, 0x0002), 2),                // SH
            ((0x28, 3, 0x02), 2),                  // SB
            ((0x2A, 1, 0x0700_0200), 2),           // SWL
            ((0x2E, 2, 0x0024_0701), 0x101),       // SWR
            ((0x2C, 1, 0x0700_0203_E000_0800), 2), // SDL
            ((0x2D, 2, 0x0024_0701), 0x101),       // SDR
        ];
        // Index_Invalidate_I, Index_Store_Tag_I, Hit_Invalidate_I and Fill_I
        let caches = [Some(0x00), Some(0x08), Some(0x10), Some(0x14)];
        for (store, new) in stores {
            for store_at in [KSEG0, KSEG1, MAPPED] {
                for cache_at in [KSEG0, MAPPED] {
                    // In the exact processor, in compiled code, and through the helper
                    for way in 0..3 {
                        let run = |cache| {
                            calls_around_a_write_to_code(way, store, store_at, cache, cache_at)
                        };
                        let what = format!("{store:x?} {store_at:x} {cache_at:x} {way}");
                        for cache in caches {
                            assert_eq!(run(cache), (1, new), "{what} {cache:x?}");
                        }
                        assert_eq!(
                            run(None),
                            (1, 1),
                            "{what}: the instruction cache has the old code"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn only_pages_that_the_rdp_will_write_are_asked_for_at_each_access() {
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x0F, 0, 5, 0x8000),       // lui $5, 0x8000
            immediate(0x09, 0, 6, 100),          // addiu $6, $0, 100
            immediate(0x23, 5, 7, 0x3000),       // lw $7, 0x3000($5)
            immediate(0x09, 6, 6, -1i16 as u16), // addiu $6, $6, -1
            0x14C0_FFFD,                         // bne $6, $0, the lw
            0,
            0x1000_FFFF, // beq $0, $0, .
            0,
        ];
        for (i, &word) in program.iter().enumerate() {
            bus.write_word(i * 4, word);
        }
        for (writes, calls) in [(0x4000..0x5000, 1), (0x3800..0x5000, 100)] {
            bus.rdp_writes = writes;
            let mut cpu = processor();
            let mut jit = FastmemJit::new().expect("jit");
            jit.run(&mut cpu, &mut bus, 5000);
            assert_eq!(cpu.register(6), 0);
            assert_eq!(jit.counts().mem_slow_calls, calls);
        }
    }

    #[test]
    fn cpu_written_code_page_is_invalidated_at_next_run_boundary() {
        // Simulates a game (e.g. Konami/Hudson overlay decompressor) overwriting compiled code via
        // CPU stores without issuing `CACHE Index_Invalidate_I` before the next RCP run boundary.
        let mut bus = RamBus::new(0x10000);
        let program = [
            immediate(0x0F, 0, 5, 0x8000), // lui $5, 0x8000
            immediate(0x0F, 0, 6, 0x2407), // lui $6, 0x2407
            immediate(0x0D, 6, 6, 2),      // ori $6, $6, 2 (addiu $7, $0, 2)
            0x0C00_0400,                   // jal 0x1000 -> sets $7 = 1
            0,
            immediate(0x2B, 5, 6, 0x1000), // sw $6, 0x1000($5) (no CACHE op!)
            0x0C00_0400, // jal 0x1000 (on second run after stop -> must see $7 = 2)
            0,
            0x1000_FFFF,
            0,
        ];
        for (i, &w) in program.iter().enumerate() {
            bus.write_word(i * 4, w);
        }
        bus.write_word(0x1000, 0x2407_0001); // addiu $7, $0, 1
        bus.write_word(0x1004, 0x03E0_0008); // jr $31

        let mut cpu = processor();
        let mut jit = FastmemJit::new().expect("jit");
        // Stop right after the store (before the second JAL) so the second run starts at a new boundary.
        bus.stop = 1000;
        // Put the second JAL after a 50-iteration loop so run 1 ends after the store and before the second JAL.
        bus.write_word(6 * 4, immediate(0x09, 8, 8, 1)); // addiu $8, $8, 1
        bus.write_word(7 * 4, immediate(0x09, 0, 9, 50)); // addiu $9, $0, 50
        bus.write_word(8 * 4, 0x1509_FFFD); // bne $8, $9, -3
        bus.write_word(9 * 4, 0);
        bus.write_word(10 * 4, 0x0C00_0400); // jal 0x1000
        bus.write_word(11 * 4, 0);
        bus.write_word(12 * 4, 0x1000_FFFF);
        bus.write_word(13 * 4, 0);

        jit.run(&mut cpu, &mut bus, 80);
        assert_eq!(cpu.register(7), 1);
        jit.run(&mut cpu, &mut bus, 1000);
        assert_eq!(cpu.register(7), 2);
    }

    #[test]
    fn tlb_mapped_block_calling_kseg0_preserves_code_map_and_links_correctly() {
        let mut bus = RamBus::new(0x10000);
        // Main at KSEG0 0x0000: map TLB page 0x0010_1000 -> phys 0x2000, jump into 0x0010_1000 twice.
        let main = [
            0x4200_0002, // tlbwi
            0,
            0,
            immediate(0x0F, 0, 4, 0x0010), // lui $4, 0x0010
            immediate(0x0D, 4, 4, 0x1000), // ori $4, $4, 0x1000
            0x0080_F809,                   // jalr $31, $4 -> mapped 0x0010_1000
            0,
            0x0080_F809, // jalr $31, $4 again -> must still hit mapped 0x0010_1000
            0,
            0x1000_FFFF,
            0,
        ];
        for (i, &w) in main.iter().enumerate() {
            bus.write_word(i * 4, w);
        }
        // Mapped block at VA 0x7FFF_FFE8 -> phys 0x2FE8 branching into KSEG0 0x8000_1000:
        // has `page = Some(...)` while `target_phys < rdram_size` (KSEG0 key with upper 32 bits == 0).
        bus.write_word(0x2FE8, 0x03E0_8025); // or $16, $31, $0
        bus.write_word(0x2FEC, immediate(0x04, 0, 0, 0x0404)); // beq $0, $0, +0x1010 -> 0x8000_1000
        bus.write_word(0x2FF0, 0x24E7_0001); // delay slot: addiu $7, $7, 1
        // KSEG0 0x8000_1000: addiu $7, $7, 10; jr $16; nop
        bus.write_word(0x1000, 0x24E7_000A);
        bus.write_word(0x1004, 0x0200_0008); // jr $16
        bus.write_word(0x1008, 0);

        // Update main to jump to VA 0x7FFF_FFE8 (mapped by TLB page 0x7FFF_E000 / 0x7FFF_F000 -> odd page phys 0x2000).
        bus.write_word(3 * 4, immediate(0x0F, 0, 4, 0x7FFF));
        bus.write_word(4 * 4, immediate(0x0D, 4, 4, 0xFFE8));

        let mut cpu = processor();
        for (reg, val) in [(0, 0), (2, 1), (3, 0x2000 >> 6 | 7), (5, 0), (10, 0x7FFF_E000)] {
            cpu.set_system(reg, val);
        }
        let mut jit = FastmemJit::new().expect("jit");
        jit.run(&mut cpu, &mut bus, 2000);
        // Each call adds 1 (in mapped delay slot) + 10 (at KSEG0 0x8000_1000) = 11; two calls = 22.
        assert_eq!(cpu.register(7), 22);
    }

    #[test]
    fn set_count_per_op_scales_compiled_block_cycles() {
        let mut bus = RamBus::new(0x10000);
        // Tight ALU loop (not a wait loop because $5 increments every iteration).
        let program = [
            immediate(0x09, 5, 5, 1), // addiu $5, $5, 1
            0x14A0_FFFE,              // bne $5, $0, -2
            0,                        // nop
        ];
        for (i, &w) in program.iter().enumerate() {
            bus.write_word(i * 4, w);
        }

        let run_with_cpo = |cpo: u32| {
            let mut b = RamBus::new(0x10000);
            b.ram.copy_from_slice(&bus.ram);
            let mut cpu = processor();
            let mut jit = FastmemJit::new().expect("jit");
            jit.set_count_per_op(cpo);
            jit.run(&mut cpu, &mut b, 1000);
            cpu.register(5)
        };
        let iters_cpo2 = run_with_cpo(2);
        let iters_cpo4 = run_with_cpo(4);
        assert!(
            iters_cpo4 * 3 < iters_cpo2 * 2,
            "cpo=4 ({iters_cpo4} iters) must run roughly half as fast as cpo=2 ({iters_cpo2} iters)"
        );
    }
}
