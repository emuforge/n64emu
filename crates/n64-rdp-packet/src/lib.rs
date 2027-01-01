//! Clean-room zero-import `N64R` RDP command-packet backend for Nintendo 64 WebGPU / WebGL2 hosts.
//!
//! Written from public Nintendo 64 RDP documentation (US Patent 6,331,856 Appendix A and n64brew
//! RDP / VI hardware specifications). Parses the 64-bit RDP command stream directly, executes
//! 4 KiB TMEM loads (`LoadTile`, `LoadBlock`, `LoadTlut`) synchronously from RDRAM into a
//! content-hashed 256-slot TMEM cache, reconstructs screen-space trapezoids/triangles and
//! rectangles with exact perspective `(S/W, T/W, 1/W)` and depth coordinates, and serializes a
//! compact 4-byte-aligned `"N64R"` frame packet for browser WebGPU / WebGL2 execution.
//!
//! Also provides a CPU 1x VI scanout fallback from RDRAM when CPU-drawn framebuffers or software
//! presentation are active.

#![forbid(unsafe_code)]

use std::ops::Range;

use forge_state::{StateIo, Stateful};

/// FourCC format tag advertised to `forge-app` / `forge-wasm` hosts (`"N64R"`).
pub const N64R_FORMAT: [u8; 4] = *b"N64R";
/// FourCC format tag for asynchronous 1x GPU framebuffer writebacks back into RDRAM (`"N64F"`).
pub const N64F_FORMAT: [u8; 4] = *b"N64F";
/// Binary wire version of the `N64R` packet layout.
pub const N64R_VERSION: u32 = 1;
/// Fixed packet header size in bytes (`20 x u32`).
pub const N64R_HEADER_BYTES: usize = 80;
/// Size in bytes of one serialized framebuffer target descriptor (`4 x u32`).
pub const N64R_TARGET_BYTES: usize = 16;
/// Size in bytes of one serialized draw op descriptor (`28 x u32`).
pub const N64R_DRAW_OP_BYTES: usize = 112;
/// Size in bytes of one serialized vertex (`12 x f32`).
pub const N64R_VERTEX_BYTES: usize = 48;
/// Number of 4 KiB TMEM slots cached on the host GPU (sized to avoid intra-frame eviction on
/// strip-heavy 2D screens such as Mario Kart 64's splash and menus).
pub const TMEM_CACHE_SLOTS: usize = 1024;

/// Packet flag: VI display is blank/disabled.
pub const N64R_FLAG_VI_BLANK: u32 = 1 << 0;
/// Packet flag: VI scanout reads 1x CPU-written RDRAM framebuffer appended to this packet.
pub const N64R_FLAG_VI_FROM_RDRAM: u32 = 1 << 1;
/// Packet flag: VI color format is 32-bit RGBA8888 (otherwise 16-bit RGBA5551).
pub const N64R_FLAG_VI_32BPP: u32 = 1 << 2;
/// Packet flag: VI interlaced mode active.
pub const N64R_FLAG_VI_INTERLACED: u32 = 1 << 3;
/// Packet flag: clear cached GPU framebuffers and TMEM slots before running this packet.
pub const N64R_FLAG_RESET_TARGETS: u32 = 1 << 4;
/// Packet flag: post-process FXAA enabled.
pub const N64R_FLAG_FXAA: u32 = 1 << 5;
/// Packet flag: VI hardware gamma correction (`VI_CONTROL & 0x08`) enabled.
pub const N64R_FLAG_VI_GAMMA: u32 = 1 << 6;

const OP_DRAW_TRIS: u32 = 0;
const OP_CLEAR_DEPTH: u32 = 1;

const DRAW_FLAG_PERSP_TEX: u32 = 1 << 2;
const DRAW_FLAG_TLUT_EN: u32 = 1 << 3;
const DRAW_FLAG_TLUT_IA16: u32 = 1 << 4;
const DRAW_FLAG_BILERP: u32 = 1 << 5;
const DRAW_FLAG_Z_COMPARE: u32 = 1 << 6;
const DRAW_FLAG_Z_UPDATE: u32 = 1 << 7;
const DRAW_FLAG_Z_DECAL: u32 = 1 << 8;
const DRAW_FLAG_ALPHA_COMPARE: u32 = 1 << 9;
const DRAW_FLAG_ALPHA_BLEND: u32 = 1 << 10;
const DRAW_FLAG_USE_PRIM_Z: u32 = 1 << 12;
const DRAW_FLAG_TEXTURED: u32 = 1 << 13;
const DRAW_FLAG_USE_TILE1: u32 = 1 << 14;
const DRAW_FLAG_FB_TEX0: u32 = 1 << 15;

/// Active VI scanout geometry derived from the 14 VI registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViScanout {
    /// True if VI output is disabled or blank.
    pub blank: bool,
    /// True if 32-bit RGBA8888; false if 16-bit RGBA5551.
    pub bpp32: bool,
    /// True if interlaced.
    pub interlaced: bool,
    /// True if VI hardware gamma (`VI_CONTROL & 0x08`) is enabled.
    pub gamma: bool,
    /// RDRAM byte address of displayed framebuffer (`VI_ORIGIN & 0x00FF_FFFF`).
    pub origin: u32,
    /// Framebuffer row stride in pixels (`VI_WIDTH & 0xFFF`).
    pub stride: u32,
    /// Active visible width in 1x pixels.
    pub width: u32,
    /// Active visible height in 1x pixels.
    pub height: u32,
    /// Horizontal filter-margin offset in 1x framebuffer pixels (8.8 fixed point).
    pub x_offset_fp8: u32,
}

impl ViScanout {
    /// Decodes VI scanout dimensions and format from the 14 VI registers.
    #[must_use]
    pub fn from_registers(regs: &[u32; 14]) -> Self {
        let status = regs[0];
        let color_type = status & 3;
        let stride = regs[2] & 0xFFF;
        if color_type < 2 || stride == 0 {
            return Self { blank: true, ..Self::default() };
        }
        let bpp32 = color_type == 3;
        let interlaced = (status & 0x40) != 0;
        let gamma = (status & 0x08) != 0;
        let origin = regs[1] & 0x00FF_FFFF;

        let h_start = (regs[9] >> 16) & 0x3FF;
        let h_end = regs[9] & 0x3FF;
        let v_start = (regs[10] >> 16) & 0x3FF;
        let v_end = regs[10] & 0x3FF;
        let x_scale = regs[12] & 0xFFF;
        let y_scale = regs[13] & 0xFFF;

        let h_vis = h_end.saturating_sub(h_start);
        let v_vis = v_end.saturating_sub(v_start) / 2;
        if h_vis == 0 || v_vis == 0 || x_scale == 0 || y_scale == 0 {
            return Self { blank: true, ..Self::default() };
        }

        // Real N64 VI hardware clips 8 half-clocks on both horizontal edges (the VI filter
        // margin), matching desktop `n64-rdp` and preventing undrawn right-edge strips (such as
        // Super Mario 64's x=319.5 intro background border) from appearing on screen.
        let (h_active, x_offset_fp8) =
            if h_vis > 16 { (h_vis - 16, (8 * x_scale) >> 2) } else { (h_vis, 0) };
        let width = ((h_active * x_scale) >> 10).clamp(1, 640);
        let height = ((v_vis * y_scale) >> 10).clamp(1, 480);
        Self { blank: false, bpp32, interlaced, gamma, origin, stride, width, height, x_offset_fp8 }
    }
}

/// One of the 8 RDP tile descriptors (`SetTile` + `SetTileSize`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tile {
    format: u8,
    size: u8,
    line: u16,
    tmem: u16,
    palette: u8,
    cm_t: u8,
    mask_t: u8,
    shift_t: u8,
    cm_s: u8,
    mask_s: u8,
    shift_s: u8,
    uls: u16,
    ult: u16,
    lrs: u16,
    lrt: u16,
}

impl Tile {
    fn pack(&self) -> [u32; 4] {
        let w0 = u32::from(self.format & 7)
            | (u32::from(self.size & 3) << 3)
            | (u32::from(self.line & 0x1FF) << 5)
            | (u32::from(self.tmem & 0x1FF) << 14)
            | (u32::from(self.palette & 0xF) << 23);
        let w1 = u32::from(self.cm_s & 3)
            | (u32::from(self.mask_s & 0xF) << 2)
            | (u32::from(self.shift_s & 0xF) << 6)
            | (u32::from(self.cm_t & 3) << 10)
            | (u32::from(self.mask_t & 0xF) << 12)
            | (u32::from(self.shift_t & 0xF) << 16);
        let w2 = u32::from(self.uls & 0xFFF) | (u32::from(self.ult & 0xFFF) << 16);
        let w3 = u32::from(self.lrs & 0xFFF) | (u32::from(self.lrt & 0xFFF) << 16);
        [w0, w1, w2, w3]
    }
}

#[derive(Clone, Copy, Debug)]
struct TargetDesc {
    dram_addr: u32,
    width: u32,
    height: u32,
    format_size: u32,
}

#[derive(Clone, Copy, Debug)]
struct KnownFb {
    desc: TargetDesc,
    /// Actual maximum scissored height (`scissor_yl >> 2`) observed for this target, without
    /// inflating to 240 rows, so async `"N64F"` RDRAM writebacks never overrun adjacent memory.
    drawn_height: u32,
    last_frame: u64,
}

#[derive(Clone, Copy, Debug)]
struct DrawOp {
    op_kind: u32,
    target_idx: u32,
    target_addr: u32,
    first_vertex: u32,
    vertex_count: u32,
    tmem_slot: u32,
    flags: u32,
    scissor_xy0: u32,
    scissor_xy1: u32,
    cc_hi: u32,
    cc_lo: u32,
    env_color: u32,
    prim_color: u32,
    blend_color: u32,
    fog_color: u32,
    fill_color: u32,
    prim_lod_z: u32,
    tile0: [u32; 4],
    tile1: [u32; 4],
    om_hi: u32,
    om_lo: u32,
    fb_tex_target_idx: u32,
    fb_tex_origin: u32,
}

#[derive(Clone, Copy, Debug)]
struct FbTexRef {
    tmem_base: u16,
    tmem_end: u16,
    fb_addr: u32,
    src_x: u32,
    src_y: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct TmemCacheEntry {
    hash: u64,
    last_used: u64,
    used_frame: u64,
    valid: bool,
}

struct TmemUpload {
    slot: u32,
    data: Box<[u8; 4096]>,
}

/// RDP command-list registers and 4 KiB TMEM state persisted cleanly across savestates.
#[derive(Clone, Debug)]
struct RdpRegs {
    color_format: u8,
    color_size: u8,
    color_width: u16,
    color_addr: u32,
    z_addr: u32,
    tex_format: u8,
    tex_size: u8,
    tex_width: u16,
    tex_addr: u32,
    cc_hi: u32,
    cc_lo: u32,
    om_hi: u32,
    om_lo: u32,
    env_color: u32,
    prim_color: u32,
    prim_lod_frac: u8,
    prim_min_level: u8,
    blend_color: u32,
    fog_color: u32,
    fill_color: u32,
    prim_z: u16,
    prim_dz: u16,
    scissor_xh: u16,
    scissor_yh: u16,
    scissor_xl: u16,
    scissor_yl: u16,
    tiles: [Tile; 8],
    tmem: Box<[u8; 4096]>,
}

impl Default for RdpRegs {
    fn default() -> Self {
        Self {
            color_format: 0,
            color_size: 2,
            color_width: 320,
            color_addr: 0,
            z_addr: 0xFFFF_FFFF,
            tex_format: 0,
            tex_size: 2,
            tex_width: 1,
            tex_addr: 0,
            cc_hi: 0,
            cc_lo: 0,
            om_hi: 0,
            om_lo: 0,
            env_color: 0,
            prim_color: 0xFFFF_FFFF,
            prim_lod_frac: 0,
            prim_min_level: 0,
            blend_color: 0,
            fog_color: 0,
            fill_color: 0,
            prim_z: 0,
            prim_dz: 0,
            scissor_xh: 0,
            scissor_yh: 0,
            scissor_xl: 320 << 2,
            scissor_yl: 240 << 2,
            tiles: [Tile::default(); 8],
            tmem: vec![0u8; 4096].into_boxed_slice().try_into().unwrap(),
        }
    }
}

impl RdpRegs {
    fn state_fields(&mut self, io: &mut StateIo) {
        self.color_format.state(io);
        self.color_size.state(io);
        self.color_width.state(io);
        self.color_addr.state(io);
        self.z_addr.state(io);
        self.tex_format.state(io);
        self.tex_size.state(io);
        self.tex_width.state(io);
        self.tex_addr.state(io);
        self.cc_hi.state(io);
        self.cc_lo.state(io);
        self.om_hi.state(io);
        self.om_lo.state(io);
        self.env_color.state(io);
        self.prim_color.state(io);
        self.prim_lod_frac.state(io);
        self.prim_min_level.state(io);
        self.blend_color.state(io);
        self.fog_color.state(io);
        self.fill_color.state(io);
        self.prim_z.state(io);
        self.prim_dz.state(io);
        self.scissor_xh.state(io);
        self.scissor_yh.state(io);
        self.scissor_xl.state(io);
        self.scissor_yl.state(io);
        for t in &mut self.tiles {
            t.format.state(io);
            t.size.state(io);
            t.line.state(io);
            t.tmem.state(io);
            t.palette.state(io);
            t.cm_t.state(io);
            t.mask_t.state(io);
            t.shift_t.state(io);
            t.cm_s.state(io);
            t.mask_s.state(io);
            t.shift_s.state(io);
            t.uls.state(io);
            t.ult.state(io);
            t.lrs.state(io);
            t.lrt.state(io);
        }
        io.bytes(&mut self.tmem[..]);
    }
}

/// Clean-room zero-import Nintendo 64 RDP backend emitting `"N64R"` command packets.
pub struct PacketRdp {
    bytes: Vec<u8>,
    ninth: Vec<u8>,
    regs: RdpRegs,
    scale: u32,
    fxaa: bool,
    reset_targets_flag: bool,

    // Track which framebuffer RDRAM addresses received RDP draws vs CPU RDRAM writes.
    rdp_drawn_addrs: Vec<u32>,
    // Known GPU color framebuffers with last-drawn frame generation (for GPU-side FB-as-texture
    // effects and bounds-checked async GPU->RDRAM writeback).
    known_fbs: Vec<KnownFb>,
    // Active TMEM ranges populated from a GPU color framebuffer instead of CPU RDRAM.
    fb_tex_refs: Vec<FbTexRef>,
    // Track known Z-buffer RDRAM addresses so FillRect clears targeting Z become GPU depth clears.
    z_addrs: Vec<u32>,
    last_frame_z_addr: u32,

    // 1024-slot content-hashed 4 KiB TMEM cache mirrored on the browser GPU.
    tmem_cache: Box<[TmemCacheEntry; TMEM_CACHE_SLOTS]>,
    tmem_tick: u64,
    frame_gen: u64,
    tmem_dirty: bool,
    cached_tmem_hash: u64,

    // Per-frame packet recording queues (flushed on `write_packet`).
    tmem_uploads: Vec<TmemUpload>,
    targets: Vec<TargetDesc>,
    draw_ops: Vec<DrawOp>,
    verts: Vec<f32>,
    lod_tile_sets: Vec<[[u32; 4]; 8]>,
}

/// Savestate payload for [`PacketRdp`] (RDRAM bytes are saved by `n64emu-core`).
pub struct PacketRdpState {
    ninth: Vec<u8>,
    regs: RdpRegs,
}

impl std::fmt::Debug for PacketRdp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacketRdp")
            .field("rdram_bytes", &self.bytes.len())
            .field("scale", &self.scale)
            .field("fxaa", &self.fxaa)
            .field("queued_ops", &self.draw_ops.len())
            .finish()
    }
}

#[inline]
fn sign_extend(val: u64, bits: u32) -> i32 {
    let shift = 64 - bits;
    ((val << shift) as i64 >> shift) as i32
}

#[inline]
fn fxhash_tmem(tmem: &[u8; 4096]) -> u64 {
    let mut h: u64 = 0x517C_C1B7_2722_0A95;
    for chunk in tmem.as_chunks::<8>().0 {
        let k = u64::from_le_bytes(*chunk);
        h = (h.rotate_left(5) ^ k).wrapping_mul(0x517C_C1B7_2722_0A95);
    }
    h
}

#[inline]
fn rgba5551_to_rgba8(px: u16) -> u32 {
    let r5 = (px >> 11) & 31;
    let g5 = (px >> 6) & 31;
    let b5 = (px >> 1) & 31;
    let a = if (px & 1) != 0 { 0xFFu32 } else { 0u32 };
    let r8 = u32::from((r5 << 3) | (r5 >> 2));
    let g8 = u32::from((g5 << 3) | (g5 >> 2));
    let b8 = u32::from((b5 << 3) | (b5 >> 2));
    (r8 << 24) | (g8 << 16) | (b8 << 8) | a
}

/// Returns the number of 64-bit words in the RDP command starting with `first`
/// (US Patent 6,331,856 Appendix A).
#[must_use]
pub const fn command_length(first: u64) -> usize {
    let command = ((first >> 56) & 0x3F) as usize;
    match command {
        0x08..=0x0F => 4 + ((command >> 2) & 1) * 8 + ((command >> 1) & 1) * 8 + (command & 1) * 2,
        0x24 | 0x25 => 2,
        _ => 1,
    }
}

impl PacketRdp {
    /// Creates a new `N64R` packet RDP with `size` bytes of RDRAM.
    #[must_use]
    pub fn new(size: u32) -> Self {
        let size = size as usize;
        Self {
            bytes: vec![0; size],
            ninth: vec![0xF; size / 4],
            regs: RdpRegs::default(),
            scale: 1,
            fxaa: false,
            reset_targets_flag: true,
            rdp_drawn_addrs: Vec::with_capacity(8),
            known_fbs: Vec::with_capacity(16),
            fb_tex_refs: Vec::with_capacity(8),
            z_addrs: Vec::with_capacity(4),
            last_frame_z_addr: 0xFFFF_FFFF,
            tmem_cache: vec![TmemCacheEntry::default(); TMEM_CACHE_SLOTS]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            tmem_tick: 1,
            frame_gen: 1,
            tmem_dirty: true,
            cached_tmem_hash: 0,
            tmem_uploads: Vec::with_capacity(64),
            targets: Vec::with_capacity(8),
            draw_ops: Vec::with_capacity(512),
            verts: Vec::with_capacity(4096 * 12),
            lod_tile_sets: Vec::with_capacity(16),
        }
    }

    /// Returns the RDRAM slice.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Copies a full RDRAM snapshot into the packet backend without clearing tracked GPU color
    /// framebuffer addresses (used by shadow compare tools).
    pub fn copy_rdram_snapshot(&mut self, src: &[u8]) {
        let len = self.bytes.len().min(src.len());
        self.bytes[..len].copy_from_slice(&src[..len]);
    }

    /// Returns a mutable RDRAM sub-slice and marks overlapping GPU framebuffers as CPU-modified.
    pub fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        // If CPU/DMA writes into a tracked RDP color framebuffer (e.g. PI DMA scene load, FMV,
        // or heap reallocation), evict it so stale async `"N64F"` writebacks cannot clobber the
        // new data. Ignore whole-RDRAM borrows used by fastmem.
        let span = range.end.saturating_sub(range.start);
        if span >= 64 && (span as usize) < self.bytes.len() {
            if span >= 4096 && !self.rdp_drawn_addrs.is_empty() {
                self.rdp_drawn_addrs.retain(|&addr| {
                    let fb_end = addr.saturating_add(320 * 240 * 2);
                    !(range.start < fb_end && range.end > addr)
                });
            }
            if !self.known_fbs.is_empty() {
                self.known_fbs.retain(|fb| {
                    let bpp = if ((fb.desc.format_size >> 4) & 3) == 3 { 4u32 } else { 2u32 };
                    let fb_end = fb.desc.dram_addr.saturating_add(
                        fb.desc.width.saturating_mul(fb.drawn_height).saturating_mul(bpp),
                    );
                    !(range.start < fb_end && range.end > fb.desc.dram_addr)
                });
            }
        }
        let start = range.start as usize;
        let end = (range.end as usize).min(self.bytes.len());
        if start <= end { &mut self.bytes[start..end] } else { &mut [] }
    }

    /// Returns the ninth bits for the 4-byte word at `address`.
    #[must_use]
    pub fn ninth(&self, address: u32) -> u8 {
        self.ninth.get((address as usize) / 4).copied().unwrap_or(0)
    }

    /// Sets the ninth bits for the 4-byte word at `address`.
    pub fn set_ninth(&mut self, address: u32, bits: u8) {
        if let Some(slot) = self.ninth.get_mut((address as usize) / 4) {
            *slot = bits;
        }
    }

    /// Sets the internal render scale (`1..=8`).
    pub fn set_render_scale(&mut self, scale: u32) {
        let clamped = scale.clamp(1, 8);
        if clamped != self.scale {
            self.scale = clamped;
            self.reset_targets_flag = true;
            self.invalidate_tmem_cache();
        }
    }

    /// Returns the active render scale.
    #[must_use]
    pub const fn render_scale(&self) -> u32 {
        self.scale
    }

    /// Enables or disables FXAA in the browser presentation pass.
    pub fn set_fxaa(&mut self, on: bool) {
        self.fxaa = on;
    }

    /// Requests full GPU target + TMEM cache re-sync (e.g. after browser GPU context recreate).
    pub fn request_full_sync(&mut self) {
        self.reset_targets_flag = true;
        self.invalidate_tmem_cache();
    }

    fn invalidate_tmem_cache(&mut self) {
        for e in self.tmem_cache.iter_mut() {
            e.valid = false;
        }
        self.tmem_dirty = true;
    }

    /// Serializes RDP register/TMEM/ninth-bit state into a single `PRDP` section so all RDP
    /// backends (`RDP `, `PRDP`, `NRDP`) occupy one section slot in portable savestates.
    pub fn save_state(&mut self, io: &mut StateIo) {
        io.section(*b"PRDP", 2, |io, _| {
            self.regs.state_fields(io);
            io.bytes(&mut self.ninth);
        });
    }

    /// Reads savestate into an isolated [`PacketRdpState`]. Accepts native `PRDP` (v1/v2),
    /// legacy `NR9B`+`PRDP`, and cross-platform desktop `RDP ` / headless `NRDP` sections.
    #[must_use]
    pub fn read_state(&self, io: &mut StateIo) -> PacketRdpState {
        let mut ninth = vec![0xFu8; self.ninth.len()];
        let mut regs = RdpRegs::default();
        match io.peek_section() {
            Some(tag) if tag == *b"RDP " || tag == *b"NRDP" => {
                io.skip_section();
            }
            Some(tag) if tag == *b"NR9B" => {
                io.section(*b"NR9B", 1, |io, _| io.bytes(&mut ninth));
                io.section(*b"PRDP", 1, |io, _| regs.state_fields(io));
            }
            _ => {
                io.section(*b"PRDP", 2, |io, ver| {
                    regs.state_fields(io);
                    if ver >= 2 {
                        io.bytes(&mut ninth);
                    }
                });
            }
        }
        PacketRdpState { ninth, regs }
    }

    /// Applies a validated [`PacketRdpState`] and resets GPU caches cleanly.
    pub fn replace_state(&mut self, read: PacketRdpState) {
        self.ninth = read.ninth;
        self.regs = read.regs;
        self.reset_targets_flag = true;
        self.invalidate_tmem_cache();
        self.rdp_drawn_addrs.clear();
        self.known_fbs.clear();
        self.fb_tex_refs.clear();
        self.z_addrs.clear();
        self.clear_frame_queues();
    }

    fn clear_frame_queues(&mut self) {
        self.tmem_uploads.clear();
        self.targets.clear();
        self.draw_ops.clear();
        self.verts.clear();
        self.lod_tile_sets.clear();
    }

    fn intern_lod_tiles(&mut self, base_tile: usize) -> u32 {
        let mut set = [[0u32; 4]; 8];
        for (k, dst) in set.iter_mut().enumerate() {
            *dst = self.regs.tiles[(base_tile + k) & 7].pack();
        }
        if let Some((idx, _)) =
            self.lod_tile_sets.iter().enumerate().rev().take(8).find(|(_, s)| **s == set)
        {
            return idx as u32;
        }
        let idx = self.lod_tile_sets.len() as u32;
        self.lod_tile_sets.push(set);
        idx
    }

    fn intern_tmem_slot(&mut self) -> u32 {
        if self.tmem_dirty {
            self.cached_tmem_hash = fxhash_tmem(&self.regs.tmem);
            self.tmem_dirty = false;
        }
        let hash = self.cached_tmem_hash;
        self.tmem_tick = self.tmem_tick.wrapping_add(1);
        let tick = self.tmem_tick;

        for (i, entry) in self.tmem_cache.iter_mut().enumerate() {
            if entry.valid && entry.hash == hash {
                entry.last_used = tick;
                entry.used_frame = self.frame_gen;
                return i as u32;
            }
        }

        // Evict an invalid slot first, then prefer the oldest slot NOT used in the current frame
        // so intra-frame TMEM uploads never overwrite a slot referenced by an earlier draw op.
        let mut victim = None;
        let mut oldest_prev = u64::MAX;
        let mut oldest_any = u64::MAX;
        let mut victim_any = 0usize;
        for (i, entry) in self.tmem_cache.iter().enumerate() {
            if !entry.valid {
                victim = Some(i);
                break;
            }
            if entry.used_frame < self.frame_gen && entry.last_used < oldest_prev {
                oldest_prev = entry.last_used;
                victim = Some(i);
            }
            if entry.last_used < oldest_any {
                oldest_any = entry.last_used;
                victim_any = i;
            }
        }
        let victim = victim.unwrap_or(victim_any);

        self.tmem_cache[victim] =
            TmemCacheEntry { hash, last_used: tick, used_frame: self.frame_gen, valid: true };
        let mut copy: Box<[u8; 4096]> = vec![0u8; 4096].into_boxed_slice().try_into().unwrap();
        copy.copy_from_slice(&self.regs.tmem[..]);
        self.tmem_uploads.push(TmemUpload { slot: victim as u32, data: copy });
        victim as u32
    }

    fn intern_target(&mut self, addr: u32, width: u32, height: u32, format_size: u32) -> u32 {
        let w = width.clamp(1, 1024);
        let h = height.clamp(1, 1024);
        if let Some((idx, t)) =
            self.targets.iter_mut().enumerate().find(|(_, t)| t.dram_addr == addr)
        {
            t.width = t.width.max(w);
            t.height = t.height.max(h);
            return idx as u32;
        }
        let idx = self.targets.len() as u32;
        self.targets.push(TargetDesc { dram_addr: addr, width: w, height: h, format_size });
        idx
    }

    /// Applies an asynchronous `"N64F"` 1x GPU framebuffer writeback payload into RDRAM so
    /// CPU-readback effects (such as Mario Kart 64's Luigi Raceway jumbotron, Banjo-Kazooie's
    /// puzzle pieces, and Pokemon Snap photos) see rendered GPU pixels.
    ///
    /// Payload layout: 16-byte little-endian header `[dram_addr, width, height, bpp]` followed by
    /// `width * height * bpp` big-endian N64 framebuffer bytes (`bpp` = `2` for RGBA5551 or `4`
    /// for RGBA8888). Clamps the written height to the actual scissored height (`drawn_height`),
    /// never crosses another active framebuffer or the 4 MiB bank boundary, and rejects stale or
    /// DMA-overwritten addresses so late async readbacks never clobber CPU code or heap.
    pub fn apply_fb_writeback(&mut self, data: &[u8]) -> bool {
        if data.len() < 16 {
            return false;
        }
        let dram_addr = u32::from_le_bytes(data[0..4].try_into().unwrap()) & 0x00FF_FFFF;
        let width = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let height = u32::from_le_bytes(data[8..12].try_into().unwrap());
        let bpp = u32::from_le_bytes(data[12..16].try_into().unwrap());
        if width == 0 || height == 0 || !matches!(bpp, 2 | 4) {
            return false;
        }
        let Some(payload_len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(bpp as usize))
        else {
            return false;
        };
        if data.len() < 16 + payload_len {
            return false;
        }
        let Some(fb) = self.known_fbs.iter().copied().find(|fb| {
            fb.desc.dram_addr == dram_addr && self.frame_gen.saturating_sub(fb.last_frame) <= 2
        }) else {
            return false;
        };
        let fb_bpp = if ((fb.desc.format_size >> 4) & 3) == 3 { 4u32 } else { 2u32 };
        if bpp != fb_bpp || width != fb.desc.width {
            return false;
        }
        // Never write more rows than were actually drawn (prevents e.g. 304x228 -> 304x240
        // inflation from overrunning past 0x400000 or into adjacent heap/framebuffers).
        let mut max_end = self.bytes.len() as u32;
        if dram_addr < 0x0040_0000 {
            max_end = max_end.min(0x0040_0000);
        }
        for other in &self.known_fbs {
            if other.desc.dram_addr > dram_addr {
                max_end = max_end.min(other.desc.dram_addr);
            }
        }
        let row_bytes = width.saturating_mul(bpp);
        let max_rows_by_addr = max_end.saturating_sub(dram_addr) / row_bytes.max(1);
        let write_h = height.min(fb.drawn_height).min(max_rows_by_addr);
        if write_h == 0 {
            return false;
        }
        let write_len = (write_h as usize) * (row_bytes as usize);
        let start = dram_addr as usize;
        let Some(end) = start.checked_add(write_len) else {
            return false;
        };
        if end > self.bytes.len() {
            return false;
        }
        self.bytes[start..end].copy_from_slice(&data[16..16 + write_len]);
        true
    }

    fn note_rdp_drawn(
        &mut self,
        addr: u32,
        width: u32,
        height: u32,
        drawn_height: u32,
        format_size: u32,
    ) {
        if !self.rdp_drawn_addrs.contains(&addr) {
            if self.rdp_drawn_addrs.len() >= 16 {
                self.rdp_drawn_addrs.remove(0);
            }
            self.rdp_drawn_addrs.push(addr);
        }
        if let Some(fb) = self.known_fbs.iter_mut().find(|fb| fb.desc.dram_addr == addr) {
            fb.desc.width = fb.desc.width.max(width);
            fb.desc.height = fb.desc.height.max(height);
            fb.desc.format_size = format_size;
            fb.drawn_height = fb.drawn_height.max(drawn_height);
            fb.last_frame = self.frame_gen;
        } else {
            if self.known_fbs.len() >= 16 {
                self.known_fbs.remove(0);
            }
            self.known_fbs.push(KnownFb {
                desc: TargetDesc { dram_addr: addr, width, height, format_size },
                drawn_height,
                last_frame: self.frame_gen,
            });
        }
    }

    /// Finds a previously RDP-drawn GPU color framebuffer containing `tex_addr`.
    fn find_known_fb(&self, tex_addr: u32) -> Option<(TargetDesc, u32, u32)> {
        for &known in self.known_fbs.iter().rev() {
            let fb = known.desc;
            let bpp = if ((fb.format_size >> 4) & 3) == 3 { 4u32 } else { 2u32 };
            let fb_bytes = fb.width.saturating_mul(fb.height).saturating_mul(bpp);
            if tex_addr >= fb.dram_addr && tex_addr < fb.dram_addr.saturating_add(fb_bytes) {
                let px_off = (tex_addr - fb.dram_addr) / bpp;
                let base_y = px_off / fb.width.max(1);
                let base_x = px_off % fb.width.max(1);
                return Some((fb, base_x, base_y));
            }
        }
        None
    }

    fn clear_fb_tex_range(&mut self, tmem_base: u16, tmem_end: u16) {
        self.fb_tex_refs.retain(|r| r.tmem_end <= tmem_base || r.tmem_base >= tmem_end);
    }

    fn record_fb_tex_ref(
        &mut self,
        tmem_base: u16,
        tmem_end: u16,
        fb_addr: u32,
        src_x: u32,
        src_y: u32,
    ) {
        self.clear_fb_tex_range(tmem_base, tmem_end);
        self.fb_tex_refs.push(FbTexRef { tmem_base, tmem_end, fb_addr, src_x, src_y });
    }

    /// Resolves a GPU framebuffer texture reference for `tile`, interning its source target.
    fn resolve_fb_tex0(&mut self, tile: &Tile) -> Option<(u32, u32)> {
        let base = tile.tmem.saturating_mul(8);
        let found = self
            .fb_tex_refs
            .iter()
            .rev()
            .find(|r| base >= r.tmem_base && base < r.tmem_end)
            .copied()?;
        let fb = self.known_fbs.iter().find(|f| f.desc.dram_addr == found.fb_addr)?.desc;
        let fb_target_idx = self.intern_target(fb.dram_addr, fb.width, fb.height, fb.format_size);
        let origin = (found.src_x & 0xFFFF) | ((found.src_y & 0xFFFF) << 16);
        Some((fb_target_idx, origin))
    }

    fn note_z_addr(&mut self, addr: u32) {
        self.last_frame_z_addr = addr;
        if !self.z_addrs.contains(&addr) {
            if self.z_addrs.len() >= 8 {
                self.z_addrs.remove(0);
            }
            self.z_addrs.push(addr);
        }
    }

    fn push_vertex(&mut self, x: f32, y: f32, z: f32, rgba: [f32; 4], stw: [f32; 3]) {
        self.verts.extend_from_slice(&[
            x, y, z, 1.0, rgba[0], rgba[1], rgba[2], rgba[3], stw[0], stw[1], stw[2], 0.0,
        ]);
    }

    /// Computes draw state flags from current `SetOtherModes` and `SetCombineMode`.
    fn current_draw_flags(&self, textured: bool, force_persp: bool) -> (u32, bool) {
        let om_hi = self.regs.om_hi;
        let om_lo = self.regs.om_lo;
        let cycle_type = (om_hi >> 20) & 3;
        let persp_tex = force_persp && ((om_hi & (1 << 19)) != 0);
        let tlut_en = (om_hi & (1 << 15)) != 0;
        let tlut_ia16 = (om_hi & (1 << 14)) != 0;
        let sample_type = (om_hi & (1 << 13)) != 0;
        let alpha_compare_en = (om_lo & 1) != 0;
        let z_source_sel = (om_lo & (1 << 2)) != 0;
        let z_compare = (om_lo & (1 << 4)) != 0;
        let z_update = (om_lo & (1 << 5)) != 0;
        let z_mode = (om_lo >> 10) & 3;
        let force_blend = (om_lo & (1 << 14)) != 0;

        // Decode blender inputs for cycle 0 and cycle 1 (US Patent 6,331,856 SetOtherModes).
        let p0 = (om_lo >> 30) & 3;
        let p1 = (om_lo >> 28) & 3;
        let a0 = (om_lo >> 26) & 3;
        let a1 = (om_lo >> 24) & 3;
        let m0 = (om_lo >> 22) & 3;
        let m1 = (om_lo >> 20) & 3;
        let b0 = (om_lo >> 18) & 3;
        let b1 = (om_lo >> 16) & 3;

        // Hardware blender framebuffer-read rule:
        // On a cycle that executes its blend equation (`force_blend` or cycle 0 of 2-cycle mode),
        // memory is blended when `P == MEM && A != 0` or `M == MEM && B != 0`.
        // On the final cycle when `force_blend == false`, full-coverage interior pixels bypass
        // blending and only keep memory if `P == MEM`.
        let cycle_blends_mem = |p: u32, a: u32, m: u32, b: u32, all: bool| -> bool {
            if all { (p == 1 && a != 3) || (m == 1 && b != 3) } else { p == 1 }
        };
        let alpha_blend = match cycle_type {
            0 => cycle_blends_mem(p0, a0, m0, b0, force_blend),
            1 => {
                cycle_blends_mem(p0, a0, m0, b0, true)
                    || cycle_blends_mem(p1, a1, m1, b1, force_blend)
            }
            _ => false,
        };

        // Alpha compare: bit 0 enables threshold/dither compare (shader inspects `om_lo & 3`).
        let alpha_compare = alpha_compare_en;

        // Detect whether the combiner references TEXEL1 in 2-cycle mode.
        let use_tile1 = cycle_type == 1 && combiner_uses_tex1(self.regs.cc_hi, self.regs.cc_lo);

        let mut flags = cycle_type & 3;
        if persp_tex {
            flags |= DRAW_FLAG_PERSP_TEX;
        }
        if tlut_en {
            flags |= DRAW_FLAG_TLUT_EN;
        }
        if tlut_ia16 {
            flags |= DRAW_FLAG_TLUT_IA16;
        }
        if sample_type {
            flags |= DRAW_FLAG_BILERP;
        }
        if z_compare && cycle_type < 2 {
            flags |= DRAW_FLAG_Z_COMPARE;
        }
        if z_update && cycle_type < 2 {
            flags |= DRAW_FLAG_Z_UPDATE;
        }
        if z_mode == 3 && z_compare && cycle_type < 2 {
            flags |= DRAW_FLAG_Z_DECAL;
        }
        if alpha_compare {
            flags |= DRAW_FLAG_ALPHA_COMPARE;
        }
        if alpha_blend {
            flags |= DRAW_FLAG_ALPHA_BLEND;
        }
        if z_source_sel {
            flags |= DRAW_FLAG_USE_PRIM_Z;
        }
        if textured {
            flags |= DRAW_FLAG_TEXTURED;
        }
        if use_tile1 {
            flags |= DRAW_FLAG_USE_TILE1;
        }
        (flags, use_tile1)
    }

    fn current_scissor_packed(&self) -> (u32, u32) {
        let cycle_type = (self.regs.om_hi >> 20) & 3;
        let x0 = u32::from(self.regs.scissor_xh >> 2);
        let y0 = u32::from(self.regs.scissor_yh >> 2);
        let (x1, y1) = if cycle_type >= 2 {
            // FILL and COPY modes ignore the 2 fractional scissor bits and include `xl >> 2`, `yl >> 2`.
            (u32::from((self.regs.scissor_xl >> 2) + 1), u32::from((self.regs.scissor_yl >> 2) + 1))
        } else {
            // Round exclusive integer scissor bounds up so fractional bounds like 319.75 include 319.
            (
                u32::from(self.regs.scissor_xl.saturating_add(3) >> 2),
                u32::from(self.regs.scissor_yl.saturating_add(3) >> 2),
            )
        };
        (x0 | (y0 << 16), x1 | (y1 << 16))
    }

    fn decode_fill_color_rgba8(&self) -> u32 {
        match self.regs.color_size {
            3 => self.regs.fill_color,
            2 => rgba5551_to_rgba8((self.regs.fill_color >> 16) as u16),
            1 => {
                let c = (self.regs.fill_color >> 24) & 0xFF;
                (c << 24) | (c << 16) | (c << 8) | 0xFF
            }
            _ => 0x0000_00FF,
        }
    }

    fn exec_load_tile(&mut self, w0: u64) {
        let uls = ((w0 >> 44) & 0xFFF) as usize;
        let ult = ((w0 >> 32) & 0xFFF) as usize;
        let tile_idx = ((w0 >> 24) & 7) as usize;
        let lrs = ((w0 >> 12) & 0xFFF) as usize;
        let lrt = (w0 & 0xFFF) as usize;

        let t = &mut self.regs.tiles[tile_idx];
        t.uls = uls as u16;
        t.ult = ult as u16;
        t.lrs = lrs as u16;
        t.lrt = lrt as u16;

        let tile = *t;
        let x0 = uls >> 2;
        let y0 = ult >> 2;
        let x1 = lrs >> 2;
        let y1 = lrt >> 2;
        if x1 < x0 || y1 < y0 {
            return;
        }
        let tex_w = usize::from(self.regs.tex_width).max(1);
        let tex_addr = (self.regs.tex_addr & 0x00FF_FFFF) as usize;
        let tmem_base = usize::from(tile.tmem) * 8;
        let line_bytes = usize::from(tile.line) * 8;
        let size = self.regs.tex_size;

        // Track GPU framebuffer-as-texture loads (e.g. Mario Kart 64 jumbotron, OOT pause screen).
        let tmem_span = ((y1 - y0 + 1) * line_bytes.max(8)).min(4096);
        let tmem_end = (tmem_base + tmem_span).min(4096) as u16;
        if let Some((fb, base_x, base_y)) = self.find_known_fb(tex_addr as u32) {
            self.record_fb_tex_ref(
                tmem_base as u16,
                tmem_end,
                fb.dram_addr,
                base_x + x0 as u32,
                base_y + y0 as u32,
            );
        } else {
            self.clear_fb_tex_range(tmem_base as u16, tmem_end);
        }

        let rdram = &self.bytes;
        let rdram_len = rdram.len();

        for row in 0..=(y1 - y0) {
            let src_y = y0 + row;
            let tmem_row = tmem_base + row * line_bytes;
            let xor = (row & 1) << 2;

            match size {
                // 4-bit texels
                0 => {
                    let count = (x1 - x0 + 1).div_ceil(2);
                    for bi in 0..count {
                        let sx = x0 + bi * 2;
                        let dram = tex_addr + (src_y * tex_w + sx) / 2;
                        let byte = if dram < rdram_len { rdram[dram] } else { 0 };
                        let dst = (tmem_row + bi) ^ xor;
                        self.regs.tmem[dst & 0xFFF] = byte;
                    }
                }
                // 8-bit texels
                1 => {
                    for dx in 0..=(x1 - x0) {
                        let dram = tex_addr + src_y * tex_w + (x0 + dx);
                        let byte = if dram < rdram_len { rdram[dram] } else { 0 };
                        let dst = (tmem_row + dx) ^ xor;
                        self.regs.tmem[dst & 0xFFF] = byte;
                    }
                }
                // 16-bit texels
                2 => {
                    for dx in 0..=(x1 - x0) {
                        let dram = tex_addr + (src_y * tex_w + (x0 + dx)) * 2;
                        let b0 = if dram < rdram_len { rdram[dram] } else { 0 };
                        let b1 = if dram + 1 < rdram_len { rdram[dram + 1] } else { 0 };
                        let dst = (tmem_row + dx * 2) ^ xor;
                        self.regs.tmem[dst & 0xFFF] = b0;
                        self.regs.tmem[(dst + 1) & 0xFFF] = b1;
                    }
                }
                // 32-bit RGBA32 (split RG in low 2 KiB, BA in high 2 KiB)
                3 => {
                    for dx in 0..=(x1 - x0) {
                        let dram = tex_addr + (src_y * tex_w + (x0 + dx)) * 4;
                        let r = if dram < rdram_len { rdram[dram] } else { 0 };
                        let g = if dram + 1 < rdram_len { rdram[dram + 1] } else { 0 };
                        let b = if dram + 2 < rdram_len { rdram[dram + 2] } else { 0 };
                        let a = if dram + 3 < rdram_len { rdram[dram + 3] } else { 0 };
                        let lo = ((tmem_row + dx * 2) ^ xor) & 0x7FF;
                        self.regs.tmem[lo] = r;
                        self.regs.tmem[(lo + 1) & 0x7FF] = g;
                        self.regs.tmem[0x800 | lo] = b;
                        self.regs.tmem[0x800 | ((lo + 1) & 0x7FF)] = a;
                    }
                }
                _ => {}
            }
        }
        self.tmem_dirty = true;
    }

    fn exec_load_block(&mut self, w0: u64) {
        let uls = ((w0 >> 44) & 0xFFF) as usize;
        let ult = ((w0 >> 32) & 0xFFF) as usize;
        let tile_idx = ((w0 >> 24) & 7) as usize;
        let lrs = ((w0 >> 12) & 0xFFF) as usize;
        let dxt = (w0 & 0xFFF) as usize;

        let t = &mut self.regs.tiles[tile_idx];
        t.uls = uls as u16;
        t.ult = ult as u16;
        t.lrs = lrs as u16;
        t.lrt = dxt as u16;

        let tmem_base = usize::from(t.tmem) * 8;
        let size = self.regs.tex_size;
        let tex_w = usize::from(self.regs.tex_width).max(1);
        let tex_addr = (self.regs.tex_addr & 0x00FF_FFFF) as usize;
        let count_texels = lrs.saturating_sub(uls) + 1;
        let bytes_len = match size {
            0 => count_texels.div_ceil(2),
            1 => count_texels,
            2 => count_texels * 2,
            3 => count_texels * 4,
            _ => 0,
        };
        let qwords = bytes_len.div_ceil(8).min(512);
        let tmem_end = (tmem_base + qwords * 8).min(4096) as u16;
        if let Some((fb, base_x, base_y)) = self.find_known_fb(tex_addr as u32) {
            self.record_fb_tex_ref(
                tmem_base as u16,
                tmem_end,
                fb.dram_addr,
                base_x + uls as u32,
                base_y + ult as u32,
            );
        } else {
            self.clear_fb_tex_range(tmem_base as u16, tmem_end);
        }
        let start_byte = match size {
            0 => tex_addr + (ult * tex_w + uls) / 2,
            1 => tex_addr + (ult * tex_w + uls),
            2 => tex_addr + (ult * tex_w + uls) * 2,
            3 => tex_addr + (ult * tex_w + uls) * 4,
            _ => tex_addr,
        };

        let rdram = &self.bytes;
        let rdram_len = rdram.len();
        let mut t_acc = 0usize;

        for q in 0..qwords {
            let odd = (t_acc >> 11) & 1;
            let xor = odd << 2;
            let src = start_byte + q * 8;
            if size == 3 {
                // RGBA32: 2 texels (8 bytes) -> 4 bytes RG in low TMEM, 4 bytes BA in high TMEM.
                let dst_lo = (tmem_base + q * 4) & 0x7FF;
                for i in 0..2 {
                    let s = src + i * 4;
                    let r = if s < rdram_len { rdram[s] } else { 0 };
                    let g = if s + 1 < rdram_len { rdram[s + 1] } else { 0 };
                    let b = if s + 2 < rdram_len { rdram[s + 2] } else { 0 };
                    let a = if s + 3 < rdram_len { rdram[s + 3] } else { 0 };
                    let d = (dst_lo + i * 2) ^ xor;
                    self.regs.tmem[d & 0x7FF] = r;
                    self.regs.tmem[(d + 1) & 0x7FF] = g;
                    self.regs.tmem[0x800 | (d & 0x7FF)] = b;
                    self.regs.tmem[0x800 | ((d + 1) & 0x7FF)] = a;
                }
            } else {
                let dst_base = tmem_base + q * 8;
                for b_i in 0..8 {
                    let byte = if src + b_i < rdram_len { rdram[src + b_i] } else { 0 };
                    let dst = (dst_base + b_i) ^ xor;
                    self.regs.tmem[dst & 0xFFF] = byte;
                }
            }
            t_acc = t_acc.wrapping_add(dxt);
        }
        self.tmem_dirty = true;
    }

    fn exec_load_tlut(&mut self, w0: u64) {
        let uls = ((w0 >> 44) & 0xFFF) as usize;
        let ult = ((w0 >> 32) & 0xFFF) as usize;
        let tile_idx = ((w0 >> 24) & 7) as usize;
        let lrs = ((w0 >> 12) & 0xFFF) as usize;
        let lrt = (w0 & 0xFFF) as usize;

        let t = &mut self.regs.tiles[tile_idx];
        t.uls = uls as u16;
        t.ult = ult as u16;
        t.lrs = lrs as u16;
        t.lrt = lrt as u16;

        let tmem_base = usize::from(t.tmem) * 8;
        let count = ((lrs >> 2).saturating_sub(uls >> 2) + 1).min(256);
        let tex_addr = (self.regs.tex_addr & 0x00FF_FFFF) as usize;
        let tex_w = usize::from(self.regs.tex_width).max(1);
        let start = tex_addr + ((ult >> 2) * tex_w + (uls >> 2)) * 2;
        let rdram = &self.bytes;
        let rdram_len = rdram.len();

        for i in 0..count {
            let src = start + i * 2;
            let hi = if src < rdram_len { rdram[src] } else { 0 };
            let lo = if src + 1 < rdram_len { rdram[src + 1] } else { 0 };
            // N64 LoadTlut replicates each 16-bit entry across all 4 halfwords of its 64-bit TMEM quadword.
            let dst = (tmem_base + i * 8) & 0xFF8;
            for rep in 0..4 {
                self.regs.tmem[dst + rep * 2] = hi;
                self.regs.tmem[dst + rep * 2 + 1] = lo;
            }
        }
        self.tmem_dirty = true;
    }

    fn exec_fill_rect(&mut self, w0: u64) {
        let xl_raw = ((w0 >> 44) & 0xFFF) as u32;
        let yl_raw = ((w0 >> 32) & 0xFFF) as u32;
        let xh_raw = ((w0 >> 12) & 0xFFF) as u32;
        let yh_raw = (w0 & 0xFFF) as u32;

        let cycle_type = (self.regs.om_hi >> 20) & 3;
        let (x0, y0, x1, y1) = if cycle_type >= 2 {
            // COPY and FILL ignore the 2 fractional bits and are inclusive of xl/yl.
            (
                (xh_raw >> 2) as f32,
                (yh_raw >> 2) as f32,
                ((xl_raw >> 2) + 1) as f32,
                ((yl_raw >> 2) + 1) as f32,
            )
        } else {
            (xh_raw as f32 / 4.0, yh_raw as f32 / 4.0, xl_raw as f32 / 4.0, yl_raw as f32 / 4.0)
        };
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let target_addr = self.regs.color_addr & 0x00FF_FFFF;
        let is_z_clear = cycle_type == 3
            && (target_addr == self.regs.z_addr
                || self.z_addrs.contains(&target_addr)
                || (self.regs.z_addr == u32::MAX
                    && self.regs.color_size == 2
                    && self.regs.fill_color == 0xFFFC_FFFC));

        let scissor_h = ((self.regs.scissor_yl >> 2) as u32).max(1);
        let raw_h = (y1.ceil().max(1.0) as u32).min(scissor_h).max(1);
        let height_est = if raw_h >= 160 { raw_h.max(240) } else { raw_h };
        let width = u32::from(self.regs.color_width).max(1);
        let format_size =
            u32::from(self.regs.color_format) | (u32::from(self.regs.color_size) << 4);

        // Mirror FILL-mode FillRects synchronously into RDRAM (clipped to scissor) so CPU/RSP
        // readbacks of cleared Z-buffers and solid fills (e.g. Rareware titles) match hardware.
        if cycle_type == 3 && matches!(self.regs.color_size, 2 | 3) {
            let stride = width as usize;
            let base = target_addr as usize;
            let sc_x0 = ((self.regs.scissor_xh >> 2) as usize).min(stride);
            let sc_x1 = ((self.regs.scissor_xl >> 2) as usize).min(stride);
            let sc_y0 = (self.regs.scissor_yh >> 2) as usize;
            let sc_y1 = (self.regs.scissor_yl >> 2) as usize;
            let x_lo = (x0 as usize).max(sc_x0).min(stride);
            let x_hi = (x1 as usize).min(sc_x1).min(stride);
            let y_lo = (y0 as usize).max(sc_y0);
            let y_hi = (y1 as usize).min(sc_y1);
            let mem_len = self.bytes.len();
            if x_lo < x_hi && y_lo < y_hi {
                if self.regs.color_size == 2 {
                    let hi_be = ((self.regs.fill_color >> 16) as u16).to_be_bytes();
                    let lo_be = (self.regs.fill_color as u16).to_be_bytes();
                    for row in y_lo..y_hi {
                        let row_start = base + (row * stride + x_lo) * 2;
                        let row_end = base + (row * stride + x_hi) * 2;
                        if row_end <= mem_len {
                            for (i, px) in self.bytes[row_start..row_end]
                                .as_chunks_mut::<2>()
                                .0
                                .iter_mut()
                                .enumerate()
                            {
                                *px = if ((x_lo + i) & 1) == 0 { hi_be } else { lo_be };
                            }
                        }
                    }
                } else {
                    let c_be = self.regs.fill_color.to_be_bytes();
                    for row in y_lo..y_hi {
                        let row_start = base + (row * stride + x_lo) * 4;
                        let row_end = base + (row * stride + x_hi) * 4;
                        if row_end <= mem_len {
                            for px in self.bytes[row_start..row_end].as_chunks_mut::<4>().0 {
                                *px = c_be;
                            }
                        }
                    }
                }
            }
        }

        let (op_kind, target_idx) = if is_z_clear {
            self.note_z_addr(target_addr);
            (OP_CLEAR_DEPTH, u32::MAX)
        } else {
            self.note_rdp_drawn(target_addr, width, height_est, raw_h, format_size);
            (OP_DRAW_TRIS, self.intern_target(target_addr, width, height_est, format_size))
        };

        let first_vertex = (self.verts.len() / 12) as u32;
        let z = f32::from(self.regs.prim_z & 0x7FFF) / 32768.0;
        // RDP rectangles carry no shade interpolator; SHADE input is zero (e.g. Pilotwings 64 borders).
        let rgba = [0.0, 0.0, 0.0, 0.0];
        let stw = [0.0, 0.0, 1.0];

        self.push_vertex(x0, y0, z, rgba, stw);
        self.push_vertex(x1, y0, z, rgba, stw);
        self.push_vertex(x0, y1, z, rgba, stw);
        self.push_vertex(x1, y0, z, rgba, stw);
        self.push_vertex(x1, y1, z, rgba, stw);
        self.push_vertex(x0, y1, z, rgba, stw);

        let (flags, _) = self.current_draw_flags(false, false);
        let (sc0, sc1) = self.current_scissor_packed();

        self.draw_ops.push(DrawOp {
            op_kind,
            target_idx,
            target_addr,
            first_vertex,
            vertex_count: 6,
            tmem_slot: u32::MAX,
            flags,
            scissor_xy0: sc0,
            scissor_xy1: sc1,
            cc_hi: self.regs.cc_hi,
            cc_lo: self.regs.cc_lo,
            env_color: self.regs.env_color,
            prim_color: self.regs.prim_color,
            blend_color: self.regs.blend_color,
            fog_color: self.regs.fog_color,
            fill_color: self.decode_fill_color_rgba8(),
            prim_lod_z: u32::from(self.regs.prim_lod_frac)
                | (u32::from(self.regs.prim_min_level) << 8)
                | (u32::from(self.regs.prim_z) << 16),
            tile0: [0; 4],
            tile1: [0; 4],
            om_hi: self.regs.om_hi,
            om_lo: self.regs.om_lo,
            fb_tex_target_idx: u32::MAX,
            fb_tex_origin: 0,
        });
    }

    fn exec_tex_rect(&mut self, w0: u64, w1: u64, flip: bool) {
        let xl_raw = ((w0 >> 44) & 0xFFF) as u32;
        let yl_raw = ((w0 >> 32) & 0xFFF) as u32;
        let tile_idx = ((w0 >> 24) & 7) as usize;
        let xh_raw = ((w0 >> 12) & 0xFFF) as u32;
        let yh_raw = (w0 & 0xFFF) as u32;

        let s0_raw = sign_extend(w1 >> 48, 16) as f32 / 32.0;
        let t0_raw = sign_extend(w1 >> 32, 16) as f32 / 32.0;
        let dsdx_raw = sign_extend(w1 >> 16, 16) as f32 / 1024.0;
        let dtdy = sign_extend(w1, 16) as f32 / 1024.0;

        let cycle_type = (self.regs.om_hi >> 20) & 3;
        let (x0, y0, x1, y1, dsdx) = if cycle_type >= 2 {
            // In COPY mode, hardware ignores the 2 fractional bits, xl/yl are inclusive, and dsdx is 4x.
            (
                (xh_raw >> 2) as f32,
                (yh_raw >> 2) as f32,
                ((xl_raw >> 2) + 1) as f32,
                ((yl_raw >> 2) + 1) as f32,
                dsdx_raw / 4.0,
            )
        } else {
            (
                xh_raw as f32 / 4.0,
                yh_raw as f32 / 4.0,
                xl_raw as f32 / 4.0,
                yl_raw as f32 / 4.0,
                dsdx_raw,
            )
        };
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        // Exact 1:1 2D pixel-aligned TexRects (e.g. Mario Kart 64 2-px splash strips, HUD tiles,
        // bitmap fonts) evaluate at integer texel centers (fx=0, fy=0) on real 1x N64 hardware.
        // Keeping them point-sampled prevents bilinear wrap bleed / black lines across tile seams
        // at both 1x and upscaled 2x/4x resolutions.
        let is_exact_1to1 = !flip
            && (dsdx - 1.0).abs() < 1e-4
            && (dtdy - 1.0).abs() < 1e-4
            && (x0 - x0.floor()).abs() < 1e-4
            && (y0 - y0.floor()).abs() < 1e-4
            && (s0_raw - s0_raw.round()).abs() < 1e-4
            && (t0_raw - t0_raw.round()).abs() < 1e-4;

        let (mut flags, _) = self.current_draw_flags(true, false);
        if is_exact_1to1 {
            flags &= !DRAW_FLAG_BILERP;
        }

        let w = x1 - x0;
        let h = y1 - y0;
        // On N64 RDP hardware, TexRect S/T step from the integer pixel origin `(x0.floor(), y0.floor())`,
        // not from fractional `(x0, y0)`. Align GPU subpixel centers (`ix + 0.5 / scale`) to N64's
        // subpixel grid so 1x stays exact and upscaled 2x/4x never step negative into wrapped rows.
        let bilerp_active = (flags & DRAW_FLAG_BILERP) != 0 && cycle_type < 2;
        let sub_bias = 0.5 / self.scale.clamp(1, 8) as f32;
        let (s0, t0) = if bilerp_active {
            let x_bias = (x0 - x0.floor()) - sub_bias;
            let y_bias = (y0 - y0.floor()) - sub_bias;
            (s0_raw + x_bias * dsdx + 1e-4, t0_raw + y_bias * dtdy + 1e-4)
        } else {
            (s0_raw, t0_raw)
        };
        let (s_tl, t_tl, s_tr, t_tr, s_bl, t_bl, s_br, t_br) = if flip {
            let s1 = s0 + h * dsdx;
            let t1 = t0 + w * dtdy;
            (s0, t0, s0, t1, s1, t0, s1, t1)
        } else {
            let s1 = s0 + w * dsdx;
            let t1 = t0 + h * dtdy;
            (s0, t0, s1, t0, s0, t1, s1, t1)
        };

        let target_addr = self.regs.color_addr & 0x00FF_FFFF;
        let scissor_h = ((self.regs.scissor_yl >> 2) as u32).max(1);
        let raw_h = (y1.ceil().max(1.0) as u32).min(scissor_h).max(1);
        let height_est = if raw_h >= 160 { raw_h.max(240) } else { raw_h };
        let width = u32::from(self.regs.color_width).max(1);
        let format_size =
            u32::from(self.regs.color_format) | (u32::from(self.regs.color_size) << 4);
        self.note_rdp_drawn(target_addr, width, height_est, raw_h, format_size);
        let target_idx = self.intern_target(target_addr, width, height_est, format_size);

        let tile0_desc = self.regs.tiles[tile_idx];
        let (fb_tex_target_idx, fb_tex_origin) =
            if let Some((fb_idx, origin)) = self.resolve_fb_tex0(&tile0_desc) {
                flags |= DRAW_FLAG_FB_TEX0;
                (fb_idx, origin)
            } else {
                (u32::MAX, 0)
            };
        let tmem_slot =
            if (flags & DRAW_FLAG_FB_TEX0) != 0 { u32::MAX } else { self.intern_tmem_slot() };

        let first_vertex = (self.verts.len() / 12) as u32;
        let z = f32::from(self.regs.prim_z & 0x7FFF) / 32768.0;
        let rgba = [0.0, 0.0, 0.0, 0.0];

        self.push_vertex(x0, y0, z, rgba, [s_tl, t_tl, 1.0]);
        self.push_vertex(x1, y0, z, rgba, [s_tr, t_tr, 1.0]);
        self.push_vertex(x0, y1, z, rgba, [s_bl, t_bl, 1.0]);
        self.push_vertex(x1, y0, z, rgba, [s_tr, t_tr, 1.0]);
        self.push_vertex(x1, y1, z, rgba, [s_br, t_br, 1.0]);
        self.push_vertex(x0, y1, z, rgba, [s_bl, t_bl, 1.0]);

        let (sc0, sc1) = self.current_scissor_packed();
        // When upscaling (`scale > 1`), a bilerp TexRect drawing a single non-repeating tile strip
        // (such as Mario Kart 64's scaled map preview thumbnails, 4px tall with dtdy=2.0 on an
        // 8-texel wrapped tile) never exceeds `tile_size - 1` at 1x, but upscaled bottom/right
        // subpixels reach `[tile_size - 1, tile_size)` and bilerp-wrap the last texel with row 0.
        // Clamping the non-repeating axis eliminates horizontal/vertical strip seam lines at 2x/4x
        // while remaining bit-identical at 1x.
        let mut tile0_pack = tile0_desc;
        if bilerp_active && self.scale > 1 {
            let (span_s, span_t) = if flip { (h, w) } else { (w, h) };
            let clamp_non_wrapping_axis = |cm: &mut u8,
                                           mask: u8,
                                           shift: u8,
                                           ul: u16,
                                           lr: &mut u16,
                                           c0: f32,
                                           dc: f32,
                                           span: f32| {
                if *cm == 0 && mask > 0 && shift == 0 && span >= 1.0 {
                    let size = (1u32 << mask.min(10)) as f32;
                    let ul_f = f32::from(ul) * 0.25;
                    let c_end_1x = c0 + (span - 1.0) * dc;
                    let c_min = c0.min(c_end_1x) - ul_f;
                    let c_max = c0.max(c_end_1x) - ul_f;
                    if c_min >= -1e-3
                        && c_max <= size - 1.0 + 1e-3
                        && span * dc.abs() <= size + 1e-3
                    {
                        *cm |= 2;
                        let max_lr = ul.saturating_add(((1u16 << mask.min(10)) - 1) << 2);
                        *lr = (*lr).min(max_lr);
                    }
                }
            };
            clamp_non_wrapping_axis(
                &mut tile0_pack.cm_s,
                tile0_pack.mask_s,
                tile0_pack.shift_s,
                tile0_pack.uls,
                &mut tile0_pack.lrs,
                s0_raw,
                dsdx,
                span_s,
            );
            clamp_non_wrapping_axis(
                &mut tile0_pack.cm_t,
                tile0_pack.mask_t,
                tile0_pack.shift_t,
                tile0_pack.ult,
                &mut tile0_pack.lrt,
                t0_raw,
                dtdy,
                span_t,
            );
        }
        let tile0 = tile0_pack.pack();
        let tile1 = self.regs.tiles[(tile_idx + 1) & 7].pack();
        let lod_en = (self.regs.om_hi & (1 << 16)) != 0;
        let fb_tex_origin = if lod_en && (flags & DRAW_FLAG_FB_TEX0) == 0 {
            self.intern_lod_tiles(tile_idx)
        } else {
            fb_tex_origin
        };

        self.draw_ops.push(DrawOp {
            op_kind: OP_DRAW_TRIS,
            target_idx,
            target_addr,
            first_vertex,
            vertex_count: 6,
            tmem_slot,
            flags,
            scissor_xy0: sc0,
            scissor_xy1: sc1,
            cc_hi: self.regs.cc_hi,
            cc_lo: self.regs.cc_lo,
            env_color: self.regs.env_color,
            prim_color: self.regs.prim_color,
            blend_color: self.regs.blend_color,
            fog_color: self.regs.fog_color,
            fill_color: self.decode_fill_color_rgba8(),
            prim_lod_z: u32::from(self.regs.prim_lod_frac)
                | (u32::from(self.regs.prim_min_level) << 8)
                | (u32::from(self.regs.prim_z) << 16),
            tile0,
            tile1,
            om_hi: self.regs.om_hi,
            om_lo: self.regs.om_lo,
            fb_tex_target_idx,
            fb_tex_origin,
        });
    }

    fn exec_triangle(&mut self, words: &[u64]) {
        let w0 = words[0];
        let cmd = ((w0 >> 56) & 0x3F) as u8;
        let has_shade = (cmd & 4) != 0;
        let has_tex = (cmd & 2) != 0;
        let has_z = (cmd & 1) != 0;
        let side: f64 = if (w0 & (1 << 55)) != 0 { 1.0 } else { -1.0 };

        let tile_idx = ((w0 >> 48) & 7) as usize;
        let max_level = ((w0 >> 51) & 7) as u32;
        let yl = f64::from(sign_extend(w0 >> 32, 14)) / 4.0;
        let ym = f64::from(sign_extend(w0 >> 16, 14)) / 4.0;
        let yh = f64::from(sign_extend(w0, 14)) / 4.0;
        if yl <= yh {
            return;
        }

        let xl = f64::from((words[1] >> 32) as u32 as i32) / 65536.0;
        let dx_ldy = f64::from(words[1] as u32 as i32) / 65536.0;
        let xh = f64::from((words[2] >> 32) as u32 as i32) / 65536.0;
        let dx_hdy = f64::from(words[2] as u32 as i32) / 65536.0;
        let xm = f64::from((words[3] >> 32) as u32 as i32) / 65536.0;
        let dx_mdy = f64::from(words[3] as u32 as i32) / 65536.0;

        let mut off = 4usize;

        // Shade coefficients (16.16 fixed point split across integer & fractional words).
        let (mut r0, mut g0, mut b0, mut a0) = (255.0f64, 255.0f64, 255.0f64, 255.0f64);
        let (mut drdx, mut dgdx, mut dbdx, mut dadx) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let (mut drde, mut dgde, mut dbde, mut dade) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        if has_shade && off + 8 <= words.len() {
            let combine = |hi: u64, lo: u64, shift: u32| -> f64 {
                let int_p = ((hi >> shift) & 0xFFFF) as u16 as i16 as i32;
                let frac_p = ((lo >> shift) & 0xFFFF) as u16 as i32;
                f64::from((int_p << 16) | frac_p) / 65536.0
            };
            r0 = combine(words[off], words[off + 2], 48);
            g0 = combine(words[off], words[off + 2], 32);
            b0 = combine(words[off], words[off + 2], 16);
            a0 = combine(words[off], words[off + 2], 0);
            drdx = combine(words[off + 1], words[off + 3], 48);
            dgdx = combine(words[off + 1], words[off + 3], 32);
            dbdx = combine(words[off + 1], words[off + 3], 16);
            dadx = combine(words[off + 1], words[off + 3], 0);
            drde = combine(words[off + 4], words[off + 6], 48);
            dgde = combine(words[off + 4], words[off + 6], 32);
            dbde = combine(words[off + 4], words[off + 6], 16);
            dade = combine(words[off + 4], words[off + 6], 0);
            off += 8;
        }

        // Texture (S, T, W) coefficients (16.16 fixed point; S/T are in 10.5 texel units -> / 32.0).
        let (mut s0, mut t0, mut w_base) = (0.0f64, 0.0f64, 32768.0f64);
        let (mut dsdx, mut dtdx, mut dwdx) = (0.0f64, 0.0f64, 0.0f64);
        let (mut dsde, mut dtde, mut dwde) = (0.0f64, 0.0f64, 0.0f64);
        if has_tex && off + 8 <= words.len() {
            let combine = |hi: u64, lo: u64, shift: u32| -> f64 {
                let int_p = ((hi >> shift) & 0xFFFF) as u16 as i16 as i32;
                let frac_p = ((lo >> shift) & 0xFFFF) as u16 as i32;
                f64::from((int_p << 16) | frac_p) / 65536.0
            };
            s0 = combine(words[off], words[off + 2], 48) / 32.0;
            t0 = combine(words[off], words[off + 2], 32) / 32.0;
            w_base = combine(words[off], words[off + 2], 16);
            dsdx = combine(words[off + 1], words[off + 3], 48) / 32.0;
            dtdx = combine(words[off + 1], words[off + 3], 32) / 32.0;
            dwdx = combine(words[off + 1], words[off + 3], 16);
            dsde = combine(words[off + 4], words[off + 6], 48) / 32.0;
            dtde = combine(words[off + 4], words[off + 6], 32) / 32.0;
            dwde = combine(words[off + 4], words[off + 6], 16);
            off += 8;
        }

        // Depth coefficients (15.16 signed fixed point -> normalized / 32768.0).
        let mut z0 = f64::from(self.regs.prim_z & 0x7FFF) / 32768.0;
        let (mut dzdx, mut dzde) = (0.0f64, 0.0f64);
        if has_z && off + 2 <= words.len() {
            z0 = f64::from((words[off] >> 32) as u32 as i32) / (65536.0 * 32768.0);
            dzdx = f64::from(words[off] as u32 as i32) / (65536.0 * 32768.0);
            dzde = f64::from((words[off + 1] >> 32) as u32 as i32) / (65536.0 * 32768.0);
        }

        let yh_floor = yh.floor();

        let eval_vert = |x: f64, y: f64| -> (f32, [f32; 4], [f32; 3]) {
            let dy = y - yh_floor;
            let x_maj = xh + dx_hdy * dy;
            let dx = x - x_maj;
            let r = ((r0 + drde * dy + drdx * dx) / 255.0) as f32;
            let g = ((g0 + dgde * dy + dgdx * dx) / 255.0) as f32;
            let b = ((b0 + dbde * dy + dbdx * dx) / 255.0) as f32;
            let a = ((a0 + dade * dy + dadx * dx) / 255.0) as f32;
            let s = (s0 + dsde * dy + dsdx * dx) as f32;
            let t = (t0 + dtde * dy + dtdx * dx) as f32;
            let w = ((w_base + dwde * dy + dwdx * dx) / 32768.0) as f32;
            let z = (z0 + dzde * dy + dzdx * dx) as f32;
            (z, [r, g, b, a], [s, t, w])
        };

        let first_vertex = (self.verts.len() / 12) as u32;

        // Reconstruct exact edge endpoints directly from the RDP edge lines in f64 without
        // snapping or breaking C0 attribute continuity across shared triangle edges.
        let dy_top = yh - yh_floor;
        let dy_mid = ym - yh_floor;
        let dy_bot = yl - yh_floor;
        let first = (xh + dx_hdy * dy_top, yh);
        let top_u = (xm + dx_mdy * dy_top, yh);
        let mid_u = (xm + dx_mdy * dy_mid, ym);
        let mid_l = (xl, ym);
        let mut end = (xh + dx_hdy * dy_bot, yl);
        let mut bot_l = (xl + dx_ldy * (yl - ym), yl);

        let has_upper = ym > yh;
        let has_lower = yl > ym;

        // Clip lower section if the lower edge crosses the major edge before `yl`.
        if has_lower {
            let major_slope = (end.0 - first.0) / (yl - yh);
            let xh_at_mid = first.0 + major_slope * (ym - yh);
            let gap_mid = (mid_l.0 - xh_at_mid) * side;
            let gap_bot = (bot_l.0 - end.0) * side;
            if gap_bot < 0.0 && gap_mid > 0.0 {
                let frac = (gap_mid / (gap_mid - gap_bot)).clamp(0.0, 1.0);
                let y_cross = ym + (yl - ym) * frac;
                let x_cross = first.0 + major_slope * (y_cross - yh);
                end = (x_cross, y_cross);
                bot_l = (x_cross, y_cross);
            }
        }

        // Co-shift vertex geometry by half a GPU subpixel (`0.5 / scale - 1e-4`) while evaluating
        // attributes at exact unshifted `(px, py)`:
        // - Preserves exact C0 attribute continuity (`f_L(v) == f_R(v)`) across every shared
        //   triangle edge at 1x, 2x, 4x, and 8x (no vertex extrapolation or Gouraud seam creases).
        // - Aligns GPU fragment centers `(ix + (k + 0.5)/scale)` onto N64's exact subpixel grid
        //   `(ix + k/scale)` (integer `(ix, iy)` at 1x; `{0.00, 0.25, 0.50, 0.75}` at 4x).
        // - Avoids top-left tie-breaker ambiguity on horizontal/vertical edges across GPU APIs
        //   and keeps `[0, 320) x [0, 240)` coverage flush with no top/left border gaps at 2x/4x.
        let sub_bias = 0.5 / f64::from(self.scale.clamp(1, 8)) - 1e-4;
        let mut emit_tri = |p0: (f64, f64), p1: (f64, f64), p2: (f64, f64)| {
            let area2 = (p1.0 - p0.0) * (p2.1 - p0.1) - (p2.0 - p0.0) * (p1.1 - p0.1);
            if area2.abs() <= 1e-6 {
                return;
            }
            for (px, py) in [p0, p1, p2] {
                let (zv, cv, uv) = eval_vert(px, py);
                self.push_vertex((px + sub_bias) as f32, (py + sub_bias) as f32, zv, cv, uv);
            }
        };

        const EPS: f64 = 1.0 / 4096.0;
        let gap = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0) * side;
        let top_open = has_upper && gap(top_u, first) > EPS;
        let bot_open = has_lower && gap(bot_l, end) > EPS;

        if has_upper && has_lower {
            if gap(mid_u, mid_l) >= -EPS {
                emit_tri(first, end, mid_l);
                if gap(mid_u, mid_l) > EPS {
                    emit_tri(first, mid_l, mid_u);
                }
                if top_open {
                    emit_tri(first, top_u, mid_u);
                }
                if bot_open {
                    emit_tri(mid_l, end, bot_l);
                }
            } else {
                emit_tri(first, end, mid_u);
                if top_open {
                    emit_tri(first, top_u, mid_u);
                }
                emit_tri(mid_u, bot_l, mid_l);
                if bot_open {
                    emit_tri(mid_u, end, bot_l);
                }
            }
        } else if has_upper {
            emit_tri(first, end, mid_u);
            if top_open {
                emit_tri(first, top_u, mid_u);
            }
        } else if has_lower {
            emit_tri(first, end, bot_l);
            if gap(mid_l, first) > EPS {
                emit_tri(first, bot_l, mid_l);
            }
        }

        let vertex_count = (self.verts.len() / 12) as u32 - first_vertex;
        if vertex_count == 0 {
            return;
        }

        let target_addr = self.regs.color_addr & 0x00FF_FFFF;
        let scissor_h = ((self.regs.scissor_yl >> 2) as u32).max(1);
        let raw_h = (yl.ceil().max(1.0) as u32).min(scissor_h).max(1);
        let height_est = if raw_h >= 160 { raw_h.max(240) } else { raw_h };
        let width = u32::from(self.regs.color_width).max(1);
        let format_size =
            u32::from(self.regs.color_format) | (u32::from(self.regs.color_size) << 4);
        self.note_rdp_drawn(target_addr, width, height_est, raw_h, format_size);
        let target_idx = self.intern_target(target_addr, width, height_est, format_size);

        let (mut flags, _) = self.current_draw_flags(has_tex, has_tex);
        let tile0_desc = self.regs.tiles[tile_idx];
        let (fb_tex_target_idx, fb_tex_origin) = if has_tex {
            if let Some((fb_idx, origin)) = self.resolve_fb_tex0(&tile0_desc) {
                flags |= DRAW_FLAG_FB_TEX0;
                (fb_idx, origin)
            } else {
                (u32::MAX, 0)
            }
        } else {
            (u32::MAX, 0)
        };
        let tmem_slot = if has_tex && (flags & DRAW_FLAG_FB_TEX0) == 0 {
            self.intern_tmem_slot()
        } else {
            u32::MAX
        };

        let (sc0, sc1) = self.current_scissor_packed();
        let tile0 = tile0_desc.pack();
        let tile1 = self.regs.tiles[(tile_idx + 1) & 7].pack();
        let lod_en = has_tex && (self.regs.om_hi & (1 << 16)) != 0;
        let fb_tex_origin = if lod_en && (flags & DRAW_FLAG_FB_TEX0) == 0 {
            self.intern_lod_tiles(tile_idx)
        } else {
            fb_tex_origin
        };

        let op = DrawOp {
            op_kind: OP_DRAW_TRIS,
            target_idx,
            target_addr,
            first_vertex,
            vertex_count,
            tmem_slot,
            flags,
            scissor_xy0: sc0,
            scissor_xy1: sc1,
            cc_hi: self.regs.cc_hi,
            cc_lo: self.regs.cc_lo,
            env_color: self.regs.env_color,
            prim_color: self.regs.prim_color,
            blend_color: self.regs.blend_color,
            fog_color: self.regs.fog_color,
            fill_color: self.decode_fill_color_rgba8(),
            prim_lod_z: u32::from(self.regs.prim_lod_frac)
                | (u32::from(self.regs.prim_min_level) << 8)
                | (max_level << 13)
                | (u32::from(self.regs.prim_z) << 16),
            tile0,
            tile1,
            om_hi: self.regs.om_hi,
            om_lo: self.regs.om_lo,
            fb_tex_target_idx,
            fb_tex_origin,
        };

        // Coalesce consecutive triangles with identical RDP pipeline state & tiles!
        if let Some(prev) = self.draw_ops.last_mut()
            && prev.op_kind == op.op_kind
            && prev.target_idx == op.target_idx
            && prev.tmem_slot == op.tmem_slot
            && prev.flags == op.flags
            && prev.scissor_xy0 == op.scissor_xy0
            && prev.scissor_xy1 == op.scissor_xy1
            && prev.cc_hi == op.cc_hi
            && prev.cc_lo == op.cc_lo
            && prev.env_color == op.env_color
            && prev.prim_color == op.prim_color
            && prev.blend_color == op.blend_color
            && prev.fog_color == op.fog_color
            && prev.fill_color == op.fill_color
            && prev.prim_lod_z == op.prim_lod_z
            && prev.tile0 == op.tile0
            && prev.tile1 == op.tile1
            && prev.om_hi == op.om_hi
            && prev.om_lo == op.om_lo
            && prev.fb_tex_target_idx == op.fb_tex_target_idx
            && prev.fb_tex_origin == op.fb_tex_origin
            && prev.first_vertex + prev.vertex_count == op.first_vertex
        {
            prev.vertex_count += op.vertex_count;
            return;
        }
        self.draw_ops.push(op);
    }

    /// Processes a slice of whole 64-bit RDP commands.
    pub fn commands(&mut self, words: &[u64]) {
        let mut at = 0usize;
        while at < words.len() {
            let w0 = words[at];
            let len = command_length(w0);
            if at + len > words.len() {
                break;
            }
            let cmd = ((w0 >> 56) & 0x3F) as u8;
            match cmd {
                0x08..=0x0F => self.exec_triangle(&words[at..at + len]),
                0x24 => self.exec_tex_rect(w0, words[at + 1], false),
                0x25 => self.exec_tex_rect(w0, words[at + 1], true),
                0x2D => {
                    // SetScissor
                    self.regs.scissor_xh = ((w0 >> 44) & 0xFFF) as u16;
                    self.regs.scissor_yh = ((w0 >> 32) & 0xFFF) as u16;
                    self.regs.scissor_xl = ((w0 >> 12) & 0xFFF) as u16;
                    self.regs.scissor_yl = (w0 & 0xFFF) as u16;
                }
                0x2E => {
                    // SetPrimDepth
                    self.regs.prim_z = ((w0 >> 16) & 0xFFFF) as u16;
                    self.regs.prim_dz = (w0 & 0xFFFF) as u16;
                }
                0x2F => {
                    // SetOtherModes
                    self.regs.om_hi = (w0 >> 32) as u32 & 0x00FF_FFFF;
                    self.regs.om_lo = w0 as u32;
                }
                0x30 => self.exec_load_tlut(w0),
                0x32 => {
                    // SetTileSize
                    let idx = ((w0 >> 24) & 7) as usize;
                    let t = &mut self.regs.tiles[idx];
                    t.uls = ((w0 >> 44) & 0xFFF) as u16;
                    t.ult = ((w0 >> 32) & 0xFFF) as u16;
                    t.lrs = ((w0 >> 12) & 0xFFF) as u16;
                    t.lrt = (w0 & 0xFFF) as u16;
                }
                0x33 => self.exec_load_block(w0),
                0x34 => self.exec_load_tile(w0),
                0x35 => {
                    // SetTile
                    let idx = ((w0 >> 24) & 7) as usize;
                    let t = &mut self.regs.tiles[idx];
                    t.format = ((w0 >> 53) & 7) as u8;
                    t.size = ((w0 >> 51) & 3) as u8;
                    t.line = ((w0 >> 41) & 0x1FF) as u16;
                    t.tmem = ((w0 >> 32) & 0x1FF) as u16;
                    t.palette = ((w0 >> 20) & 0xF) as u8;
                    t.cm_t = ((w0 >> 18) & 3) as u8;
                    t.mask_t = ((w0 >> 14) & 0xF) as u8;
                    t.shift_t = ((w0 >> 10) & 0xF) as u8;
                    t.cm_s = ((w0 >> 8) & 3) as u8;
                    t.mask_s = ((w0 >> 4) & 0xF) as u8;
                    t.shift_s = (w0 & 0xF) as u8;
                }
                0x36 => self.exec_fill_rect(w0),
                0x37 => self.regs.fill_color = w0 as u32,
                0x38 => self.regs.fog_color = w0 as u32,
                0x39 => self.regs.blend_color = w0 as u32,
                0x3A => {
                    self.regs.prim_min_level = ((w0 >> 40) & 0x1F) as u8;
                    self.regs.prim_lod_frac = ((w0 >> 32) & 0xFF) as u8;
                    self.regs.prim_color = w0 as u32;
                }
                0x3B => self.regs.env_color = w0 as u32,
                0x3C => {
                    self.regs.cc_hi = (w0 >> 32) as u32 & 0x00FF_FFFF;
                    self.regs.cc_lo = w0 as u32;
                }
                0x3D => {
                    // SetTextureImage
                    self.regs.tex_format = ((w0 >> 53) & 7) as u8;
                    self.regs.tex_size = ((w0 >> 51) & 3) as u8;
                    self.regs.tex_width = (((w0 >> 32) & 0x3FF) as u16) + 1;
                    self.regs.tex_addr = (w0 as u32) & 0x00FF_FFFF;
                }
                0x3E => {
                    // SetZImage
                    let addr = (w0 as u32) & 0x00FF_FFFF;
                    self.regs.z_addr = addr;
                    self.note_z_addr(addr);
                }
                0x3F => {
                    // SetColorImage
                    self.regs.color_format = ((w0 >> 53) & 7) as u8;
                    self.regs.color_size = ((w0 >> 51) & 3) as u8;
                    self.regs.color_width = (((w0 >> 32) & 0x3FF) as u16) + 1;
                    self.regs.color_addr = (w0 as u32) & 0x00FF_FFFF;
                }
                _ => {}
            }
            at += len;
        }
    }

    /// Reads 1x RGBA8 pixels directly from RDRAM at `vi` (CPU software fallback / CPU-drawn frames).
    pub fn scanout_rdram_rgba(&self, registers: &[u32; 14], rgba: &mut Vec<u8>) -> ViScanout {
        let vi = ViScanout::from_registers(registers);
        rgba.clear();
        if vi.blank {
            return vi;
        }
        let w = vi.width as usize;
        let h = vi.height as usize;
        let stride = vi.stride as usize;
        let origin = vi.origin as usize;
        let x_off = (vi.x_offset_fp8 >> 8) as usize;
        let max_x = stride.saturating_sub(1);
        let rdram = &self.bytes;
        let rdram_len = rdram.len();
        rgba.resize(w * h * 4, 0);

        if vi.bpp32 {
            for y in 0..h {
                let row = origin + y * stride * 4;
                for x in 0..w {
                    let src = row + (x + x_off).min(max_x) * 4;
                    let dst = (y * w + x) * 4;
                    if src + 3 < rdram_len {
                        rgba[dst] = rdram[src];
                        rgba[dst + 1] = rdram[src + 1];
                        rgba[dst + 2] = rdram[src + 2];
                        rgba[dst + 3] = 0xFF;
                    }
                }
            }
        } else {
            for y in 0..h {
                let row = origin + y * stride * 2;
                for x in 0..w {
                    let src = row + (x + x_off).min(max_x) * 2;
                    let dst = (y * w + x) * 4;
                    if src + 1 < rdram_len {
                        let px = u16::from_be_bytes([rdram[src], rdram[src + 1]]);
                        let r5 = ((px >> 11) & 31) as u8;
                        let g5 = ((px >> 6) & 31) as u8;
                        let b5 = ((px >> 1) & 31) as u8;
                        rgba[dst] = (r5 << 3) | (r5 >> 2);
                        rgba[dst + 1] = (g5 << 3) | (g5 >> 2);
                        rgba[dst + 2] = (b5 << 3) | (b5 >> 2);
                        rgba[dst + 3] = 0xFF;
                    }
                }
            }
        }
        vi
    }

    /// Returns the output `(width, height)` that [`Self::write_packet`] will produce for the
    /// current VI registers and render scale.
    #[must_use]
    pub fn packet_output_size(&self, registers: &[u32; 14]) -> (u32, u32) {
        let vi = ViScanout::from_registers(registers);
        let scale = self.scale.clamp(1, 8);
        if vi.blank { (320 * scale, 240 * scale) } else { (vi.width * scale, vi.height * scale) }
    }

    /// Serializes all recorded RDP commands and VI scanout metadata into an `"N64R"` packet, then
    /// clears the per-frame command queues.
    pub fn write_packet(&mut self, registers: &[u32; 14], out: &mut Vec<u8>) -> (u32, u32) {
        let vi = ViScanout::from_registers(registers);
        let scale = self.scale.clamp(1, 8);
        let out_w = if vi.blank { 320 * scale } else { vi.width * scale };
        let out_h = if vi.blank { 240 * scale } else { vi.height * scale };

        // Retroactively reclassify any FillRect targeting `last_frame_z_addr` as OP_CLEAR_DEPTH
        // in case `SetZImage` arrived after the Z-clear FillRect on frame 1.
        let z_addr = self.last_frame_z_addr;
        if z_addr != u32::MAX {
            for op in &mut self.draw_ops {
                if op.target_addr == z_addr && (op.flags & 3) == 3 {
                    op.op_kind = OP_CLEAR_DEPTH;
                    op.target_idx = u32::MAX;
                }
            }
        }

        // Check whether the displayed `vi.origin` framebuffer was drawn by the RDP or by the CPU.
        let rdp_owns_vi = !vi.blank
            && self
                .rdp_drawn_addrs
                .iter()
                .any(|&a| a == vi.origin || (vi.origin >= a && vi.origin - a <= vi.stride * 8));
        let vi_from_rdram = !vi.blank && !rdp_owns_vi;

        let rdram_fb_bytes = if vi_from_rdram {
            let bpp = if vi.bpp32 { 4usize } else { 2usize };
            let raw = (vi.stride as usize) * (vi.height as usize) * bpp;
            (raw + 3) & !3
        } else {
            0
        };

        let mut flags = 0u32;
        if vi.blank {
            flags |= N64R_FLAG_VI_BLANK;
        }
        if vi_from_rdram {
            flags |= N64R_FLAG_VI_FROM_RDRAM;
        }
        if vi.bpp32 {
            flags |= N64R_FLAG_VI_32BPP;
        }
        if vi.interlaced {
            flags |= N64R_FLAG_VI_INTERLACED;
        }
        if self.reset_targets_flag {
            flags |= N64R_FLAG_RESET_TARGETS;
            self.reset_targets_flag = false;
        }
        if self.fxaa {
            flags |= N64R_FLAG_FXAA;
        }
        if vi.gamma {
            flags |= N64R_FLAG_VI_GAMMA;
        }

        let vert_count = (self.verts.len() / 12) as u32;
        let lod_set_bytes = self.lod_tile_sets.len() * 8 * 16;
        let total = N64R_HEADER_BYTES
            + self.tmem_uploads.len() * (4 + 4096)
            + self.targets.len() * N64R_TARGET_BYTES
            + self.draw_ops.len() * N64R_DRAW_OP_BYTES
            + self.verts.len() * 4
            + lod_set_bytes
            + rdram_fb_bytes;

        out.clear();
        out.reserve(total);

        out.extend_from_slice(&N64R_FORMAT);
        for w in [
            N64R_VERSION,
            flags,
            scale,
            vi.origin,
            vi.width,
            vi.height,
            vi.stride,
            out_w,
            out_h,
            self.tmem_uploads.len() as u32,
            self.targets.len() as u32,
            self.draw_ops.len() as u32,
            vert_count,
            rdram_fb_bytes as u32,
            z_addr,
            vi.x_offset_fp8,
            self.lod_tile_sets.len() as u32,
            0,
            0,
        ] {
            out.extend_from_slice(&w.to_le_bytes());
        }

        for up in &self.tmem_uploads {
            out.extend_from_slice(&up.slot.to_le_bytes());
            out.extend_from_slice(&up.data[..]);
        }

        for t in &self.targets {
            for w in [t.dram_addr, t.width, t.height, t.format_size] {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }

        for op in &self.draw_ops {
            let words: [u32; 28] = [
                op.op_kind,
                op.target_idx,
                op.first_vertex,
                op.vertex_count,
                op.tmem_slot,
                op.flags,
                op.scissor_xy0,
                op.scissor_xy1,
                op.cc_hi,
                op.cc_lo,
                op.env_color,
                op.prim_color,
                op.blend_color,
                op.fog_color,
                op.fill_color,
                op.prim_lod_z,
                op.tile0[0],
                op.tile0[1],
                op.tile0[2],
                op.tile0[3],
                op.tile1[0],
                op.tile1[1],
                op.tile1[2],
                op.tile1[3],
                op.om_hi,
                op.om_lo,
                op.fb_tex_target_idx,
                op.fb_tex_origin,
            ];
            for w in words {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }

        for &f in &self.verts {
            out.extend_from_slice(&f.to_le_bytes());
        }

        for set in &self.lod_tile_sets {
            for tile in set {
                for &w in tile {
                    out.extend_from_slice(&w.to_le_bytes());
                }
            }
        }

        if rdram_fb_bytes > 0 {
            let start = vi.origin as usize;
            let avail = self.bytes.len().saturating_sub(start).min(rdram_fb_bytes);
            if avail > 0 {
                out.extend_from_slice(&self.bytes[start..start + avail]);
            }
            out.resize(out.len() + (rdram_fb_bytes - avail), 0);
        }

        self.clear_frame_queues();
        self.frame_gen = self.frame_gen.wrapping_add(1);
        (out_w, out_h)
    }
}

/// Returns true if the 64-bit `SetCombineMode` word references `tile1` in 2-cycle mode
/// (either `TEXEL1` on cycle 0, or `TEXEL0` on cycle 1 since cycle 1 swaps `TEXEL0`/`TEXEL1`).
fn combiner_uses_tex1(cc_hi: u32, cc_lo: u32) -> bool {
    let w = (u64::from(cc_hi) << 32) | u64::from(cc_lo);
    let sub_a_r0 = (w >> 52) & 0xF;
    let mul_r0 = (w >> 47) & 0x1F;
    let sub_a_a0 = (w >> 44) & 0x7;
    let mul_a0 = (w >> 41) & 0x7;
    let sub_a_r1 = (w >> 37) & 0xF;
    let mul_r1 = (w >> 32) & 0x1F;
    let sub_b_r0 = (w >> 28) & 0xF;
    let sub_b_r1 = (w >> 24) & 0xF;
    let sub_a_a1 = (w >> 21) & 0x7;
    let mul_a1 = (w >> 18) & 0x7;
    let add_r0 = (w >> 15) & 0x7;
    let sub_b_a0 = (w >> 12) & 0x7;
    let add_a0 = (w >> 9) & 0x7;
    let add_r1 = (w >> 6) & 0x7;
    let sub_b_a1 = (w >> 3) & 0x7;
    let add_a1 = w & 0x7;
    [sub_a_r0, sub_b_r0, add_r0].contains(&2)
        || mul_r0 == 2
        || mul_r0 == 9
        || [sub_a_a0, sub_b_a0, mul_a0, add_a0].contains(&2)
        || [sub_a_r1, sub_b_r1, add_r1].contains(&1)
        || mul_r1 == 1
        || mul_r1 == 8
        || [sub_a_a1, sub_b_a1, mul_a1, add_a1].contains(&1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vi_320x240_16bpp(origin: u32) -> [u32; 14] {
        let mut regs = [0u32; 14];
        regs[0] = 2; // 16-bit RGBA5551
        regs[1] = origin;
        regs[2] = 320;
        regs[9] = (108 << 16) | (108 + 640);
        regs[10] = (37 << 16) | (37 + 480);
        regs[12] = 0x200; // 0.5x -> 640 * 0.5 = 320
        regs[13] = 0x400; // 1.0x -> 240 * 1.0 = 240
        regs
    }

    #[test]
    fn packet_rdp_decodes_tmem_fill_texrect_and_triangle_into_valid_n64r_packet() {
        let mut rdp = PacketRdp::new(4 << 20);
        rdp.set_render_scale(4);

        // Seed 4x4 16-bit texture at RDRAM 0x0001_0000.
        for px in rdp.write(0x0001_0000..0x0001_0020).as_chunks_mut::<2>().0 {
            *px = 0xF801u16.to_be_bytes(); // opaque red
        }

        // SetColorImage (RGBA16, w=320, addr=0x0010_0000) + SetZImage (0x0014_0000)
        // + FillRect Z-clear + FillRect Color-clear + SetTextureImage + SetTile + LoadTile + TexRect
        let cmds: [u64; 12] = [
            (0x3Eu64 << 56) | 0x0014_0000,
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0014_0000,
            (0x2Fu64 << 56) | (3 << 52), // CYCLE_FILL
            (0x37u64 << 56) | 0xFFFC_FFFC,
            (0x36u64 << 56) | ((319 << 2) << 44) | ((239 << 2) << 32), // Z clear
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0010_0000,
            (0x37u64 << 56) | 0x001F_001F,
            (0x36u64 << 56) | ((319 << 2) << 44) | ((239 << 2) << 32), // Color clear
            (0x3Du64 << 56) | (2 << 51) | (3 << 32) | 0x0001_0000,     // SetTextureImage
            (0x35u64 << 56) | (2 << 51) | (1 << 41),                   // SetTile 0: RGBA16, line=1
            (0x34u64 << 56) | ((3 << 2) << 12) | (3 << 2),             // LoadTile 0: 4x4
            (0x2Fu64 << 56),                                           // CYCLE_1
        ];
        rdp.commands(&cmds);
        // TexRect 16x16 at (10, 10)
        rdp.commands(&[
            (0x24u64 << 56) | ((26 << 2) << 44) | ((26 << 2) << 32) | ((10 << 2) << 12) | (10 << 2),
            (1024u64 << 16) | 1024u64,
        ]);

        let mut pkt = Vec::new();
        let (out_w, out_h) = rdp.write_packet(&vi_320x240_16bpp(0x0010_0000), &mut pkt);
        assert_eq!((out_w, out_h), (1248, 960));
        assert_eq!(&pkt[0..4], b"N64R");
        let version = u32::from_le_bytes(pkt[4..8].try_into().unwrap());
        let flags = u32::from_le_bytes(pkt[8..12].try_into().unwrap());
        let tmem_ups = u32::from_le_bytes(pkt[40..44].try_into().unwrap());
        let targets = u32::from_le_bytes(pkt[44..48].try_into().unwrap());
        let draws = u32::from_le_bytes(pkt[48..52].try_into().unwrap());
        let verts = u32::from_le_bytes(pkt[52..56].try_into().unwrap());
        assert_eq!(version, N64R_VERSION);
        assert_eq!(flags & N64R_FLAG_VI_BLANK, 0);
        assert_eq!(flags & N64R_FLAG_VI_FROM_RDRAM, 0);
        assert_eq!(tmem_ups, 1);
        assert_eq!(targets, 1);
        assert_eq!(draws, 3); // Z-clear + Color-clear + TexRect
        assert_eq!(verts, 18);
        assert_eq!(pkt.len() % 4, 0);
    }

    #[test]
    fn fb_writeback_updates_active_target_and_rejects_stale_or_unknown_addresses() {
        let mut rdp = PacketRdp::new(4 << 20);
        // Draw a 4x4 16bpp clear into target 0x0010_0000.
        let cmds: [u64; 4] = [
            (0x3Fu64 << 56) | (2 << 51) | (3 << 32) | 0x0010_0000,
            (0x2Fu64 << 56) | (3 << 52),
            (0x37u64 << 56) | 0x001F_001F,
            (0x36u64 << 56) | ((3 << 2) << 44) | ((3 << 2) << 32),
        ];
        rdp.commands(&cmds);

        // Valid N64F payload targeting active 0x0010_0000.
        let mut payload = Vec::new();
        for w in [0x0010_0000u32, 4, 4, 2] {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        for _ in 0..16 {
            payload.extend_from_slice(&0xF801u16.to_be_bytes());
        }
        assert!(rdp.apply_fb_writeback(&payload));
        assert_eq!(&rdp.bytes()[0x0010_0000..0x0010_0004], &[0xF8, 0x01, 0xF8, 0x01]);

        // Unknown address must be rejected without mutating RDRAM.
        payload[0..4].copy_from_slice(&0x0020_0000u32.to_le_bytes());
        assert!(!rdp.apply_fb_writeback(&payload));
        assert_eq!(&rdp.bytes()[0x0020_0000..0x0020_0004], &[0, 0, 0, 0]);
    }

    #[test]
    fn savestate_roundtrips_prdp_and_accepts_desktop_rdp_section() {
        let mut rdp = PacketRdp::new(4096);
        rdp.set_ninth(0, 0xA);
        let mut io = StateIo::save();
        rdp.save_state(&mut io);
        let bytes = io.into_bytes();

        let mut io = StateIo::load(bytes);
        assert_eq!(io.peek_section(), Some(*b"PRDP"));
        let read = rdp.read_state(&mut io);
        assert_eq!(io.failed(), None);
        assert_eq!(read.ninth[0], 0xA);

        // Cross-platform desktop `RDP ` section followed by `RAM ` marker.
        let mut desk = StateIo::save();
        desk.section(*b"RDP ", 1, |io, _| {
            let mut dummy = [0x55u8; 64];
            io.bytes(&mut dummy);
        });
        desk.section(*b"RAM ", 1, |io, _| {
            let mut marker = 0xCAFE_BABEu32;
            marker.state(io);
        });
        let mut io = StateIo::load(desk.into_bytes());
        let cross = rdp.read_state(&mut io);
        assert_eq!(io.failed(), None);
        assert_eq!(cross.ninth[0], 0xF);
        let mut marker = 0u32;
        io.section(*b"RAM ", 1, |io, _| marker.state(io));
        assert_eq!(io.failed(), None);
        assert_eq!(marker, 0xCAFE_BABE);
    }

    #[test]
    fn force_blend_false_keeps_opaque_draws_unblended_unless_p_reads_mem() {
        let mut rdp = PacketRdp::new(1 << 20);
        // Set color image and 1-cycle mode with force_blend=0, p0=IN(0), a0=IN_A(0), m0=MEM(1), b0=1-A(0).
        // Real N64 hardware bypasses framebuffer blend on full-coverage interior pixels when force_blend=0.
        let om_opaque_1cyc: u64 = (0x2Fu64 << 56) | 0x0050_2078;
        let om_forced_1cyc: u64 = (0x2Fu64 << 56) | 0x0050_6078; // sets FORCE_BL (bit 14)
        let cmds = [
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0001_0000,
            om_opaque_1cyc,
            (0x36u64 << 56) | ((16 << 2) << 44) | ((16 << 2) << 32),
            om_forced_1cyc,
            (0x36u64 << 56) | ((16 << 2) << 44) | ((16 << 2) << 32),
        ];
        rdp.commands(&cmds);
        assert_eq!(rdp.draw_ops.len(), 2);
        assert_eq!(rdp.draw_ops[0].flags & DRAW_FLAG_ALPHA_BLEND, 0);
        assert_ne!(rdp.draw_ops[1].flags & DRAW_FLAG_ALPHA_BLEND, 0);
    }

    #[test]
    fn vi_scanout_applies_8dot_horizontal_margin_and_serializes_x_offset() {
        let vi = ViScanout::from_registers(&vi_320x240_16bpp(0x0010_0000));
        assert!(!vi.blank);
        assert_eq!(vi.width, 312);
        assert_eq!(vi.height, 240);
        assert_eq!(vi.x_offset_fp8, 4 << 8);

        let mut rdp = PacketRdp::new(1 << 20);
        let mut pkt = Vec::new();
        let (out_w, out_h) = rdp.write_packet(&vi_320x240_16bpp(0x0010_0000), &mut pkt);
        assert_eq!((out_w, out_h), (312, 240));
        let x_off_fp8 = u32::from_le_bytes(pkt[64..68].try_into().unwrap());
        assert_eq!(x_off_fp8, 4 << 8);
    }

    #[test]
    fn fill_rect_white_color_clear_is_not_misclassified_as_z_clear() {
        let mut rdp = PacketRdp::new(1 << 20);
        let cmds = [
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0002_0000,
            (0x2Fu64 << 56) | (3 << 52), // CYCLE_FILL
            (0x37u64 << 56) | 0xFFFE_FFFE,
            (0x36u64 << 56) | ((319 << 2) << 44) | ((239 << 2) << 32),
        ];
        rdp.commands(&cmds);
        assert_eq!(rdp.draw_ops.len(), 1);
        assert_eq!(rdp.draw_ops[0].op_kind, OP_DRAW_TRIS);
    }

    #[test]
    fn lod_enabled_triangle_packs_max_level_and_rotated_tile_set() {
        let mut rdp = PacketRdp::new(1 << 20);
        // Configure tiles 2, 3, 4 with distinct TMEM bases and enable 2-cycle H_LOD (om_hi bit 16).
        let mut cmds: Vec<u64> = vec![
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0001_0000,
            (0x35u64 << 56) | (2 << 51) | (10 << 32) | (2 << 24),
            (0x35u64 << 56) | (2 << 51) | (20 << 32) | (3 << 24),
            (0x35u64 << 56) | (2 << 51) | (30 << 32) | (4 << 24),
            (0x2Fu64 << 56) | (1u64 << 52) | (1u64 << 48), // 2CYC + H_LOD
            (0x3Au64 << 56) | (0x04u64 << 40) | (0x80u64 << 32) | 0xFFFF_FFFF, // min_level=4, lod=0x80
        ];
        // Textured triangle (cmd=0x0A) with max_level=5, base_tile=2, covering (0,0)-(16,16).
        cmds.push(
            (0x0Au64 << 56)
                | (1 << 55)
                | (5 << 51)
                | (2 << 48)
                | ((16 << 2) << 32)
                | ((16 << 2) << 16),
        );
        cmds.push(0); // xl, dx_ldy
        cmds.push(0); // xh, dx_hdy
        cmds.push(16 << 48); // xm=16, dx_mdy=0
        cmds.extend_from_slice(&[0u64; 8]); // tex coeffs
        rdp.commands(&cmds);

        assert_eq!(rdp.draw_ops.len(), 1);
        let op = &rdp.draw_ops[0];
        assert_eq!(op.prim_lod_z & 0xFF, 0x80);
        assert_eq!((op.prim_lod_z >> 8) & 0x1F, 4);
        assert_eq!((op.prim_lod_z >> 13) & 7, 5);
        assert_eq!(rdp.lod_tile_sets.len(), 1);
        assert_eq!(op.fb_tex_origin, 0);
        // Rotated tile set starts at base_tile=2 -> tmem 10, 20, 30 (bits 14..23 of word 0).
        assert_eq!((rdp.lod_tile_sets[0][0][0] >> 14) & 0x1FF, 10);
        assert_eq!((rdp.lod_tile_sets[0][1][0] >> 14) & 0x1FF, 20);
        assert_eq!((rdp.lod_tile_sets[0][2][0] >> 14) & 0x1FF, 30);

        let mut pkt = Vec::new();
        let _ = rdp.write_packet(&vi_320x240_16bpp(0x0001_0000), &mut pkt);
        let lod_count = u32::from_le_bytes(pkt[68..72].try_into().unwrap());
        assert_eq!(lod_count, 1);
    }

    #[test]
    fn adjacent_triangles_preserve_shared_diagonal_edge_endpoints() {
        let mut rdp = PacketRdp::new(1 << 20);
        let mut cmds: Vec<u64> = vec![
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0001_0000,
            0x2Fu64 << 56, // 1CYC
        ];
        // Flat-top / flat-bottom quad (10.25, 20.0) - (50.25, 20.0) - (50.25, 60.0) - (10.25, 60.0)
        // split along diagonal (10.25, 20.0) -> (50.25, 60.0) with slope +1.0.
        let x0 = (10.25 * 65536.0) as u32 as u64;
        let x1 = (50.25 * 65536.0) as u32 as u64;
        let slope1 = 65536u64;
        // Lower-left triangle: lft=0, yh=20, ym=60, yl=60, major=(10.25 -> 50.25), upper=(10.25 -> 10.25)
        cmds.push((0x08u64 << 56) | ((60u64 << 2) << 32) | ((60u64 << 2) << 16) | (20u64 << 2));
        cmds.push(x0 << 32);
        cmds.push((x0 << 32) | slope1);
        cmds.push(x0 << 32);
        // Upper-right triangle: lft=1, yh=20, ym=20, yl=60, major=(10.25 -> 50.25), lower=(50.25 -> 50.25)
        cmds.push(
            (0x08u64 << 56)
                | (1u64 << 55)
                | ((60u64 << 2) << 32)
                | ((20u64 << 2) << 16)
                | (20u64 << 2),
        );
        cmds.push(x1 << 32);
        cmds.push((x0 << 32) | slope1);
        cmds.push(x1 << 32);
        rdp.commands(&cmds);

        // Both triangles share identical state and coalesce into a single 6-vertex DrawOp.
        assert_eq!(rdp.draw_ops.len(), 1);
        let op = &rdp.draw_ops[0];
        assert_eq!(op.vertex_count, 6);
        let tri_verts = |start: usize| -> Vec<(f32, f32)> {
            (start..start + 3)
                .map(|i| {
                    let b = (op.first_vertex as usize + i) * 12;
                    (rdp.verts[b], rdp.verts[b + 1])
                })
                .collect()
        };
        let v0 = tri_verts(0);
        let v1 = tri_verts(3);
        let b = (0.5f64 - 1e-4) as f32;
        assert!(v0.contains(&(10.25 + b, 20.0 + b)) && v0.contains(&(50.25 + b, 60.0 + b)));
        assert!(v1.contains(&(10.25 + b, 20.0 + b)) && v1.contains(&(50.25 + b, 60.0 + b)));
    }

    #[test]
    fn shared_ridge_edge_preserves_c0_gouraud_color_and_z_continuity_at_all_scales() {
        for scale in [1u32, 2, 4] {
            let mut rdp = PacketRdp::new(1 << 20);
            rdp.set_render_scale(scale);
            // Two shaded+Z triangles sharing vertical edge x = 20.0 (y = 10..30) with opposing
            // steep shade slopes (+40/px on left, -40/px on right) meeting at R = 200, Z = 0.5.
            let pack_s16 =
                |v: i32| -> (u64, u64) { ((v >> 16) as u16 as u64, (v & 0xFFFF) as u16 as u64) };
            let mut cmds: Vec<u64> =
                vec![(0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0001_0000, 0x2Fu64 << 56];
            let push_shaded_z = |cmds: &mut Vec<u64>,
                                 lft: u64,
                                 x_edge: f64,
                                 x_other: f64,
                                 r_at_edge: f64,
                                 drdx: f64| {
                // Flat-top (lft=1) or flat-bottom (lft=0) triangle spanning y=10..30.
                let xe = (x_edge * 65536.0) as i32 as u32 as u64;
                let xo = (x_other * 65536.0) as i32 as u32 as u64;
                let slope = (((x_other - x_edge) / 20.0) * 65536.0) as i32 as u32 as u64;
                cmds.push(
                    (0x0Du64 << 56)
                        | (lft << 55)
                        | ((30u64 << 2) << 32)
                        | ((30u64 << 2) << 16)
                        | (10u64 << 2),
                );
                cmds.push(xo << 32); // xl, dxl
                cmds.push(xe << 32); // xh=x_edge, dxh=0
                cmds.push((xe << 32) | slope); // xm=x_edge -> x_other at y=30
                // Shade: R=r_at_edge at xh=x_edge, dR/dx=drdx, dR/de=0, dR/dy=0
                let (ri, rf) = pack_s16((r_at_edge * 65536.0) as i32);
                let (di, df) = pack_s16((drdx * 65536.0) as i32);
                cmds.push(ri << 48);
                cmds.push(di << 48);
                cmds.push(rf << 48);
                cmds.push(df << 48);
                cmds.extend_from_slice(&[0u64; 4]); // dRGBA/de, dRGBA/dy
                // Z = 0.5 at x_edge, dz/dx = +-0.01/px
                let z0 = (0.5 * 32768.0 * 65536.0) as i32 as u32 as u64;
                let dz = ((drdx / 4000.0) * 32768.0 * 65536.0) as i32 as u32 as u64;
                cmds.push((z0 << 32) | dz);
                cmds.push(0);
            };
            push_shaded_z(&mut cmds, 0, 20.0, 10.0, 200.0, 40.0);
            push_shaded_z(&mut cmds, 1, 20.0, 30.0, 200.0, -40.0);
            rdp.commands(&cmds);

            assert_eq!(rdp.draw_ops.len(), 1);
            assert_eq!(rdp.draw_ops[0].vertex_count, 6);
            let sub_bias = (0.5 / f64::from(scale) - 1e-4) as f32;
            let seam_x = 20.0 + sub_bias;
            let seam_verts = |start: usize| -> Vec<(f32, f32, f32)> {
                (start..start + 3)
                    .filter_map(|i| {
                        let b = i * 12;
                        ((rdp.verts[b] - seam_x).abs() < 1e-4).then_some((
                            rdp.verts[b + 1],
                            rdp.verts[b + 2],
                            rdp.verts[b + 4],
                        ))
                    })
                    .collect()
            };
            let lv = seam_verts(0);
            let rv = seam_verts(3);
            assert_eq!(lv.len(), 2);
            assert_eq!(rv.len(), 2);
            for (l, r) in lv.iter().zip(rv.iter()) {
                assert!((l.0 - r.0).abs() < 1e-5, "seam y mismatch at scale {scale}");
                assert!(
                    (l.1 - r.1).abs() < 1e-5,
                    "seam Z discontinuity at scale {scale}: {l:?} vs {r:?}"
                );
                assert!(
                    (l.2 - r.2).abs() < 1e-5,
                    "seam R discontinuity at scale {scale}: {l:?} vs {r:?}"
                );
            }
        }
    }

    #[test]
    fn upscaled_non_repeating_bilerp_texrect_clamps_wrapped_strip_and_keeps_uv_nonnegative() {
        let mut rdp = PacketRdp::new(1 << 20);
        rdp.set_render_scale(4);
        // Mario Kart 64 map preview strip: 64x4 TexRect with dsdx=2.0, dtdy=2.0 on a 128x8
        // wrapped tile (cm_s=0, mask_s=7, cm_t=0, mask_t=3, ul=(0,0), lr=(128,8)) in 1-cycle bilerp.
        let cmds: [u64; 7] = [
            (0x3Fu64 << 56) | (2 << 51) | (319 << 32) | 0x0001_0000,
            (0x3Du64 << 56) | (2 << 51) | (127 << 32) | 0x0002_0000,
            (0x35u64 << 56) | (2 << 51) | (32 << 41) | (3 << 14) | (7 << 4),
            (0x32u64 << 56) | ((128 << 2) << 12) | (8 << 2),
            (0x2Fu64 << 56) | (2u64 << 44), // 1CYC + BILERP
            (0x24u64 << 56)
                | ((87u64 << 2) << 44)
                | ((116u64 << 2) << 32)
                | ((23u64 << 2) << 12)
                | (112u64 << 2),
            (2048u64 << 16) | 2048u64, // dsdx=2.0, dtdy=2.0
        ];
        rdp.commands(&cmds);
        assert_eq!(rdp.draw_ops.len(), 1);
        let op = &rdp.draw_ops[0];
        let cm_s = op.tile0[1] & 3;
        let cm_t = (op.tile0[1] >> 10) & 3;
        let lrs = op.tile0[3] & 0xFFF;
        let lrt = (op.tile0[3] >> 16) & 0xFFF;
        assert_eq!(cm_s, 2);
        assert_eq!(cm_t, 2);
        assert_eq!(lrs, 127 << 2);
        assert_eq!(lrt, 7 << 2);
        let s_tl = rdp.verts[8];
        let t_tl = rdp.verts[9];
        assert!(s_tl + 0.125 * 2.0 >= 0.0, "s at top-left 4x subpixel went negative: {s_tl}");
        assert!(t_tl + 0.125 * 2.0 >= 0.0, "t at top-left 4x subpixel went negative: {t_tl}");
    }

    #[test]
    fn fb_writeback_clamps_to_drawn_height_and_4mib_boundary() {
        let mut rdp = PacketRdp::new(8 << 20);
        // Sentinel memory immediately above the 4 MiB bank (Banjo-Tooie 304x228 at 0x3DE240 ends at 0x400000).
        rdp.write(0x0040_0000..0x0040_2000).fill(0xA5);

        let fb_addr = 0x003D_E240u32;
        let cmds: [u64; 5] = [
            (0x2Du64 << 56) | ((304u64 << 2) << 12) | (228u64 << 2), // SetScissor 304x228
            (0x3Fu64 << 56) | (2 << 51) | (303u64 << 32) | u64::from(fb_addr), // RGBA16 w=304
            (0x2Fu64 << 56) | (3 << 52),                             // CYCLE_FILL
            (0x37u64 << 56) | 0x001F_001F,
            (0x36u64 << 56) | ((303u64 << 2) << 44) | ((227u64 << 2) << 32),
        ];
        rdp.commands(&cmds);

        // GPU readback payload inflated to 304x240 must clamp to 228 rows and never cross 0x400000.
        let mut payload = Vec::with_capacity(16 + 304 * 240 * 2);
        for w in [fb_addr, 304, 240, 2] {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        payload.resize(16 + 304 * 240 * 2, 0x77);
        assert!(rdp.apply_fb_writeback(&payload));
        let expected_end = (fb_addr as usize) + 304 * 228 * 2;
        assert_eq!(rdp.bytes()[fb_addr as usize], 0x77);
        assert_eq!(rdp.bytes()[expected_end - 1], 0x77);
        assert_eq!(
            rdp.bytes()[expected_end],
            0x00,
            "rows past drawn_height=228 must not be written"
        );
        assert!(
            rdp.bytes()[0x0040_0000..0x0040_2000].iter().all(|&b| b == 0xA5),
            "writeback overran 4 MiB bank boundary"
        );
    }

    #[test]
    fn fb_writeback_evicts_target_after_cpu_or_dma_write_overlap() {
        let mut rdp = PacketRdp::new(4 << 20);
        let fb_addr = 0x0010_0000u32;
        let cmds: [u64; 5] = [
            (0x2Du64 << 56) | ((64u64 << 2) << 12) | (64u64 << 2),
            (0x3Fu64 << 56) | (2 << 51) | (63u64 << 32) | u64::from(fb_addr),
            (0x2Fu64 << 56) | (3 << 52),
            (0x37u64 << 56) | 0x001F_001F,
            (0x36u64 << 56) | ((63u64 << 2) << 44) | ((63u64 << 2) << 32),
        ];
        rdp.commands(&cmds);

        // Simulate a PI DMA or heap write reusing the framebuffer region.
        rdp.write(fb_addr..fb_addr + 256).fill(0x5A);

        let mut payload = Vec::with_capacity(16 + 64 * 64 * 2);
        for w in [fb_addr, 64, 64, 2] {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        payload.resize(16 + 64 * 64 * 2, 0xEE);
        assert!(!rdp.apply_fb_writeback(&payload));
        assert!(rdp.bytes()[fb_addr as usize..fb_addr as usize + 256].iter().all(|&b| b == 0x5A));
    }

    #[test]
    fn fill_mode_color_fill_rect_mirrors_into_rdram_clipped_to_scissor() {
        let mut rdp = PacketRdp::new(1 << 20);
        let fb16 = 0x0001_0000u32;
        // 16-bit RGBA5551 FILL-mode FillRect clipped to scissor (4..12, 2..6).
        let cmds16: [u64; 5] = [
            (0x2Du64 << 56)
                | ((4u64 << 2) << 44)
                | ((2u64 << 2) << 32)
                | ((12u64 << 2) << 12)
                | (6u64 << 2),
            (0x3Fu64 << 56) | (2 << 51) | (15u64 << 32) | u64::from(fb16),
            (0x2Fu64 << 56) | (3 << 52),
            (0x37u64 << 56) | 0x1234_5678,
            (0x36u64 << 56) | ((15u64 << 2) << 44) | ((7u64 << 2) << 32),
        ];
        rdp.commands(&cmds16);
        let px16 = |x: usize, y: usize| {
            let p = fb16 as usize + (y * 16 + x) * 2;
            u16::from_be_bytes([rdp.bytes()[p], rdp.bytes()[p + 1]])
        };
        assert_eq!(px16(3, 2), 0x0000);
        assert_eq!(px16(4, 1), 0x0000);
        assert_eq!(px16(4, 2), 0x1234);
        assert_eq!(px16(5, 2), 0x5678);
        assert_eq!(px16(11, 5), 0x5678);
        assert_eq!(px16(12, 5), 0x0000);
        assert_eq!(px16(4, 6), 0x0000);

        // 32-bit RGBA8888 FILL-mode FillRect clipped to scissor (2..6, 1..3).
        let fb32 = 0x0002_0000u32;
        let cmds32: [u64; 5] = [
            (0x2Du64 << 56)
                | ((2u64 << 2) << 44)
                | ((1u64 << 2) << 32)
                | ((6u64 << 2) << 12)
                | (3u64 << 2),
            (0x3Fu64 << 56) | (3 << 51) | (15u64 << 32) | u64::from(fb32),
            (0x2Fu64 << 56) | (3 << 52),
            (0x37u64 << 56) | 0xDEAD_BEEF,
            (0x36u64 << 56) | ((15u64 << 2) << 44) | ((7u64 << 2) << 32),
        ];
        rdp.commands(&cmds32);
        let px32 = |x: usize, y: usize| {
            let p = fb32 as usize + (y * 16 + x) * 4;
            u32::from_be_bytes(rdp.bytes()[p..p + 4].try_into().unwrap())
        };
        assert_eq!(px32(1, 1), 0);
        assert_eq!(px32(2, 1), 0xDEAD_BEEF);
        assert_eq!(px32(5, 2), 0xDEAD_BEEF);
        assert_eq!(px32(6, 2), 0);
    }

    #[test]
    fn small_geometry_under_large_scissor_does_not_inflate_target_height_or_writeback() {
        // Reproduces Perfect Dark's 1-row corona/depth-visibility probe at low RDRAM 0x0AB800
        // drawn with `SetColorImage(w=320)` and full-screen `SetScissor(321x241)` but only a
        // 1-row TexRect `y=0..1`: its target height must stay 1 (not 240) so `"N64F"` readbacks
        // never mistake it for a full framebuffer and clobber adjacent game memory.
        let mut rdp = PacketRdp::new(8 << 20);
        let probe_addr = 0x000A_B800u32;
        rdp.write(probe_addr + 640..probe_addr + 0x2_6000).fill(0x5C);

        let cmds: [u64; 6] = [
            (0x2Du64 << 56) | ((321u64 << 2) << 12) | (241u64 << 2), // SetScissor 321x241
            (0x3Fu64 << 56) | (2 << 51) | (319u64 << 32) | u64::from(probe_addr), // RGBA16 w=320
            (0x2Fu64 << 56) | (2u64 << 52),                          // CYCLE_COPY
            (0x35u64 << 56) | (2 << 51) | (1 << 41),                 // SetTile 0
            (0x24u64 << 56) | ((15u64 << 2) << 44) | ((10u64 << 2) << 12), // TexRect (10,0)-(15,0) -> 1 row!
            (4096u64 << 16) | 1024u64,
        ];
        rdp.commands(&cmds);
        assert_eq!(rdp.targets.len(), 1);
        assert_eq!(rdp.targets[0].dram_addr, probe_addr);
        assert_eq!(rdp.targets[0].height, 1, "1-row TexRect must not inflate target height to 240");

        // Even if a full-screen 320x240 payload is fed for probe_addr, writeback clamps to 1 row.
        let mut payload = Vec::with_capacity(16 + 320 * 240 * 2);
        for w in [probe_addr, 320, 240, 2] {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        payload.resize(16 + 320 * 240 * 2, 0xEE);
        assert!(rdp.apply_fb_writeback(&payload));
        assert!(
            rdp.bytes()[(probe_addr as usize) + 640..(probe_addr as usize) + 0x2_6000]
                .iter()
                .all(|&b| b == 0x5C),
            "writeback must not overwrite memory past the 1 drawn row"
        );
    }
}
