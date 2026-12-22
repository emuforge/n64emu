//! **N64 RSP High-Level Emulation (`n64-rsp-hle`).**
//!
//! Intercepts standard libultra `OSTask` submissions (`DMEM[0xFC0..0x1000]`) when the VR4300 unhalts
//! the RSP, runs recognized audio (ABI1/ABI2) and graphics (Fast3D/F3DEX/F3DEX2) microcodes natively
//! in Rust, and emits authentic 64-bit RDP commands directly to `RealRdp`. Any unrecognized or custom
//! microcode transparently returns [`TaskOutcome::Fallback`] so the LLE RSP runs it bit-exactly.

#![forbid(unsafe_code)]

pub mod audio;
pub mod compare;
mod diddy;
mod gfx;
mod gfx_setup;
mod point_light;
pub mod probe;
mod s2dex;
mod sprite2d;

pub use gfx_setup::Gbi2Rev;
pub use s2dex::Rev as S2dexRev;
use std::collections::HashMap;

/// `OSTask` header parsed from `DMEM[0xFC0..0x1000]` (64 bytes, big-endian).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OsTask {
    /// Task type: `1` = Gfx (`M_GFXTASK`), `2` = Audio (`M_AUDTASK`), `4` = JPEG (`M_JPEGTASK`).
    pub task_type: u32,
    /// Task flags (bit 0 = `OS_TASK_YIELDED`, bit 1 = `OS_TASK_DP_WAIT`, bit 2 = `OS_TASK_LOADABLE`).
    pub flags: u32,
    /// Physical address of boot microcode in RDRAM.
    pub ucode_boot: u32,
    /// Byte length of boot microcode.
    pub ucode_boot_size: u32,
    /// Physical address of task microcode text in RDRAM.
    pub ucode: u32,
    /// Byte length of task microcode text.
    pub ucode_size: u32,
    /// Physical address of task microcode data in RDRAM.
    pub ucode_data: u32,
    /// Byte length of task microcode data.
    pub ucode_data_size: u32,
    /// Physical address of DRAM matrix stack.
    pub dram_stack: u32,
    /// Byte length of DRAM matrix stack.
    pub dram_stack_size: u32,
    /// Physical address of RDP output FIFO buffer (`0` for XBUS).
    pub output_buff: u32,
    /// Physical end address of RDP output FIFO buffer.
    pub output_buff_size: u32,
    /// Physical address of display list or audio command list in RDRAM.
    pub data_ptr: u32,
    /// Byte length of display list or audio command list.
    pub data_size: u32,
    /// Physical address of yield save buffer in RDRAM.
    pub yield_data_ptr: u32,
    /// Byte length of yield save buffer.
    pub yield_data_size: u32,
}

impl OsTask {
    /// Parses a 64-byte big-endian `OSTask` header from `DMEM[0xFC0..0x1000]`.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; 64]) -> Self {
        let w = |i: usize| -> u32 {
            u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])
        };
        Self {
            task_type: w(0x00),
            flags: w(0x04),
            ucode_boot: w(0x08),
            ucode_boot_size: w(0x0C),
            ucode: w(0x10),
            ucode_size: w(0x14),
            ucode_data: w(0x18),
            ucode_data_size: w(0x1C),
            dram_stack: w(0x20),
            dram_stack_size: w(0x24),
            output_buff: w(0x28),
            output_buff_size: w(0x2C),
            data_ptr: w(0x30),
            data_size: w(0x34),
            yield_data_ptr: w(0x38),
            yield_data_size: w(0x3C),
        }
    }
}

/// Bus interface exposed by `n64emu-core` to `n64-rsp-hle`.
pub trait HleBus {
    /// Reads bytes from physical RDRAM (masked to RDRAM size).
    fn rdram_read(&mut self, addr: u32, dst: &mut [u8]);
    /// Writes bytes to physical RDRAM (masked to RDRAM size).
    fn rdram_write(&mut self, addr: u32, src: &[u8]);
    /// Emits a single complete 64-bit RDP command (1 to 22 `u64` words) directly into `RealRdp`.
    fn emit_rdp(&mut self, words: &[u64]);
    /// Emits a batch of complete 64-bit RDP commands packed in `words` with per-command word
    /// counts in `lens`. Implementations that buffer commands can override this for bulk copying.
    #[inline]
    fn emit_rdp_batch(&mut self, words: &[u64], lens: &[u8]) {
        let mut off = 0usize;
        for &len in lens {
            let n = usize::from(len);
            self.emit_rdp(&words[off..off + n]);
            off += n;
        }
    }
    /// Returns a direct read-only slice of contiguous physical RDRAM when available, allowing
    /// HLE microcodes to read display lists, vertices, matrices, and audio command lists without
    /// intermediate copies.
    #[inline]
    fn rdram_slice(&mut self) -> Option<&[u8]> {
        None
    }
    /// Flushes batched RDP commands and raises `MI_INTR_DP` (called on RDP `SyncFull` `0x29`).
    fn rdp_full_sync(&mut self);

    /// Reads a big-endian `u32` from physical RDRAM.
    #[inline(always)]
    fn read_u32(&mut self, addr: u32) -> u32 {
        if let Some(mem) = self.rdram_slice() {
            let s = addr as usize;
            if let Some(chunk) = mem.get(s..s + 4) {
                return u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
        }
        let mut b = [0u8; 4];
        self.rdram_read(addr, &mut b);
        u32::from_be_bytes(b)
    }

    /// Reads a big-endian `u64` from physical RDRAM.
    #[inline(always)]
    fn read_u64(&mut self, addr: u32) -> u64 {
        if let Some(mem) = self.rdram_slice() {
            let s = addr as usize;
            if let Some(chunk) = mem.get(s..s + 8) {
                return u64::from_be_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
            }
        }
        let mut b = [0u8; 8];
        self.rdram_read(addr, &mut b);
        u64::from_be_bytes(b)
    }
}

/// Outcome of attempting to execute an RSP task via HLE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskOutcome {
    /// The task completed natively via HLE; leave RSP halted, set `TASKDONE`, and raise `SP_INTR`.
    Handled,
    /// Unrecognized microcode or non-HLE task; let LLE RSP execute it bit-exactly.
    Fallback,
}

/// Recognized microcode family for an `OSTask`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UcodeKind {
    /// Audio ABI 1 (`aspMain`: SM64, Wave Race, Pilotwings).
    AudioAbi1,
    /// Audio ABI 1 with signed 16.16 linear envelope ramps (Blast Corps, Diddy Kong Racing, GoldenEye 007).
    AudioAbi1Linear,
    /// Audio ABI 2 (`n_aspMain`: Banjo-Kazooie, DK64).
    AudioAbi2,
    /// Audio ABI 2 as Rare had it later (Donkey Kong 64, Perfect Dark, Banjo-Tooie): the gains' lowest bits turn a side over.
    AudioAbi2Surround,
    /// Early Nintendo EAD Audio ABI (`Mario Kart 64`).
    AudioEadEarly,
    /// Star Fox 64's: the commands of the early one, with the resampler and the envelopes of the later ones.
    AudioEadMiddle,
    /// 1080 Snowboarding's: the later one, with a filter that takes its taps as they are.
    AudioEad1080,
    /// Later Nintendo EAD Audio ABI (`F-Zero X`, `Ocarina of Time`, `Majora's Mask`, `Yoshi's Story`, `Pokemon Stadium 2`).
    AudioEad,
    /// Graphics Fast3D (GBI 0: SM64, MK64, Pilotwings).
    GfxFast3D,
    /// Graphics Rare Fast3D variant with `G_TRI4` on opcode `0xB1` (GoldenEye 007).
    GfxF3dGoldenEye,
    /// Graphics Fast3D of Perfect Dark: GoldenEye's with short vertices and a table of colours.
    GfxF3dPerfectDark,
    /// Graphics of Diddy Kong Racing: Fast3D with its own matrices, vertices and triangles.
    GfxF3dDiddy,
    /// Graphics of Jet Force Gemini and Mickey's Speedway USA, made from Diddy Kong Racing's.
    GfxF3dJet,
    /// Graphics Wave Race 64 `F3DWRUS` (Fast3D variant with 32-vertex cache, stride-5 indices, and `G_QUAD`).
    GfxF3dWrus,
    /// Graphics F3DEX (GBI 1: Star Fox 64, Banjo-Kazooie, DKR, Mario Kart 64 variants).
    GfxF3dex,
    /// Graphics F3DEX 0.9x (Mario Kart 64), whose `0xB4` and `0xB5` differ from 1.x.
    GfxF3dexEarly,
    /// Graphics F3DEX with near-plane clipping disabled (`.NoN` variants).
    GfxF3dexNoN,
    /// Graphics F3DLX / F3DLP (GBI 1 non-subpixel microcodes with `G_CLIPPING` support).
    GfxF3dlx,
    /// Graphics F3DLX.NoN (GBI 1 non-subpixel microcodes with near-plane clipping disabled).
    GfxF3dlxNoN,
    /// Graphics F3DLX.Rej of GBI 1: triangles are rejected, not clipped, and `G_CULL_FRONT` is ignored.
    GfxF3dexRej,
    /// Graphics F3DLP.Rej of GBI 1: as F3DLX.Rej, with textures without perspective.
    GfxF3dlpRej,
    /// Graphics F3DEX2 (GBI 2: Ocarina of Time, Majora's Mask, Paper Mario, Smash Bros).
    GfxF3dex2(Gbi2Rev),
    /// F3DEX 2.04H, whose `G_SPECIAL_1` makes the combined matrix.
    GfxF3dex2V204H,
    /// Graphics F3DEX2 with near-plane clipping disabled (`.NoN` variants).
    GfxF3dex2NoN(Gbi2Rev),
    /// Graphics F3DEX.Rej 2.0x: triangles are rejected, not clipped.
    GfxF3dex2Rej(Gbi2Rev),
    /// Graphics F3DLX.Rej 2.0x: as F3DEX.Rej, with heights in whole lines.
    GfxF3dlx2Rej(Gbi2Rev),
    /// Graphics F3DFLX.Rej (F-Zero X): as F3DLX.Rej, with an alpha that a table gives.
    GfxF3dflx2Rej(Gbi2Rev),
    /// Graphics F3DEXBG.NoN 2.08 (Conker's Bad Fur Day): F3DEX.NoN with a command for four triangles.
    GfxF3dexBgNoN,
    /// The microcode with the banner of F3DEX.NoN 2.08 that Conker's Bad Fur Day draws figures with.
    GfxF3dexNoNConker,
    /// Graphics S2DEX (backgrounds and sprites; 1.0x with GBI 1, 2.0x with GBI 2).
    GfxS2dex(S2dexRev),
    /// Graphics L3DEX 1.x (F3DEX for lines). A list that draws is left to the LLE RSP.
    GfxL3dex,
    /// Graphics L3DEX 2.0x (GBI 2).
    GfxL3dex2,
    /// Unrecognized microcode (fall back to LLE RSP).
    Unknown,
}

/// Diagnostic counters for [`RspHle`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HleCounts {
    /// Audio tasks executed natively via HLE.
    pub audio_tasks: u64,
    /// Graphics tasks executed natively via HLE.
    pub gfx_tasks: u64,
    /// Tasks passed through to LLE RSP.
    pub fallback_tasks: u64,
    /// Total 64-bit RDP commands emitted by Graphics HLE.
    pub rdp_cmds: u64,
    /// First unknown GBI opcode seen (0 if none), plus count of unknown GBI ops skipped.
    pub unknown_gfx_ops: u64,
    /// Last unknown GBI opcode seen.
    pub last_unknown_gfx_op: u8,
}

/// Recorded signature of a seen microcode (for diagnostics and identification).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenUcode {
    /// `OSTask::task_type`.
    pub task_type: u32,
    /// FNV-1a hash of the first 2048 bytes of `ucode_data`.
    pub data_hash: u32,
    /// FNV-1a hash of the first 4096 bytes of `ucode`.
    pub code_hash: u32,
    /// Printable ASCII banner found in `ucode_data`, if any.
    pub banner: String,
    /// Classified microcode family.
    pub kind: UcodeKind,
}

/// Fast single-slot microcode cache entry avoiding full 4 KiB re-hashing on steady-state tasks.
#[derive(Clone, Copy, Debug, Default)]
struct FastUcodeSlot {
    code_addr: u32,
    code_len: u32,
    data_addr: u32,
    sig: u64,
    sig_2k: u64,
    kind: Option<UcodeKind>,
}

/// Persistent RSP HLE engine (holds audio/graphics microcode state and microcode ID cache).
#[derive(Debug, Default)]
pub struct RspHle {
    /// Persistent audio HLE scratch & ADPCM codebook state.
    pub audio: audio::AudioState,
    /// Persistent graphics HLE state.
    pub gfx: gfx::GfxState,
    /// Cached microcode classification keyed by `(task_type, ucode_addr, code_hash)`.
    cache: HashMap<(u32, u32, u32, u32), UcodeKind>,
    /// 1-entry fast caches for steady-state Gfx (`[0]`) and Audio (`[1]`) tasks.
    fast_slots: [FastUcodeSlot; 2],
    /// Unique microcodes observed during this session (capped at 32 entries).
    seen: Vec<SeenUcode>,
    /// Execution counters.
    pub counts: HleCounts,
}

impl RspHle {
    /// Creates a new RSP HLE engine.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets transient state (e.g. on savestate load or reset).
    pub fn reset(&mut self) {
        self.audio = audio::AudioState::default();
        self.gfx = gfx::GfxState::default();
        self.cache.clear();
        self.fast_slots = [FastUcodeSlot::default(); 2];
    }

    /// Attempts to execute the `OSTask` currently staged in `DMEM[0xFC0..0x1000]`.
    pub fn try_execute<B: HleBus>(&mut self, task: &OsTask, bus: &mut B) -> TaskOutcome {
        self.try_execute_with_kind(task, bus).0
    }

    /// Attempts to execute the `OSTask` currently staged in `DMEM[0xFC0..0x1000]` and also
    /// returns the classified [`UcodeKind`].
    pub fn try_execute_with_kind<B: HleBus>(
        &mut self,
        task: &OsTask,
        bus: &mut B,
    ) -> (TaskOutcome, UcodeKind) {
        // Only intercept standard Gfx (1) and Audio (2) tasks with plausible RDRAM pointers.
        if !matches!(task.task_type, 1 | 2) || task.data_ptr == 0 || task.ucode == 0 {
            self.counts.fallback_tasks += 1;
            return (TaskOutcome::Fallback, UcodeKind::Unknown);
        }
        // Basic sanity check on pointers (physical RDRAM is <= 8 MiB).
        let ucode_data_addr = task.ucode_data & 0x1FFF_FFFF;
        let ucode_addr = task.ucode & 0x1FFF_FFFF;
        if ucode_data_addr >= (8 << 20) || ucode_addr >= (8 << 20) {
            self.counts.fallback_tasks += 1;
            return (TaskOutcome::Fallback, UcodeKind::Unknown);
        }

        // A graphics task that goes on after a yield has the exact RSP's memory as its data.
        if task.task_type == 1 && task.flags & 1 != 0 {
            self.counts.fallback_tasks += 1;
            return (TaskOutcome::Fallback, UcodeKind::Unknown);
        }

        let kind = self.identify(task, bus);
        let handled = match kind {
            UcodeKind::AudioAbi1
            | UcodeKind::AudioAbi1Linear
            | UcodeKind::AudioAbi2
            | UcodeKind::AudioAbi2Surround
            | UcodeKind::AudioEadMiddle
            | UcodeKind::AudioEad1080
            | UcodeKind::AudioEadEarly
            | UcodeKind::AudioEad => audio::run(kind, &mut self.audio, task, bus),
            UcodeKind::Unknown => false,
            _ => gfx::run(&mut self.gfx, kind, task, bus, &mut self.counts),
        };

        if handled {
            match task.task_type {
                1 => self.counts.gfx_tasks += 1,
                2 => self.counts.audio_tasks += 1,
                _ => {}
            }
            (TaskOutcome::Handled, kind)
        } else {
            self.counts.fallback_tasks += 1;
            (TaskOutcome::Fallback, kind)
        }
    }

    /// Formats a one-line developer diagnostic report.
    #[must_use]
    pub fn report(&self) -> String {
        let mut out = format!(
            "rsp_hle audio {} gfx {} fallback {} rdp_cmds {} unk_gfx {} last_unk {:02x}\n",
            self.counts.audio_tasks,
            self.counts.gfx_tasks,
            self.counts.fallback_tasks,
            self.counts.rdp_cmds,
            self.counts.unknown_gfx_ops,
            self.counts.last_unknown_gfx_op,
        );
        for s in &self.seen {
            out.push_str(&format!(
                "rsp_hle_ucode type {} kind {:?} data_hash {:08x} code_hash {:08x} banner {:?}\n",
                s.task_type, s.kind, s.data_hash, s.code_hash, s.banner
            ));
        }
        out
    }

    /// **For developers:** a task's banner and the hash of its code, as [`SeenUcode`] has them.
    pub fn signature<B: HleBus>(task: &OsTask, bus: &mut B) -> (String, u32) {
        let mut code = vec![0u8; (task.ucode_size as usize).clamp(64, 4096)];
        bus.rdram_read(task.ucode & 0x1FFF_FFFF, &mut code);
        let mut data = vec![0u8; (task.ucode_data_size as usize).clamp(64, 2048)];
        bus.rdram_read(task.ucode_data & 0x1FFF_FFFF, &mut data);
        (extract_banner(&data), fnv1a_32(&code))
    }

    fn identify<B: HleBus>(&mut self, task: &OsTask, bus: &mut B) -> UcodeKind {
        let code_addr = task.ucode & 0x1FFF_FFFF;
        let code_len = (task.ucode_size as usize).clamp(64, 4096);
        let data_addr = task.ucode_data & 0x1FFF_FFFF;
        let slot_idx = usize::from(task.task_type == 2);

        // Fast steady-state check: sample 8 strided u64 words across ucode + first u64 of ucode_data
        // directly from RDRAM without copying or byte-hashing 4 KiB on every task.
        if let Some(mem) = bus.rdram_slice() {
            let cs = code_addr as usize;
            let ce = cs.saturating_add(code_len);
            let ds = data_addr as usize;
            if ce <= mem.len() && ds.saturating_add(8) <= mem.len() {
                let code_slice = &mem[cs..ce];
                let data_head = &mem[ds..ds + 8];
                let slot = self.fast_slots[slot_idx];
                if let Some(kind) = slot.kind
                    && slot.code_addr == code_addr
                    && slot.code_len == code_len as u32
                    && slot.data_addr == data_addr
                {
                    if matches!(
                        kind,
                        UcodeKind::AudioEad | UcodeKind::AudioEadMiddle | UcodeKind::AudioEadEarly
                    ) {
                        let sig_2k = quick_ucode_sig(&code_slice[..code_len.min(2048)], data_head);
                        if slot.sig_2k == sig_2k {
                            return kind;
                        }
                    } else {
                        let sig = quick_ucode_sig(code_slice, data_head);
                        if slot.sig == sig {
                            return kind;
                        }
                    }
                }
                let sig = quick_ucode_sig(code_slice, data_head);
                let sig_2k = quick_ucode_sig(&code_slice[..code_len.min(2048)], data_head);
                let (code_hash, code_hash_2k) = fnv1a_32_pair(code_slice);
                let kind =
                    self.identify_slow(task, code_addr, data_addr, code_hash, code_hash_2k, bus);
                self.fast_slots[slot_idx] = FastUcodeSlot {
                    code_addr,
                    code_len: code_len as u32,
                    data_addr,
                    sig,
                    sig_2k,
                    kind: Some(kind),
                };
                return kind;
            }
        }

        let mut code_buf = [0u8; 4096];
        bus.rdram_read(code_addr, &mut code_buf[..code_len]);
        let (code_hash, code_hash_2k) = fnv1a_32_pair(&code_buf[..code_len]);
        self.identify_slow(task, code_addr, data_addr, code_hash, code_hash_2k, bus)
    }

    fn identify_slow<B: HleBus>(
        &mut self,
        task: &OsTask,
        code_addr: u32,
        data_addr: u32,
        code_hash: u32,
        code_hash_2k: u32,
        bus: &mut B,
    ) -> UcodeKind {
        let key = (task.task_type, code_addr, code_hash, data_addr);
        if let Some(&cached) = self.cache.get(&key) {
            return cached;
        }

        let data_len = (task.ucode_data_size as usize).clamp(64, 2048);
        let mut data_buf = [0u8; 2048];
        bus.rdram_read(data_addr, &mut data_buf[..data_len]);
        let data_hash = fnv1a_32(&data_buf[..data_len]);

        let banner = extract_banner(&data_buf[..data_len]);
        let mut kind = classify_ucode(task.task_type, &banner, data_hash, code_hash, code_hash_2k);
        if kind == UcodeKind::AudioAbi1 && code_hash_2k == 0xa46e_9c86 {
            // GoldenEye's microcode is the same up to here, and its envelopes add their rate. The code goes on past what the task says.
            let mut rest = [0u8; 256];
            bus.rdram_read(code_addr + 0xB00, &mut rest);
            if fnv1a_32(&rest) == GOLDENEYE_ENVELOPE {
                kind = UcodeKind::AudioAbi1Linear;
            }
        }

        self.cache.insert(key, kind);
        if self.seen.len() < 32
            && !self.seen.iter().any(|s| {
                s.task_type == task.task_type
                    && (s.code_hash == code_hash
                        || (s.banner.is_empty() && s.data_hash == data_hash))
            })
        {
            self.seen.push(SeenUcode {
                task_type: task.task_type,
                data_hash,
                code_hash,
                banner,
                kind,
            });
        }
        kind
    }
}

/// The hash of bytes 0xB00 to 0xC00 of GoldenEye's audio microcode.
const GOLDENEYE_ENVELOPE: u32 = 0xed8c_42b1;

/// Recognizes a graphics microcode by its code and data in RDRAM.
fn identify_loaded_ucode<B: HleBus>(
    code: u32,
    data: u32,
    data_size: u32,
    bus: &mut B,
) -> UcodeKind {
    let mut code_buf = [0u8; 4096];
    bus.rdram_read(code, &mut code_buf);
    let mut data_buf = [0u8; 2048];
    let data_len = (data_size as usize).clamp(64, 2048);
    bus.rdram_read(data, &mut data_buf[..data_len]);
    let data = &data_buf[..data_len];
    let (code_hash, code_hash_2k) = fnv1a_32_pair(&code_buf);
    classify_ucode(1, &extract_banner(data), fnv1a_32(data), code_hash, code_hash_2k)
}

/// The fingerprint of the microcode at two addresses, or 0 when RDRAM cannot be read in place.
fn loaded_ucode_fingerprint<B: HleBus>(code: u32, data: u32, bus: &mut B) -> u64 {
    let Some(mem) = bus.rdram_slice() else { return 0 };
    let (code, data) = (code as usize, data as usize);
    match (mem.get(code..code + 4096), mem.get(data..data + 8)) {
        (Some(code), Some(data)) => quick_ucode_sig(code, data),
        _ => 0,
    }
}

/// Computes a fast 64-bit fingerprint from 8 strided 8-byte words across the microcode plus the
/// first 8 bytes of `ucode_data`.
#[inline(always)]
fn quick_ucode_sig(code: &[u8], data_head: &[u8]) -> u64 {
    let last = code.len().saturating_sub(8);
    let step = last / 7;
    let mut h = u64::from_ne_bytes(data_head[..8].try_into().unwrap_or([0; 8]));
    for i in 0..8 {
        let off = (i * step).min(last);
        let w = u64::from_ne_bytes(code[off..off + 8].try_into().unwrap_or([0; 8]));
        h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(13);
    }
    h
}

/// Computes FNV-1a hashes of both the full slice and its first 2048 bytes in a single pass.
fn fnv1a_32_pair(bytes: &[u8]) -> (u32, u32) {
    let split = bytes.len().min(2048);
    let h2k = fnv1a_32(&bytes[..split]);
    let mut h = h2k;
    for &b in &bytes[split..] {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (h, h2k)
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h = 0x811C_9DC5u32;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Extracts the standard `"RSP ..."` ASCII version banner embedded in libultra `ucode_data`.
fn extract_banner(data: &[u8]) -> String {
    if let Some(pos) = data.windows(4).position(|w| w == b"RSP ") {
        let end = data[pos..]
            .iter()
            .position(|&b| !(0x20..=0x7E).contains(&b))
            .map_or(data.len(), |n| pos + n);
        return String::from_utf8_lossy(&data[pos..end.min(pos + 96)]).into_owned();
    }
    String::new()
}

/// Version of an F3DEX2 microcode, from the `2.0x` in its banner.
fn gbi2_rev(banner: &str) -> Gbi2Rev {
    match banner.split_once(" 2.0").and_then(|(_, v)| v.bytes().next()) {
        Some(b'0'..=b'4') => Gbi2Rev::V203,
        Some(b'5' | b'6') => Gbi2Rev::V205,
        Some(b'7') => Gbi2Rev::V207,
        _ => Gbi2Rev::V208,
    }
}

/// Classifies an N64 RSP microcode from its `task_type`, `ucode_data` banner string, and hashes.
fn classify_ucode(
    task_type: u32,
    banner: &str,
    _data_hash: u32,
    code_hash: u32,
    code_hash_2k: u32,
) -> UcodeKind {
    match task_type {
        1 => {
            if banner.contains("S2DEX") {
                UcodeKind::GfxS2dex(S2dexRev::of(banner))
            } else if banner.contains("L3DEX") {
                if banner.contains(" 2.") { UcodeKind::GfxL3dex2 } else { UcodeKind::GfxL3dex }
            } else if banner.contains("ZSort") || banner.contains("F3DAM") {
                UcodeKind::Unknown
            } else if banner.contains("F3DEXBG.NoN fifo 2.08") {
                UcodeKind::GfxF3dexBgNoN
            } else if code_hash == 0x6c93_2455 {
                UcodeKind::GfxF3dexNoNConker
            } else if banner.contains("F3DEX2")
                || banner.contains("F3DZEX")
                || banner.contains("F3DLX2")
                || ((banner.contains("F3DEX")
                    || banner.contains("F3DFLX.Rej")
                    || banner.contains("F3DLX")
                    || banner.contains("F3DFLX")
                    || banner.contains("F3DLP"))
                    && (banner.contains("fifo 2.")
                        || banner.contains("xbus 2.")
                        || banner.contains(" 2.")))
            {
                if banner.contains("F3DFLX.Rej") {
                    UcodeKind::GfxF3dflx2Rej(gbi2_rev(banner))
                } else if banner.contains(".Rej") && !banner.contains("F3DEX.") {
                    UcodeKind::GfxF3dlx2Rej(gbi2_rev(banner))
                } else if banner.contains(".Rej") {
                    UcodeKind::GfxF3dex2Rej(gbi2_rev(banner))
                } else if banner.contains(".NoN") {
                    UcodeKind::GfxF3dex2NoN(gbi2_rev(banner))
                } else if banner.contains("2.04H") {
                    UcodeKind::GfxF3dex2V204H
                } else {
                    UcodeKind::GfxF3dex2(gbi2_rev(banner))
                }
            } else if banner.contains("F3DEX")
                || banner.contains("F3DLX")
                || banner.contains("F3DLP")
            {
                if banner.contains("F3DLP.Rej") {
                    UcodeKind::GfxF3dlpRej
                } else if banner.contains(".Rej") {
                    UcodeKind::GfxF3dexRej
                } else if banner.contains("F3DLX") || banner.contains("F3DLP") {
                    if banner.contains(".NoN") {
                        UcodeKind::GfxF3dlxNoN
                    } else {
                        UcodeKind::GfxF3dlx
                    }
                } else if banner.contains(".NoN") {
                    UcodeKind::GfxF3dexNoN
                } else if banner.contains(" 0.9") {
                    UcodeKind::GfxF3dexEarly
                } else {
                    UcodeKind::GfxF3dex
                }
            } else if code_hash == 0x4c28_3670 {
                UcodeKind::GfxF3dWrus
            } else if code_hash == 0x4819_bf4b {
                UcodeKind::GfxF3dGoldenEye
            } else if code_hash == 0x8dd6_373b {
                UcodeKind::GfxF3dDiddy
            } else if code_hash == 0xebae_ab63 {
                UcodeKind::GfxF3dJet
            } else if code_hash == 0xe114_c257 {
                UcodeKind::GfxF3dPerfectDark
            } else if code_hash == 0x6e5d_65f0 {
                // Star Wars: Shadows of the Empire custom Fast3D variant; fall back cleanly to LLE.
                UcodeKind::Unknown
            } else if code_hash == 0x1213_8898 {
                // The second Fast3D of Blast Corps leaves its RDP commands in memory for the CPU
                // to send. What is written there is only known from LLE.
                UcodeKind::Unknown
            } else if banner.contains("RSP SW Version: 2.0") || banner.contains("Fast3D") {
                UcodeKind::GfxFast3D
            } else {
                UcodeKind::Unknown
            }
        }
        2 => match (code_hash, code_hash_2k) {
            // Early/Rare `aspMain` ABI 1 (`Blast Corps`, `Diddy Kong Racing`) uses signed 16.16 linear envelopes.
            (0xf445_f9aa, _) => UcodeKind::AudioAbi1Linear,
            // Verified classic `aspMain` ABI 1 microcodes (2 KiB prefix avoids trailing linker data).
            (0x2c96_f03d | 0x820f_a656, _) | (_, 0x2c96_f03d | 0xa46e_9c86) => UcodeKind::AudioAbi1,
            // 1080 Snowboarding.
            (0x5d55_7125, _) => UcodeKind::AudioEad1080,
            // Verified `n_aspMain` (N-Audio `n_abi.h`) microcodes (184-sample fixed frame ABI).
            (_, 0x4826_369b | 0xabcd_6c51 | 0x43ed_f0a1) => UcodeKind::AudioAbi2,
            (_, 0x0fad_3060 | 0x04c0_f88c | 0x29bf_893c) => UcodeKind::AudioAbi2Surround,
            // Verified early Nintendo EAD Audio ABI microcodes (Mario Kart 64, Star Fox 64).
            (_, 0x6dfa_0722) => UcodeKind::AudioEadEarly,
            (_, 0xd80c_cf1c) => UcodeKind::AudioEadMiddle,
            // Verified later Nintendo EAD Audio ABI microcodes (F-Zero X, Ocarina of Time,
            // Majora's Mask, Yoshi's Story, Pokemon Stadium 2).
            (_, 0x276b_1bd5 | 0x6401_3dea | 0xc251_e60d | 0x0a12_0154) => UcodeKind::AudioEad,
            _ if banner.contains("RSP SW Version: 2.0D")
                || banner.contains("RSP SW Version: 2.0E")
                || banner.contains("RSP SW Version: 2.0F")
                || banner.contains("RSP SW Version: 2.0G") =>
            {
                UcodeKind::AudioAbi1
            }
            _ => UcodeKind::Unknown,
        },
        _ => UcodeKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestBus {
        ram: Vec<u8>,
        rdp: Vec<Vec<u64>>,
        synced: u64,
    }

    impl TestBus {
        fn new(size: usize) -> Self {
            Self { ram: vec![0; size], rdp: Vec::new(), synced: 0 }
        }
        fn write_u64(&mut self, addr: usize, val: u64) {
            self.ram[addr..addr + 8].copy_from_slice(&val.to_be_bytes());
        }
    }

    impl HleBus for TestBus {
        fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
            let start = addr as usize;
            let end = (start + dst.len()).min(self.ram.len());
            if start < end {
                dst[..end - start].copy_from_slice(&self.ram[start..end]);
            }
        }
        fn rdram_write(&mut self, addr: u32, src: &[u8]) {
            let start = addr as usize;
            let end = (start + src.len()).min(self.ram.len());
            if start < end {
                self.ram[start..end].copy_from_slice(&src[..end - start]);
            }
        }
        fn emit_rdp(&mut self, words: &[u64]) {
            self.rdp.push(words.to_vec());
        }
        fn rdp_full_sync(&mut self) {
            self.synced += 1;
        }
    }

    #[test]
    fn audio_abi1_interleaves_and_mixes_samples() {
        let mut bus = TestBus::new(0x10000);
        bus.ram[0x8000..0x8200].copy_from_slice(&audio::straight_filter());
        // Place left=[1000, 2000] at 0x1000, right=[-1000, -2000] at 0x1010.
        for (i, s) in [1000i16, 2000].iter().enumerate() {
            bus.ram[0x1000 + i * 2..0x1000 + i * 2 + 2].copy_from_slice(&s.to_be_bytes());
        }
        for (i, s) in [-1000i16, -2000].iter().enumerate() {
            bus.ram[0x1010 + i * 2..0x1010 + i * 2 + 2].copy_from_slice(&s.to_be_bytes());
        }
        // ABI 1 command list at 0x2000:
        // 0: A_SETBUFF(in=0x0100, out=0x0300, count=4)
        // 1: A_LOADBUFF(0x1000)
        // 2: A_SETBUFF(in=0x0200, out=0x0300, count=4)
        // 3: A_LOADBUFF(0x1010)
        // 4: A_INTERLEAVE(left=0x0100, right=0x0200) -> writes 8 bytes to out=0x0300
        // 5: A_SETBUFF(in=0x0000, out=0x0300, count=8)
        // 6: A_SAVEBUFF(0x3000)
        let cmds: [u64; 7] = [
            0x0800_0100_0300_0004,
            0x0400_0000_0000_1000,
            0x0800_0200_0300_0004,
            0x0400_0000_0000_1010,
            0x0D00_0000_0100_0200,
            0x0800_0000_0300_0008,
            0x0600_0000_0000_3000,
        ];
        for (i, &c) in cmds.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let task = OsTask {
            task_type: 2,
            data_ptr: 0x2000,
            data_size: (cmds.len() * 8) as u32,
            ucode_data: 0x8000,
            ucode_data_size: 0x200,
            ..OsTask::default()
        };
        let mut state = audio::AudioState::default();
        assert!(audio::run(UcodeKind::AudioAbi1, &mut state, &task, &mut bus));
        let got = [
            i16::from_be_bytes([bus.ram[0x3000], bus.ram[0x3001]]),
            i16::from_be_bytes([bus.ram[0x3002], bus.ram[0x3003]]),
            i16::from_be_bytes([bus.ram[0x3004], bus.ram[0x3005]]),
            i16::from_be_bytes([bus.ram[0x3006], bus.ram[0x3007]]),
        ];
        assert_eq!(got, [1000, -1000, 2000, -2000]);
    }

    /// Puts three commands before the list at `0x2000`: two identity matrices, and a viewport of 320
    /// by 240. Gives the address of the first.
    fn set_scene(bus: &mut TestBus, gbi2: bool) -> u32 {
        for diagonal in [0, 10, 20, 30] {
            bus.ram[0x601 + diagonal] = 1;
        }
        for (i, half) in [640i16, 480, 511, 0, 640, 480, 511, 0].into_iter().enumerate() {
            bus.ram[0x700 + i * 2..][..2].copy_from_slice(&half.to_be_bytes());
        }
        let commands: [u64; 3] = if gbi2 {
            [0xDA38_0003_0000_0600, 0xDA38_0007_0000_0600, 0xDC08_0008_0000_0700]
        } else {
            [0x0102_0040_0000_0600, 0x0103_0040_0000_0600, 0x0380_0010_0000_0700]
        };
        for (i, command) in commands.into_iter().enumerate() {
            bus.write_u64(0x1FE8 + i * 8, command);
        }
        0x1FE8
    }

    #[test]
    fn fast3d_emits_shaded_triangle_and_full_sync() {
        let mut bus = TestBus::new(0x10000);
        // 3 vertices at 0x1000 (16 bytes each) forming a CCW front-facing triangle in NDC.
        let verts: [(i16, i16, i16, [u8; 4]); 3] = [
            (0, 1, 0, [255, 0, 0, 255]),
            (-1, -1, 0, [0, 255, 0, 255]),
            (1, -1, 0, [0, 0, 255, 255]),
        ];
        for (i, &(x, y, z, rgba)) in verts.iter().enumerate() {
            let o = 0x1000 + i * 16;
            bus.ram[o..o + 2].copy_from_slice(&x.to_be_bytes());
            bus.ram[o + 2..o + 4].copy_from_slice(&y.to_be_bytes());
            bus.ram[o + 4..o + 6].copy_from_slice(&z.to_be_bytes());
            bus.ram[o + 12..o + 16].copy_from_slice(&rgba);
        }
        // Fast3D DL at 0x2000: SETGEOMETRYMODE(SHADE|SMOOTH), VTX(v0=0, n=3, 0x1000), TRI1(0,1,2), FULLSYNC, ENDDL.
        let dl: [u64; 5] = [
            0xB700_0000_0000_0204,
            0x0420_0030_0000_1000,
            0xBF00_0000_0000_0A14,
            0xE900_0000_0000_0000,
            0xB800_0000_0000_0000,
        ];
        for (i, &c) in dl.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let task = OsTask {
            task_type: 1,
            data_ptr: set_scene(&mut bus, false),
            data_size: (dl.len() * 8) as u32,
            ..OsTask::default()
        };
        let mut state = gfx::GfxState::default();
        let mut counts = HleCounts::default();
        assert!(gfx::run(&mut state, UcodeKind::GfxFast3D, &task, &mut bus, &mut counts));
        assert_eq!(bus.synced, 1);
        assert_eq!(bus.rdp.len(), 2); // 1 shaded triangle (12 words) + 1 SyncFull (1 word)
        assert_eq!(bus.rdp[0].len(), 12);
        assert_eq!((bus.rdp[0][0] >> 56) & 0x3F, 0x0C); // Shaded triangle opcode
    }

    #[test]
    fn audio_abi1_adpcm_writes_32_byte_history_before_decoded_samples() {
        let mut bus = TestBus::new(0x10000);
        bus.ram[0x8000..0x8200].copy_from_slice(&audio::straight_filter());
        // Place a 32-byte non-zero predictor history at 0x1000 (samples 1..=16).
        for i in 0..16i16 {
            let s = (i + 1) * 100;
            bus.ram[0x1000 + (i as usize) * 2..0x1000 + (i as usize) * 2 + 2]
                .copy_from_slice(&s.to_be_bytes());
        }
        // Zero-input ADPCM frame (9 bytes of zeros -> shift=0, pred=0, zero residuals) at 0x1100.
        // Command list at 0x2000:
        // 0: A_SETBUFF(in=0x0400, out=0x0180, count=16)
        // 1: A_LOADBUFF(0x1100)
        // 2: A_SETBUFF(in=0x0400, out=0x0180, count=32)
        // 3: A_ADPCM(flags=0, state=0x1000) -> writes 32-byte history to 0x0180..0x01A0, decoded to 0x01A0..0x01C0
        // 4: A_SETBUFF(in=0x0000, out=0x0180, count=64)
        // 5: A_SAVEBUFF(0x3000)
        let cmds: [u64; 6] = [
            0x0800_0400_0180_0010,
            0x0400_0000_0000_1100,
            0x0800_0400_0180_0020,
            0x0100_0000_0000_1000,
            0x0800_0000_0180_0040,
            0x0600_0000_0000_3000,
        ];
        for (i, &c) in cmds.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let task = OsTask {
            task_type: 2,
            data_ptr: 0x2000,
            data_size: (cmds.len() * 8) as u32,
            ucode_data: 0x8000,
            ucode_data_size: 0x200,
            ..OsTask::default()
        };
        let mut state = audio::AudioState::default();
        assert!(audio::run(UcodeKind::AudioAbi1, &mut state, &task, &mut bus));
        // First 16 samples at 0x3000 must equal the loaded 32-byte history (100..=1600).
        for i in 0..16i16 {
            let got = i16::from_be_bytes([
                bus.ram[0x3000 + (i as usize) * 2],
                bus.ram[0x3000 + (i as usize) * 2 + 1],
            ]);
            assert_eq!(got, (i + 1) * 100);
        }
    }

    #[test]
    fn fast3d_triangle_shifts_both_xh_and_xm_to_integer_scanline() {
        let mut bus = TestBus::new(0x10000);
        // Set viewport so screen coords map directly: trans=(160.25, 120.5), scale=(100, 100).
        // Viewport in 14.2 fixed point (i16 * 0.25): scale_x=400 (100), scale_y=400 (100), trans_x=641 (160.25), trans_y=482 (120.5).
        let vp: [i16; 8] = [400, 400, 511, 0, 641, 482, 511, 0];
        for (i, &v) in vp.iter().enumerate() {
            bus.ram[0x0800 + i * 2..0x0800 + i * 2 + 2].copy_from_slice(&v.to_be_bytes());
        }
        // Vertices inside [-1, 1] NDC with top vertex at y_screen = 20.5 (yh_frac = 0.5):
        // v0 = (0, 1)  -> (160.25, 20.5)
        // v1 = (-1, 0) -> (60.25, 120.5)  -> dx_mid = -1.0
        // v2 = (1, -1) -> (260.25, 220.5) -> dx_major = +0.5
        let verts: [(i16, i16, i16); 3] = [(0, 1, 0), (-1, 0, 0), (1, -1, 0)];
        for (i, &(x, y, z)) in verts.iter().enumerate() {
            let o = 0x1000 + i * 16;
            bus.ram[o..o + 2].copy_from_slice(&x.to_be_bytes());
            bus.ram[o + 2..o + 4].copy_from_slice(&y.to_be_bytes());
            bus.ram[o + 4..o + 6].copy_from_slice(&z.to_be_bytes());
            bus.ram[o + 12..o + 16].copy_from_slice(&[255, 255, 255, 255]);
        }
        // MOVEMEM(viewport=0x80, 0x0800), VTX(0, 3, 0x1000), TRI1(0, 1, 2), ENDDL.
        let dl: [u64; 4] = [
            0x0380_0010_0000_0800,
            0x0420_0030_0000_1000,
            0xBF00_0000_0000_0A14,
            0xB800_0000_0000_0000,
        ];
        for (i, &c) in dl.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let task = OsTask {
            task_type: 1,
            data_ptr: set_scene(&mut bus, false),
            data_size: (dl.len() * 8) as u32,
            ..OsTask::default()
        };
        let mut state = gfx::GfxState::default();
        let mut counts = HleCounts::default();
        assert!(gfx::run(&mut state, UcodeKind::GfxFast3D, &task, &mut bus, &mut counts));
        assert_eq!(bus.rdp.len(), 1);
        let tri = &bus.rdp[0];
        let xh = ((tri[2] >> 32) as i32) as f32 / 65536.0;
        let xm = ((tri[3] >> 32) as i32) as f32 / 65536.0;
        // At integer scanline yh_floor = 120 (yh_frac = 0.5):
        // XH = 160.25 - 0.5 * 0.5 = 160.0, XM = 160.25 - 0.5 * (-1.0) = 160.75.
        assert!((xh - 160.0).abs() < 1e-3, "expected xh=160.0, got {xh}");
        assert!((xm - 160.75).abs() < 1e-3, "expected xm=160.75, got {xm}");
    }

    #[test]
    fn a_resumed_task_leaves_the_microcode_known() {
        let mut bus = TestBus::new(0x10000);
        bus.ram[0x2000..0x2025].copy_from_slice(b"RSP Gfx ucode F3DEX       fifo 2.08  ");
        bus.ram[0x5000] = 0xDF; // the end of the display list
        let task = OsTask {
            task_type: 1,
            ucode: 0x1000,
            ucode_size: 0x1000,
            ucode_data: 0x2000,
            ucode_data_size: 0x800,
            data_ptr: 0x5000,
            ..OsTask::default()
        };
        let resumed = OsTask { flags: 1, ucode_data: 0x4000, ..task };
        let mut hle = RspHle::default();
        assert_eq!(hle.try_execute(&resumed, &mut bus), TaskOutcome::Fallback);
        assert_eq!(hle.try_execute(&task, &mut bus), TaskOutcome::Handled);
    }

    #[test]
    fn classify_ucode_routes_f3dex_2_0x_banners_to_f3dex2_and_keeps_custom_unknown() {
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DEX       fifo 2.08  Yoshitaka Yasumoto 1999 Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dex2(Gbi2Rev::V208)
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DEX.NoN   fifo 2.04H Yoshitaka Yasumoto 1998 Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dex2NoN(Gbi2Rev::V203)
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DLX.Rej   xbus 2.08  Yoshitaka Yasumoto 1999 Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dlx2Rej(Gbi2Rev::V208)
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DLX         1.23 Yoshitaka Yasumoto Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dlx
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DLX.NoN     1.23 Yoshitaka Yasumoto Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dlxNoN
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DEX         1.23 Yoshitaka Yasumoto Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dex
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DEX         0.95 Yoshitaka Yasumoto Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dexEarly
        );
        assert_eq!(
            classify_ucode(1, "RSP SW Version: 2.0H, 02-12-97", 0, 0, 0),
            UcodeKind::GfxFast3D
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode F3DEXBG.NoN fifo 2.08  Yoshitaka Yasumoto 1999 Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxF3dexBgNoN
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode S2DEX       fifo 2.08  Yoshitaka Yasumoto 1999 Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxS2dex(S2dexRev::V2)
        );
        assert_eq!(
            classify_ucode(
                1,
                "RSP Gfx ucode L3DEX       fifo 2.08  Yoshitaka Yasumoto 1999 Nintendo.",
                0,
                0,
                0
            ),
            UcodeKind::GfxL3dex2
        );
    }

    #[test]
    fn f3dex2_ignores_spnoop_and_keeps_rdphalf_2_out_of_rdp_stream() {
        let mut bus = TestBus::new(0x10000);
        // F3DEX2 DL at 0x2000: G_SPNOOP (0xE0), G_RDPHALF_2 (0xF1), G_RDPFULLSYNC (0xE9), G_ENDDL (0xDF).
        let dl: [u64; 4] = [
            0xE000_0000_0000_0000,
            0xF100_0000_1234_5678,
            0xE900_0000_0000_0000,
            0xDF00_0000_0000_0000,
        ];
        for (i, &c) in dl.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let task = OsTask {
            task_type: 1,
            data_ptr: 0x2000,
            data_size: (dl.len() * 8) as u32,
            ..OsTask::default()
        };
        let mut state = gfx::GfxState::default();
        let mut counts = HleCounts::default();
        assert!(gfx::run(
            &mut state,
            UcodeKind::GfxF3dex2(Gbi2Rev::V208),
            &task,
            &mut bus,
            &mut counts
        ));
        assert_eq!(counts.unknown_gfx_ops, 0);
        assert_eq!(bus.synced, 1);
        assert_eq!(bus.rdp.len(), 1); // Only SyncFull; 0xF1 must not be emitted to RDP.
    }

    #[test]
    fn classify_ucode_identifies_f3dwrus_and_2k_audio_prefixes() {
        assert_eq!(
            classify_ucode(1, "RSP SW Version: 2.0D, 04-01-96", 0, 0x4c28_3670, 0),
            UcodeKind::GfxF3dWrus
        );
        assert_eq!(classify_ucode(2, "", 0, 0xdead_beef, 0xa46e_9c86), UcodeKind::AudioAbi1);
        assert_eq!(classify_ucode(2, "", 0, 0xdead_beef, 0x2c96_f03d), UcodeKind::AudioAbi1);
        assert_eq!(classify_ucode(2, "", 0, 0xdead_beef, 0x4826_369b), UcodeKind::AudioAbi2);
        assert_eq!(classify_ucode(2, "", 0, 0xdead_beef, 0xabcd_6c51), UcodeKind::AudioAbi2);
    }

    #[test]
    fn f3dex2_modifyvtx_xyscreen_and_self_branch_fallback() {
        let mut bus = TestBus::new(0x10000);
        // Load 3 zero vertices at 0x1000, set screen XY via G_MODIFYVTX (0x02, 0x18), draw G_TRI1 (0x05), G_ENDDL.
        let dl: [u64; 6] = [
            0x0100_3006_0000_1000, // G_VTX: n=3, end=3 (v0=0), addr=0x1000
            0x0218_0000_0040_0040, // G_MODIFYVTX v0: x=16.0 (0x40), y=16.0 (0x40)
            0x0218_0002_0140_0040, // G_MODIFYVTX v1: x=80.0 (0x140), y=16.0
            0x0218_0004_0040_0140, // G_MODIFYVTX v2: x=16.0, y=80.0
            0x0500_0204_0000_0000, // G_TRI1 (0, 1, 2)
            0xDF00_0000_0000_0000, // G_ENDDL
        ];
        for (i, &c) in dl.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let data_ptr = set_scene(&mut bus, true);
        let task = OsTask { task_type: 1, data_ptr, ..OsTask::default() };
        let mut state = gfx::GfxState::default();
        let mut counts = HleCounts::default();
        assert!(gfx::run(
            &mut state,
            UcodeKind::GfxF3dex2(Gbi2Rev::V208),
            &task,
            &mut bus,
            &mut counts
        ));
        assert_eq!(bus.rdp.len(), 1); // 1 emitted triangle from modified screen XY.

        // Self-branching G_DL (`0xDE01_0000` -> self) must discard buffered RDP cmds and fall back.
        bus.rdp.clear();
        bus.write_u64(0x3000, 0xE900_0000_0000_0000); // G_RDPFULLSYNC
        bus.write_u64(0x3008, 0xDE01_0000_0000_3008); // G_DL branch to self (0x3008)
        let loop_task = OsTask { task_type: 1, data_ptr: 0x3000, ..OsTask::default() };
        assert!(!gfx::run(
            &mut state,
            UcodeKind::GfxF3dex2(Gbi2Rev::V208),
            &loop_task,
            &mut bus,
            &mut counts
        ));
        assert!(bus.rdp.is_empty());
    }

    #[test]
    fn f3dex2_non_disables_near_plane_clip() {
        let mut bus = TestBus::new(0x10000);
        // 3 vertices with z = -2.0 (behind near plane z = -w when w = 1.0), spanning visible XY.
        let write_vtx = |bus: &mut TestBus, idx: usize, x: i16, y: i16, z: i16| {
            let base = 0x1000 + idx * 16;
            bus.ram[base..base + 2].copy_from_slice(&x.to_be_bytes());
            bus.ram[base + 2..base + 4].copy_from_slice(&y.to_be_bytes());
            bus.ram[base + 4..base + 6].copy_from_slice(&z.to_be_bytes());
        };
        write_vtx(&mut bus, 0, 0, 0, -2);
        write_vtx(&mut bus, 1, 1, 0, -2);
        write_vtx(&mut bus, 2, 0, 1, -2);
        bus.write_u64(0x2000, 0x0100_3006_0000_1000); // G_VTX n=3
        bus.write_u64(0x2008, 0x0500_0204_0000_0000); // G_TRI1
        bus.write_u64(0x2010, 0xDF00_0000_0000_0000); // G_ENDDL
        let data_ptr = set_scene(&mut bus, true);
        let task = OsTask { task_type: 1, data_ptr, ..OsTask::default() };
        let mut state = gfx::GfxState::default();
        let mut counts = HleCounts::default();
        assert!(gfx::run(
            &mut state,
            UcodeKind::GfxF3dex2(Gbi2Rev::V208),
            &task,
            &mut bus,
            &mut counts
        ));
        assert!(bus.rdp.is_empty()); // Standard mode clips z < -w.
        assert!(gfx::run(
            &mut state,
            UcodeKind::GfxF3dex2NoN(Gbi2Rev::V208),
            &task,
            &mut bus,
            &mut counts
        ));
        assert_eq!(bus.rdp.len(), 1); // .NoN mode keeps z < -w and clamps screen Z.
    }

    #[test]
    fn audio_abi2_interleaves_and_saves_stereo_frame() {
        let mut bus = TestBus::new(0x10000);
        bus.ram[0x8000..0x8200].copy_from_slice(&audio::straight_filter());
        // Place constant L=0x1000 at 0x1000 and R=0x2000 at 0x1200 (184 samples = 0x170 bytes each).
        for i in 0..184 {
            bus.ram[0x1000 + i * 2..0x1000 + i * 2 + 2].copy_from_slice(&0x1000i16.to_be_bytes());
            bus.ram[0x1200 + i * 2..0x1200 + i * 2 + 2].copy_from_slice(&0x2000i16.to_be_bytes());
        }
        // N-Audio list at 0x2000: Load L -> 0x4e0, Load R -> 0x650, Interleave -> 0x000, Save 0x2e0 -> 0x3000.
        let cmds: [u64; 4] = [
            0x0417_04E0_0000_1000,
            0x0417_0650_0000_1200,
            0x0D00_0000_0000_0000,
            0x062E_0000_0000_3000,
        ];
        for (i, &c) in cmds.iter().enumerate() {
            bus.write_u64(0x2000 + i * 8, c);
        }
        let task = OsTask {
            task_type: 2,
            data_ptr: 0x2000,
            data_size: (cmds.len() * 8) as u32,
            ucode_data: 0x8000,
            ucode_data_size: 0x200,
            ..OsTask::default()
        };
        let mut state = audio::AudioState::default();
        assert!(audio::run(UcodeKind::AudioAbi2, &mut state, &task, &mut bus));
        assert_eq!(i16::from_be_bytes([bus.ram[0x3000], bus.ram[0x3001]]), 0x1000);
        assert_eq!(i16::from_be_bytes([bus.ram[0x3002], bus.ram[0x3003]]), 0x2000);
        assert_eq!(i16::from_be_bytes([bus.ram[0x32DC], bus.ram[0x32DD]]), 0x1000);
        assert_eq!(i16::from_be_bytes([bus.ram[0x32DE], bus.ram[0x32DF]]), 0x2000);
    }

    #[test]
    fn audio_microcodes_go_by_their_code_before_the_banner() {
        // Indy Racing 2000 and 1080 Snowboarding
        assert_eq!(classify_ucode(2, "", 0, 0x4b82_e499, 0x4826_369b), UcodeKind::AudioAbi2);
        assert_eq!(classify_ucode(2, "", 0, 0x5d55_7125, 0), UcodeKind::AudioEad1080);
        assert_eq!(
            classify_ucode(2, "RSP SW Version: 2.0D, 04-01-96", 0, 0xf445_f9aa, 0),
            UcodeKind::AudioAbi1Linear
        );
        for code_hash in [0x6e5d_65f0, 0x1213_8898] {
            assert_eq!(
                classify_ucode(1, "RSP SW Version: 2.0D, 04-01-96", 0, code_hash, 0),
                UcodeKind::Unknown
            );
        }
    }
}
