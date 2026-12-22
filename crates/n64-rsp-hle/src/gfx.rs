//! **Clean-room N64 Graphics Display List HLE (Fast3D / F3DEX / F3DEX2) feeding `RealRdp`.**
//!
//! Walks standard libultra GBI display lists in RDRAM, performs 3D matrix transformation,
//! lighting, fog, texture coordinate generation, 6-plane frustum clipping, and triangle setup
//! natively in Rust, then emits standard 64-bit RDP commands directly to `RealRdp`.

use crate::highlight::{self, Highlight};
use crate::s2dex::{self, S2dex, Step};
use crate::sprite2d::Sprite2d;
use crate::{
    HleBus, HleCounts, OsTask, UcodeKind, identify_loaded_ucode, loaded_ucode_fingerprint,
};

// Common geometry mode bits (Fast3D / F3DEX).
/// High half of the other modes that a task starts with: perspective, bilinear filter and no
/// dither (watched on Fast3D and on F3DEX, F3DLX and S2DEX of both GBIs).
const FIRST_OTHER_MODES: u32 = 0x0008_0CFF;
const F3D_ZBUFFER: u32 = 0x0000_0001;
const F3D_SHADE: u32 = 0x0000_0004;
const F3D_SHADING_SMOOTH: u32 = 0x0000_0200;
const F3D_CULL_FRONT: u32 = 0x0000_1000;
const F3D_CULL_BACK: u32 = 0x0000_2000;
const F3D_FOG: u32 = 0x0001_0000;
const F3D_LIGHTING: u32 = 0x0002_0000;
const F3D_TEXTURE_GEN: u32 = 0x0004_0000;
const F3D_TEXTURE_GEN_LINEAR: u32 = 0x0008_0000;
const F3D_CLIPPING: u32 = 0x0080_0000;

// F3DEX2 geometry mode differences: CULL_FRONT=0x0200, CULL_BACK=0x0400, SHADING_SMOOTH=0x0020_0000.
const F3DEX2_CULL_FRONT: u32 = 0x0000_0200;
const F3DEX2_CULL_BACK: u32 = 0x0000_0400;
const F3DEX2_SHADING_SMOOTH: u32 = 0x0020_0000;

/// Per-task microcode behavior flags (near clipping, `.Rej` rejection mode, subpixel Y).
#[derive(Clone, Copy, Debug, Default)]
struct DlOpts {
    no_near_clip: bool,
    reject_mode: bool,
    no_subpixel: bool,
}

/// GBI microcode variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gbi {
    Fast3D,
    F3dGoldenEye,
    F3dWrus,
    F3dex,
    F3dex2,
}

#[derive(Clone, Copy, Debug)]
struct Mat4([[f32; 4]; 4]);

impl Mat4 {
    const IDENTITY: Self = Self([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]);

    /// Parses a 64-byte N64 fixed-point `Mtx` (32 bytes integer halves, 32 bytes fractional halves).
    fn from_n64_bytes(b: &[u8; 64]) -> Self {
        let mut m = [[0.0f32; 4]; 4];
        for (r, row) in m.iter_mut().enumerate() {
            for (c, cell) in row.iter_mut().enumerate() {
                let idx = (r * 4 + c) * 2;
                let int_part = u16::from_be_bytes([b[idx], b[idx + 1]]);
                let frac_part = u16::from_be_bytes([b[32 + idx], b[32 + idx + 1]]);
                let fixed = ((u32::from(int_part) << 16) | u32::from(frac_part)) as i32;
                *cell = (fixed as f32) * (1.0 / 65536.0);
            }
        }
        Self(m)
    }

    /// The inverse of [`from_n64_bytes`](Self::from_n64_bytes).
    fn to_n64_bytes(self) -> [u8; 64] {
        let mut b = [0; 64];
        for (i, cell) in self.0.iter().flatten().enumerate() {
            let fixed = ((cell * 65536.0) as i32).to_be_bytes();
            b[i * 2..][..2].copy_from_slice(&fixed[..2]);
            b[32 + i * 2..][..2].copy_from_slice(&fixed[2..]);
        }
        b
    }

    /// Row-vector matrix product `a * b` (N64 convention: `v' = v * MV * Proj`).
    #[inline]
    fn mul(&self, rhs: &Self) -> Self {
        let a = &self.0;
        let b = &rhs.0;
        let mut out = [[0.0f32; 4]; 4];
        for r in 0..4 {
            for c in 0..4 {
                out[r][c] =
                    a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c] + a[r][3] * b[3][c];
            }
        }
        Self(out)
    }

    #[inline]
    fn transform_point(&self, x: f32, y: f32, z: f32) -> [f32; 4] {
        let m = &self.0;
        [
            x * m[0][0] + y * m[1][0] + z * m[2][0] + m[3][0],
            x * m[0][1] + y * m[1][1] + z * m[2][1] + m[3][1],
            x * m[0][2] + y * m[1][2] + z * m[2][2] + m[3][2],
            x * m[0][3] + y * m[1][3] + z * m[2][3] + m[3][3],
        ]
    }

    /// Transforms a world-space light or `LookAt` direction into model space via the upper-left
    /// 3x3 of `MV` and normalizes it to unit length, matching real N64 RSP lighting/texgen hardware
    /// (including under non-uniformly scaled modelview matrices).
    #[inline]
    fn transform_light_dir(&self, d: [f32; 3]) -> [f32; 3] {
        let m = &self.0;
        let x = m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2];
        let y = m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2];
        let z = m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2];
        let len = (x * x + y * y + z * z).sqrt();
        if len > 1e-6 {
            let inv = 1.0 / len;
            [x * inv, y * inv, z * inv]
        } else {
            [0.0, 0.0, 0.0]
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Light {
    r: f32,
    g: f32,
    b: f32,
    dx: f32,
    dy: f32,
    dz: f32,
}

#[derive(Clone, Copy, Debug)]
struct Viewport {
    scale_x: f32,
    scale_y: f32,
    scale_z: f32,
    trans_x: f32,
    trans_y: f32,
    trans_z: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            scale_x: 160.0,
            scale_y: 120.0,
            scale_z: 511.0,
            trans_x: 160.0,
            trans_y: 120.0,
            trans_z: 511.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ClipVert {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    s: f32, // texels (pre-scaled by G_TEXTURE scale, NOT multiplied by 32)
    t: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct ScreenVert {
    x: f32,
    y: f32,
    z: f32,     // RDP Z in 0..32767
    inv_w: f32, // 1.0 / clip_w
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    s: f32, // texels
    t: f32,
}

/// Persistent graphics HLE state across graphics tasks.
#[derive(Debug)]
pub struct GfxState {
    segments: [u32; 16],
    mv_stack: Vec<Mat4>,
    mv: Mat4,
    proj: Mat4,
    mvp: Mat4,
    mvp_dirty: bool,
    /// The combined matrix as the display list writes it, word by word.
    mvp_written: Option<[u8; 64]>,
    /// Staging buffer for GBI 0/1 `gSPForceMatrix` (`G_MV_MATRIX_1..4` = 0x9E/0x98/0x9A/0x9C).
    force_mtx_raw: [u8; 64],
    vtx: [ClipVert; 64],
    viewport: Viewport,
    lights: [Light; 10], // 0..num_lights = directional, lights[num_lights] = ambient
    lookat_x: [f32; 3],
    lookat_y: [f32; 3],
    light_dirs_model: [[f32; 3]; 8],
    lookat_x_model: [f32; 3],
    lookat_y_model: [f32; 3],
    lights_dirty: bool,
    num_lights: usize,
    geometry_mode: u32,
    other_mode_h: u32,
    other_mode_l: u32,
    tex_on: bool,
    tex_tile: u8,
    tex_level: u8,
    tex_scale_s: f32,
    tex_scale_t: f32,
    fog_mul: f32,
    fog_off: f32,
    /// Horizontal/vertical frustum clip guard ratio (`G_MW_CLIP`, defaults to `1.0` on GBI 0/1 and `2.0` on F3DEX2).
    clip_ratio: f32,
    rdp_half_1: u32,
    rdp_half_2: u32,
    /// The texture rectangle that `G_RDPHALF_2` draws (GBI 2).
    texture_rectangle: [u32; 2],
    /// Buffered RDP command words for the active task so an unsupported mid-list opcode
    /// (`G_LOAD_UCODE`, `G_SPRITE2D_BASE`, `G_SPECIAL_1`) can cleanly fall back to LLE without
    /// leaving partial RDP commands in the pipeline.
    pending_words: Vec<u64>,
    pending_lens: Vec<u8>,
    pending_full_sync: bool,
    /// The state of S2DEX, while the task's microcode is that one.
    s2dex: Option<S2dex>,
    highlight: Option<Highlight>,
    /// The scissor as the RDP command has it, for a microcode that is loaded after it was set.
    scissor: Option<(u32, u32)>,
    /// The microcodes that display lists loaded, by the addresses of their code and data.
    loaded: Vec<LoadedUcode>,
}

/// A microcode that `G_LOAD_UCODE` named, and a fingerprint that says if it is still the same.
#[derive(Clone, Copy, Debug)]
struct LoadedUcode {
    code: u32,
    data: u32,
    fingerprint: u64,
    kind: UcodeKind,
}

/// How a graphics microcode reads a display list.
#[derive(Clone, Copy, Debug)]
struct Variant {
    gbi: Gbi,
    opts: DlOpts,
    s2dex: Option<s2dex::Rev>,
    /// L3DEX, which draws lines, also for the sides of a triangle.
    lines: bool,
    /// F3DEX 2.04H: `G_SPECIAL_1` makes the combined matrix.
    makes_matrix: bool,
    /// F3DFLX.Rej: the alpha of a vertex can come from a table.
    highlight: bool,
}

impl Variant {
    fn new(gbi: Gbi, no_near_clip: bool, reject_mode: bool, no_subpixel: bool) -> Self {
        let opts = DlOpts { no_near_clip, reject_mode, no_subpixel };
        Self { gbi, opts, s2dex: None, lines: false, makes_matrix: false, highlight: false }
    }

    fn of(kind: UcodeKind) -> Option<Self> {
        Some(match kind {
            UcodeKind::GfxFast3D => Self::new(Gbi::Fast3D, false, false, false),
            UcodeKind::GfxF3dGoldenEye => Self::new(Gbi::F3dGoldenEye, false, false, false),
            UcodeKind::GfxF3dWrus => Self::new(Gbi::F3dWrus, false, false, false),
            UcodeKind::GfxF3dex => Self::new(Gbi::F3dex, false, false, false),
            UcodeKind::GfxF3dexNoN => Self::new(Gbi::F3dex, true, false, false),
            UcodeKind::GfxF3dlx => Self::new(Gbi::F3dex, false, false, true),
            UcodeKind::GfxF3dlxNoN => Self::new(Gbi::F3dex, true, false, true),
            UcodeKind::GfxF3dexRej => Self::new(Gbi::F3dex, true, true, true),
            UcodeKind::GfxF3dex2 => Self::new(Gbi::F3dex2, false, false, false),
            UcodeKind::GfxF3dex2V204H => {
                Self { makes_matrix: true, ..Self::new(Gbi::F3dex2, false, false, false) }
            }
            UcodeKind::GfxF3dex2NoN => Self::new(Gbi::F3dex2, true, false, false),
            UcodeKind::GfxF3dex2Rej => Self::new(Gbi::F3dex2, true, true, false),
            UcodeKind::GfxF3dflx2Rej => {
                Self { highlight: true, ..Self::new(Gbi::F3dex2, true, true, false) }
            }
            UcodeKind::GfxL3dex => {
                Self { lines: true, ..Self::new(Gbi::F3dex, false, false, false) }
            }
            UcodeKind::GfxL3dex2 => {
                Self { lines: true, ..Self::new(Gbi::F3dex2, false, false, false) }
            }
            UcodeKind::GfxS2dex(rev) => {
                let gbi = if rev == s2dex::Rev::V2 { Gbi::F3dex2 } else { Gbi::F3dex };
                Self { s2dex: Some(rev), ..Self::new(gbi, false, false, false) }
            }
            _ => return None,
        })
    }
}

impl Default for GfxState {
    fn default() -> Self {
        Self {
            segments: [0; 16],
            mv_stack: Vec::with_capacity(24),
            mv: Mat4::IDENTITY,
            proj: Mat4::IDENTITY,
            mvp: Mat4::IDENTITY,
            mvp_dirty: false,
            mvp_written: None,
            force_mtx_raw: [0; 64],
            vtx: [ClipVert::default(); 64],
            viewport: Viewport::default(),
            lights: [Light::default(); 10],
            lookat_x: [1.0, 0.0, 0.0],
            lookat_y: [0.0, 1.0, 0.0],
            light_dirs_model: [[0.0; 3]; 8],
            lookat_x_model: [1.0, 0.0, 0.0],
            lookat_y_model: [0.0, 1.0, 0.0],
            lights_dirty: true,
            num_lights: 0,
            geometry_mode: 0,
            other_mode_h: FIRST_OTHER_MODES,
            other_mode_l: 0,
            tex_on: false,
            tex_tile: 0,
            tex_level: 0,
            tex_scale_s: 1.0,
            tex_scale_t: 1.0,
            fog_mul: 0.0,
            fog_off: 0.0,
            clip_ratio: 1.0,
            rdp_half_1: 0,
            rdp_half_2: 0,
            texture_rectangle: [0; 2],
            pending_words: Vec::with_capacity(4096),
            pending_lens: Vec::with_capacity(1024),
            pending_full_sync: false,
            s2dex: None,
            highlight: None,
            scissor: None,
            loaded: Vec::new(),
        }
    }
}

impl GfxState {
    fn reset_task(&mut self, gbi: Gbi, opts: DlOpts) {
        self.segments = [0; 16];
        self.mv_stack.clear();
        self.mv = Mat4::IDENTITY;
        self.proj = Mat4::IDENTITY;
        self.mvp = Mat4::IDENTITY;
        self.mvp_written = None;
        self.mvp_dirty = false;
        self.force_mtx_raw = [0; 64];
        self.other_mode_h = FIRST_OTHER_MODES;
        self.other_mode_l = 0;
        self.reset_ucode_data(gbi, opts);
        self.rdp_half_1 = 0;
        self.rdp_half_2 = 0;
        self.texture_rectangle = [0; 2];
        self.pending_words.clear();
        self.pending_lens.clear();
        self.pending_full_sync = false;
    }

    /// The state that a microcode brings with its data, at the start of a task and at `G_LOAD_UCODE`.
    fn reset_ucode_data(&mut self, gbi: Gbi, opts: DlOpts) {
        // `G_CLIPPING` (0x0080_0000) defaults to ON in GBI 1 `F3DLX` / `F3DLP`.
        // In `F3DEX2`, `G_CLIPPING` is 0 in `gbi.h` and clipping is always enabled.
        self.geometry_mode = if opts.no_subpixel { F3D_CLIPPING } else { 0 };
        self.tex_on = false;
        self.tex_tile = 0;
        self.tex_level = 0;
        self.tex_scale_s = 1.0;
        self.tex_scale_t = 1.0;
        self.num_lights = 0;
        self.lights = [Light::default(); 10];
        // Fast3D / F3DEX (GBI 0/1) static DMEM defaults place `(1, 0, 0)` in `G_MV_LOOKATY` (0x82),
        // `(0, 1, 0)` in `G_MV_LOOKATX` (0x84), and `(255, 0, 0)` in `G_MV_L0` (ambient when
        // `num_lights == 0`). Games that enable `G_TEXTURE_GEN` without calling `gSPLookAt`
        // (such as Mario Kart 64's spinning Nintendo logo) rely on these defaults.
        match gbi {
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                self.lookat_x = [0.0, 1.0, 0.0];
                self.lookat_y = [1.0, 0.0, 0.0];
                self.lights[0].r = 255.0;
                self.clip_ratio = if opts.reject_mode { 2.0 } else { 1.0 };
            }
            Gbi::F3dex2 => {
                self.lookat_x = [1.0, 0.0, 0.0];
                self.lookat_y = [0.0, 1.0, 0.0];
                self.clip_ratio = 2.0;
            }
        }
        self.lights_dirty = true;
    }

    #[inline(always)]
    fn push_rdp(&mut self, words: &[u64]) {
        self.pending_words.extend_from_slice(words);
        self.pending_lens.push(words.len() as u8);
    }

    fn flush_rdp<B: HleBus>(&mut self, bus: &mut B, rdp_cmds: &mut u64) {
        if !self.pending_lens.is_empty() {
            bus.emit_rdp_batch(&self.pending_words, &self.pending_lens);
            *rdp_cmds += self.pending_lens.len() as u64;
        }
        if self.pending_full_sync {
            bus.rdp_full_sync();
        }
        self.pending_words.clear();
        self.pending_lens.clear();
        self.pending_full_sync = false;
    }

    #[inline(always)]
    fn seg_addr(&self, addr: u32) -> u32 {
        let seg = ((addr >> 24) & 0x0F) as usize;
        (self.segments[seg].wrapping_add(addr & 0x00FF_FFFF)) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn ensure_mvp(&mut self) {
        if self.mvp_dirty {
            self.mvp = self.mv.mul(&self.proj);
            self.mvp_dirty = false;
            self.mvp_written = None;
        }
    }

    /// Writes one word of the combined matrix. It is lost when that matrix has yet to be made
    /// (watched on F3DEX 2.04H).
    fn write_mvp(&mut self, offset: usize, word: u32) {
        if self.mvp_dirty || offset > 60 {
            return;
        }
        let mut raw = self.mvp_written.unwrap_or_else(|| self.mvp.to_n64_bytes());
        raw[offset..offset + 4].copy_from_slice(&word.to_be_bytes());
        self.mvp = Mat4::from_n64_bytes(&raw);
        self.mvp_written = Some(raw);
    }

    #[inline(always)]
    fn ensure_lights(&mut self) {
        if self.lights_dirty {
            let n = self.num_lights.min(8);
            for i in 0..n {
                let l = self.lights[i];
                self.light_dirs_model[i] = self.mv.transform_light_dir([l.dx, l.dy, l.dz]);
            }
            self.lookat_x_model = self.mv.transform_light_dir(self.lookat_x);
            self.lookat_y_model = self.mv.transform_light_dir(self.lookat_y);
            self.lights_dirty = false;
        }
    }

    fn emit_other_mode(&mut self) {
        let w0 = 0xEF00_0000u32 | (self.other_mode_h & 0x00FF_FFFF);
        let word = (u64::from(w0) << 32) | u64::from(self.other_mode_l);
        self.push_rdp(&[word]);
    }

    fn load_viewport<B: HleBus>(&mut self, addr: u32, bus: &mut B) {
        let mut raw = [0u8; 16];
        bus.rdram_read(addr, &mut raw);
        let s = |o: usize| f32::from(i16::from_be_bytes([raw[o], raw[o + 1]])) * 0.25;
        let sz = |o: usize| f32::from(i16::from_be_bytes([raw[o], raw[o + 1]]));
        self.viewport = Viewport {
            scale_x: s(0),
            scale_y: s(2),
            scale_z: sz(4),
            trans_x: s(8),
            trans_y: s(10),
            trans_z: sz(12),
        };
    }

    fn load_light<B: HleBus>(&mut self, idx: usize, addr: u32, bus: &mut B) {
        if idx >= self.lights.len() {
            return;
        }
        let mut raw = [0u8; 16];
        bus.rdram_read(addr, &mut raw);
        let mut dx = f32::from(raw[8] as i8);
        let mut dy = f32::from(raw[9] as i8);
        let mut dz = f32::from(raw[10] as i8);
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        if len > 1e-6 {
            let inv = 1.0 / len;
            dx *= inv;
            dy *= inv;
            dz *= inv;
        }
        self.lights[idx] =
            Light { r: f32::from(raw[0]), g: f32::from(raw[1]), b: f32::from(raw[2]), dx, dy, dz };
        self.lights_dirty = true;
    }

    fn load_lookat<B: HleBus>(&mut self, is_y: bool, addr: u32, bus: &mut B) {
        let mut raw = [0u8; 16];
        bus.rdram_read(addr, &mut raw);
        let mut x = f32::from(raw[8] as i8);
        let mut y = f32::from(raw[9] as i8);
        let mut z = f32::from(raw[10] as i8);
        let len = (x * x + y * y + z * z).sqrt();
        if len > 1e-6 {
            let inv = 1.0 / len;
            x *= inv;
            y *= inv;
            z *= inv;
        }
        if is_y && let Some(highlight) = &mut self.highlight {
            highlight.load_vector(&raw);
        }
        if is_y {
            self.lookat_y = [x, y, z];
        } else {
            self.lookat_x = [x, y, z];
        }
        self.lights_dirty = true;
    }

    fn cmd_mtx<B: HleBus>(&mut self, flags: u8, addr: u32, gbi: Gbi, bus: &mut B) {
        let m = if let Some(mem) = bus.rdram_slice()
            && let Some(slice) = mem.get(addr as usize..addr as usize + 64)
            && let Ok(arr) = <&[u8; 64]>::try_from(slice)
        {
            Mat4::from_n64_bytes(arr)
        } else {
            let mut raw = [0u8; 64];
            bus.rdram_read(addr, &mut raw);
            Mat4::from_n64_bytes(&raw)
        };

        // In F3DEX2, `gSPMatrix` XORs the push bit with `G_MTX_PUSH` (0x01), so bit 0 == 0 means PUSH!
        let (is_proj, is_load, is_push) = match gbi {
            Gbi::F3dex2 => ((flags & 0x04) != 0, (flags & 0x02) != 0, (flags & 0x01) == 0),
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                ((flags & 0x01) != 0, (flags & 0x02) != 0, (flags & 0x04) != 0)
            }
        };

        if is_proj {
            if is_load {
                self.proj = m;
            } else {
                self.proj = m.mul(&self.proj);
            }
        } else {
            if is_push && self.mv_stack.len() < 32 {
                self.mv_stack.push(self.mv);
            }
            if is_load {
                self.mv = m;
            } else {
                self.mv = m.mul(&self.mv);
            }
            self.lights_dirty = true;
        }
        self.mvp_dirty = true;
    }

    fn cmd_popmtx(&mut self, count: usize) {
        for _ in 0..count {
            if let Some(m) = self.mv_stack.pop() {
                self.mv = m;
                self.mvp_dirty = true;
                self.lights_dirty = true;
            }
        }
    }

    fn cmd_vtx<B: HleBus>(&mut self, v0: usize, count: usize, addr: u32, bus: &mut B) {
        if count == 0 || v0 >= self.vtx.len() {
            return;
        }
        let n = count.min(self.vtx.len() - v0);
        self.ensure_mvp();

        let gm = self.geometry_mode;
        let lighting = (gm & F3D_LIGHTING) != 0;
        let texgen = (gm & F3D_TEXTURE_GEN) != 0;
        let texgen_lin = (gm & F3D_TEXTURE_GEN_LINEAR) != 0;
        let fog = (gm & F3D_FOG) != 0;
        if lighting {
            self.ensure_lights();
        }

        let bytes_len = n * 16;
        let mut stack_raw = [0u8; 64 * 16];
        let raw: &[u8] = if let Some(mem) = bus.rdram_slice()
            && let Some(slice) = mem.get(addr as usize..addr as usize + bytes_len)
        {
            slice
        } else {
            bus.rdram_read(addr, &mut stack_raw[..bytes_len]);
            &stack_raw[..bytes_len]
        };

        let mvp = self.mvp;
        let st_scale_s = self.tex_scale_s;
        let st_scale_t = self.tex_scale_t;
        let num_lights = self.num_lights.min(8);
        let amb = self.lights[self.num_lights.min(self.lights.len() - 1)];
        let fog_mul = self.fog_mul;
        let fog_off = self.fog_off;
        let highlight = self.highlight.as_ref().filter(|_| texgen);
        let highlight = highlight.map(|h| (h, self.mv.transform_light_dir(h.vector)));

        for i in 0..n {
            let o = i * 16;
            let x = f32::from(i16::from_be_bytes([raw[o], raw[o + 1]]));
            let y = f32::from(i16::from_be_bytes([raw[o + 2], raw[o + 3]]));
            let z = f32::from(i16::from_be_bytes([raw[o + 4], raw[o + 5]]));
            let s_raw = f32::from(i16::from_be_bytes([raw[o + 8], raw[o + 9]]));
            let t_raw = f32::from(i16::from_be_bytes([raw[o + 10], raw[o + 11]]));

            let clip = mvp.transform_point(x, y, z);

            let mut s = s_raw * st_scale_s * (1.0 / 32.0);
            let mut t = t_raw * st_scale_t * (1.0 / 32.0);

            let (r, g, b, mut a) = if lighting {
                // Real N64 RSP keeps vertex normals in model space (`i8` scaled by `1/128`, not
                // re-normalized) and dots them against model-space normalized light/`LookAt` dirs.
                let nx = f32::from(raw[o + 12] as i8) * (1.0 / 128.0);
                let ny = f32::from(raw[o + 13] as i8) * (1.0 / 128.0);
                let nz = f32::from(raw[o + 14] as i8) * (1.0 / 128.0);

                // Ambient light is stored at `lights[num_lights]`.
                let mut cr = amb.r;
                let mut cg = amb.g;
                let mut cb = amb.b;
                for idx in 0..num_lights {
                    let d = self.light_dirs_model[idx];
                    let dot = (nx * d[0] + ny * d[1] + nz * d[2]).max(0.0);
                    let l = self.lights[idx];
                    cr += l.r * dot;
                    cg += l.g * dot;
                    cb += l.b * dot;
                }

                if texgen && highlight.is_none() {
                    let tx = nx * self.lookat_x_model[0]
                        + ny * self.lookat_x_model[1]
                        + nz * self.lookat_x_model[2];
                    let ty = nx * self.lookat_y_model[0]
                        + ny * self.lookat_y_model[1]
                        + nz * self.lookat_y_model[2];
                    let (u, v) = if texgen_lin {
                        (
                            0.5 + tx.clamp(-1.0, 1.0).asin() * std::f32::consts::FRAC_1_PI,
                            0.5 + ty.clamp(-1.0, 1.0).asin() * std::f32::consts::FRAC_1_PI,
                        )
                    } else {
                        ((tx + 1.0) * 0.5, (ty + 1.0) * 0.5)
                    };
                    // Convert normalized [0, 1] into texels scaled by `G_TEXTURE` (`scale_s * 32768 / 32`).
                    s = u * st_scale_s * 1024.0;
                    t = v * st_scale_t * 1024.0;
                }

                (
                    cr.clamp(0.0, 255.0),
                    cg.clamp(0.0, 255.0),
                    cb.clamp(0.0, 255.0),
                    highlight.map_or(f32::from(raw[o + 15]), |(highlight, vector)| {
                        let normal = std::array::from_fn(|i| raw[o + 12 + i] as i8);
                        f32::from(highlight.alpha(vector, normal))
                    }),
                )
            } else {
                (
                    f32::from(raw[o + 12]),
                    f32::from(raw[o + 13]),
                    f32::from(raw[o + 14]),
                    f32::from(raw[o + 15]),
                )
            };

            if fog {
                let ndc_z =
                    if clip[3] > 1e-6 { (clip[2] / clip[3]).clamp(-1.0, 1.0) } else { -1.0 };
                a = (ndc_z * fog_mul + fog_off).clamp(0.0, 255.0);
            }

            self.vtx[v0 + i] =
                ClipVert { x: clip[0], y: clip[1], z: clip[2], w: clip[3], r, g, b, a, s, t };
        }
    }

    fn draw_tri(&mut self, [i0, i1, i2]: [usize; 3], flat_vtx: usize, gbi: Gbi, opts: DlOpts) {
        if i0 >= self.vtx.len() || i1 >= self.vtx.len() || i2 >= self.vtx.len() {
            return;
        }
        let mut v0 = self.vtx[i0];
        let mut v1 = self.vtx[i1];
        let mut v2 = self.vtx[i2];

        // Flat shading: copy provoking vertex color to all 3 vertices.
        let gm = self.geometry_mode;
        let smooth = match gbi {
            Gbi::F3dex2 => (gm & F3DEX2_SHADING_SMOOTH) != 0,
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                (gm & F3D_SHADING_SMOOTH) != 0
            }
        };
        if !smooth {
            let prov = match flat_vtx {
                1 => v1,
                2 => v2,
                _ => v0,
            };
            v0.r = prov.r;
            v0.g = prov.g;
            v0.b = prov.b;
            v0.a = prov.a;
            v1.r = prov.r;
            v1.g = prov.g;
            v1.b = prov.b;
            v1.a = prov.a;
            v2.r = prov.r;
            v2.g = prov.g;
            v2.b = prov.b;
            v2.a = prov.a;
        }

        let (mut cull_front, cull_back) = match gbi {
            Gbi::F3dex2 => ((gm & F3DEX2_CULL_FRONT) != 0, (gm & F3DEX2_CULL_BACK) != 0),
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                ((gm & F3D_CULL_FRONT) != 0, (gm & F3D_CULL_BACK) != 0)
            }
        };
        if opts.reject_mode && gbi != Gbi::F3dex2 {
            // GBI 1 `.Rej` microcodes (`F3DLX.Rej`, `F3DLP.Rej`) ignore `G_CULL_FRONT`.
            cull_front = false;
        }

        let cr = self.clip_ratio;
        if opts.reject_mode {
            // `.Rej` microcodes never clip triangles; they reject any triangle with a vertex
            // outside the guard-band rejection box and pass all others directly to RDP scissoring.
            let out = |v: ClipVert| {
                v.w <= 1e-4 || v.x.abs() > v.w * cr || v.y.abs() > v.w * cr || v.z > v.w
            };
            if out(v0) || out(v1) || out(v2) {
                return;
            }
            let s0 = self.to_screen(v0);
            let s1 = self.to_screen(v1);
            let s2 = self.to_screen(v2);
            self.emit_screen_tri([s0, s1, s2], cull_front, cull_back, opts.no_subpixel);
            return;
        }

        // Fast trivial rejection outside clip volume (all 3 vertices outside the same frustum plane).
        if (v0.w <= 0.0 && v1.w <= 0.0 && v2.w <= 0.0)
            || (v0.x < -v0.w && v1.x < -v1.w && v2.x < -v2.w)
            || (v0.x > v0.w && v1.x > v1.w && v2.x > v2.w)
            || (v0.y < -v0.w && v1.y < -v1.w && v2.y < -v2.w)
            || (v0.y > v0.w && v1.y > v1.w && v2.y > v2.w)
            || (v0.z > v0.w && v1.z > v1.w && v2.z > v2.w)
            || (!opts.no_near_clip && v0.z < -v0.w && v1.z < -v1.w && v2.z < -v2.w)
        {
            return;
        }

        // In GBI 1 `F3DLX` / `F3DLP`, clearing `G_CLIPPING` (0x0080_0000) disables frustum clipping.
        // In `F3DEX2`, clipping is always enabled (`G_CLIPPING` is 0 in `gbi.h`).
        let clipping_enabled = if opts.no_subpixel { (gm & F3D_CLIPPING) != 0 } else { true };

        // Clip against near plane `w >= 1e-4`, optional near Z (`z >= -w` unless `.NoN`),
        // far Z (`z <= w`), and the RSP frustum ratio `[-cr*w, +cr*w]` (`G_MW_CLIP`).
        let needs_clip = v0.w <= 1e-4
            || v1.w <= 1e-4
            || v2.w <= 1e-4
            || (clipping_enabled
                && ((!opts.no_near_clip && (v0.z < -v0.w || v1.z < -v1.w || v2.z < -v2.w))
                    || v0.z > v0.w
                    || v1.z > v1.w
                    || v2.z > v2.w
                    || v0.x.abs() > v0.w * cr
                    || v1.x.abs() > v1.w * cr
                    || v2.x.abs() > v2.w * cr
                    || v0.y.abs() > v0.w * cr
                    || v1.y.abs() > v1.w * cr
                    || v2.y.abs() > v2.w * cr));

        if !needs_clip {
            let s0 = self.to_screen(v0);
            let s1 = self.to_screen(v1);
            let s2 = self.to_screen(v2);
            self.emit_screen_tri([s0, s1, s2], cull_front, cull_back, opts.no_subpixel);
            return;
        }

        // Sutherland-Hodgman clip against near-w (`w >= 1e-4`), optional near Z, far Z, and +/-cr*w guard band.
        let mut poly = [ClipVert::default(); 12];
        let mut tmp = [ClipVert::default(); 12];
        poly[0] = v0;
        poly[1] = v1;
        poly[2] = v2;
        let mut count = 3usize;

        count = clip_plane(&poly[..count], &mut tmp, |v| v.w - 1e-4);
        if count < 3 {
            return;
        }
        if opts.no_near_clip {
            poly[..count].copy_from_slice(&tmp[..count]);
        } else {
            count = clip_plane(&tmp[..count], &mut poly, |v| v.z + v.w);
            if count < 3 {
                return;
            }
        }
        count = clip_plane(&poly[..count], &mut tmp, |v| v.w - v.z);
        if count < 3 {
            return;
        }
        count = clip_plane(&tmp[..count], &mut poly, |v| v.x + v.w * cr);
        if count < 3 {
            return;
        }
        count = clip_plane(&poly[..count], &mut tmp, |v| v.w * cr - v.x);
        if count < 3 {
            return;
        }
        count = clip_plane(&tmp[..count], &mut poly, |v| v.y + v.w * cr);
        if count < 3 {
            return;
        }
        count = clip_plane(&poly[..count], &mut tmp, |v| v.w * cr - v.y);
        if count < 3 {
            return;
        }

        let s0 = self.to_screen(tmp[0]);
        for k in 1..(count - 1) {
            let s1 = self.to_screen(tmp[k]);
            let s2 = self.to_screen(tmp[k + 1]);
            self.emit_screen_tri([s0, s1, s2], cull_front, cull_back, opts.no_subpixel);
        }
    }

    #[inline(always)]
    fn to_screen(&self, v: ClipVert) -> ScreenVert {
        let (inv_w, ndc_x, ndc_y, ndc_z) = if v.w > 1e-6 {
            let iw = 1.0 / v.w;
            (iw, v.x * iw, v.y * iw, v.z * iw)
        } else {
            (1.0, 0.0, 0.0, -1.0)
        };
        // N64 viewport: Y is inverted (`trans_y - ndc_y * scale_y`), Z scaled into 0..32767 (`* 32`).
        ScreenVert {
            x: self.viewport.trans_x + ndc_x * self.viewport.scale_x,
            y: self.viewport.trans_y - ndc_y * self.viewport.scale_y,
            z: ((self.viewport.trans_z + ndc_z * self.viewport.scale_z) * 32.0).clamp(0.0, 32767.0),
            inv_w: inv_w.max(1e-7),
            r: v.r,
            g: v.g,
            b: v.b,
            a: v.a,
            s: v.s,
            t: v.t,
        }
    }

    fn emit_screen_tri(
        &mut self,
        [a, b, c]: [ScreenVert; 3],
        cull_front: bool,
        cull_back: bool,
        no_subpixel: bool,
    ) {
        // Screen-space signed area (Y-down): positive = CW (backface in N64 CCW front convention).
        let signed = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
        if signed.abs() < 1e-4 {
            return;
        }
        // In N64 screen space (Y-down), CCW front-facing triangles have `signed < 0`.
        let is_front = signed < 0.0;
        if (cull_front && is_front) || (cull_back && !is_front) {
            return;
        }

        // Sort vertices by Y ascending: v0.y <= v1.y <= v2.y.
        let (mut v0, mut v1, mut v2) = (a, b, c);
        if v0.y > v1.y {
            std::mem::swap(&mut v0, &mut v1);
        }
        if v1.y > v2.y {
            std::mem::swap(&mut v1, &mut v2);
        }
        if v0.y > v1.y {
            std::mem::swap(&mut v0, &mut v1);
        }

        // Quantize X and Y endpoints to RDP 13.2 / 11.2 fixed point (matches real N64 RSP screen coords)
        // before computing edge slopes and plane gradients. `F3DLX` / `F3DLP` truncate Y to integer
        // scanlines (`& !3`), dropping sub-scanline triangles.
        let mut yh_q = (v0.y * 4.0).floor() as i32;
        let mut ym_q = (v1.y * 4.0).floor() as i32;
        let mut yl_q = (v2.y * 4.0).floor() as i32;
        if no_subpixel {
            yh_q &= !3;
            ym_q &= !3;
            yl_q &= !3;
        }
        if yl_q <= yh_q {
            return;
        }
        v0.x = (v0.x * 4.0).floor() * 0.25;
        v1.x = (v1.x * 4.0).floor() * 0.25;
        v2.x = (v2.x * 4.0).floor() * 0.25;
        v0.y = (yh_q as f32) * 0.25;
        v1.y = (ym_q as f32) * 0.25;
        v2.y = (yl_q as f32) * 0.25;

        let dy_major = v2.y - v0.y;
        let dy_mid = v1.y - v0.y;
        let dy_low = v2.y - v1.y;

        let clamp_slope = |v: f32| v.clamp(-2047.0, 2047.0);
        let dx_major = clamp_slope((v2.x - v0.x) / dy_major);
        let has_mid = ym_q > yh_q;
        let has_low = yl_q > ym_q;
        let dx_mid = if has_mid { clamp_slope((v1.x - v0.x) / dy_mid) } else { 0.0 };
        let dx_low = if has_low { clamp_slope((v2.x - v1.x) / dy_low) } else { 0.0 };

        let area = (v1.x - v0.x) * dy_major - (v2.x - v0.x) * dy_mid;
        if area.abs() < 1e-4 {
            return;
        }
        let lft = u64::from(area > 0.0);
        let (p_dx1, p_dx2, p_dy_major, p_dy_mid, inv_area) =
            (v1.x - v0.x, v2.x - v0.x, dy_major, dy_mid, 1.0 / area);

        // In N64 RDP hardware, both XH and XM step from integer scanline `yh & !3`, while XL starts at `ym`.
        let yh_frac = ((yh_q & 3) as f32) * 0.25;
        let xh = v0.x - yh_frac * dx_major;
        let xm = if has_mid { v0.x - yh_frac * dx_mid } else { v0.x };
        let xl = v1.x;

        let shade = (self.geometry_mode & F3D_SHADE) != 0;
        let tex = self.tex_on;
        let zbuf = (self.geometry_mode & F3D_ZBUFFER) != 0;

        let op = 0x08u64
            | if shade { 4 } else { 0 }
            | if tex { 2 } else { 0 }
            | if zbuf { 1 } else { 0 };

        let mut words = [0u64; 22];

        // Word 0: opcode, lft, level, tile, YL, YM, YH.
        words[0] = (op << 56)
            | (lft << 55)
            | (u64::from(self.tex_level & 7) << 51)
            | (u64::from(self.tex_tile & 7) << 48)
            | (u64::from((yl_q as u32) & 0x3FFF) << 32)
            | (u64::from((ym_q as u32) & 0x3FFF) << 16)
            | u64::from((yh_q as u32) & 0x3FFF);
        words[1] = pack_2x16_16(xl, dx_low);
        words[2] = pack_2x16_16(xh, dx_major);
        words[3] = pack_2x16_16(xm, dx_mid);
        let mut len = 4usize;

        let yh_floor = (yh_q >> 2) as f32;
        let dx_start = xh - v0.x;
        let dy_start = yh_floor - v0.y;
        let plane = |f0: f32, f1: f32, f2: f32| -> (f32, f32, f32, f32) {
            let df1 = f1 - f0;
            let df2 = f2 - f0;
            let dfdx = (df1 * p_dy_major - df2 * p_dy_mid) * inv_area;
            let dfdy = (p_dx1 * df2 - p_dx2 * df1) * inv_area;
            let dfde = dfdy + dfdx * dx_major;
            (f0 + dx_start * dfdx + dy_start * dfdy, dfdx, dfde, dfdy)
        };

        if shade {
            let (r0, drdx, drde, drdy) = plane(v0.r, v1.r, v2.r);
            let (g0, dgdx, dgde, dgdy) = plane(v0.g, v1.g, v2.g);
            let (b0, dbdx, dbde, dbdy) = plane(v0.b, v1.b, v2.b);
            let (a0, dadx, dade, dady) = plane(v0.a, v1.a, v2.a);
            pack_4ch(
                &mut words[len..len + 8],
                [r0 + 0.5, g0 + 0.5, b0 + 0.5, a0 + 0.5],
                [drdx, dgdx, dbdx, dadx],
                [drde, dgde, dbde, dade],
                [drdy, dgdy, dbdy, dady],
            );
            len += 8;
        }

        if tex {
            let persp = (self.other_mode_h & 0x0008_0000) != 0;
            let (mut w0, mut w1, mut w2) = if persp {
                let max_iw = v0.inv_w.max(v1.inv_w).max(v2.inv_w).max(1e-7);
                let norm = 0.5 / max_iw; // Matches real RSP `W_max = 0x3FFF` (gives 2x headroom for S/T!)
                (v0.inv_w * norm, v1.inv_w * norm, v2.inv_w * norm)
            } else {
                (0.5, 0.5, 0.5)
            };
            // Ensure `S * 32 * w` and `T * 32 * w` never overflow signed 16-bit RDP integer texcoords.
            let max_st = (v0.s.abs().max(v0.t.abs()) * 32.0 * w0)
                .max(v1.s.abs().max(v1.t.abs()) * 32.0 * w1)
                .max(v2.s.abs().max(v2.t.abs()) * 32.0 * w2);
            if max_st > 16383.0 {
                let s = 16383.0 / max_st;
                w0 *= s;
                w1 *= s;
                w2 *= s;
            }
            let (s0, dsdx, dsde, dsdy) =
                plane(v0.s * 32.0 * w0, v1.s * 32.0 * w1, v2.s * 32.0 * w2);
            let (t0, dtdx, dtde, dtdy) =
                plane(v0.t * 32.0 * w0, v1.t * 32.0 * w1, v2.t * 32.0 * w2);
            let (ww0, dwdx, dwde, dwdy) = plane(w0 * 32767.0, w1 * 32767.0, w2 * 32767.0);
            pack_3ch(
                &mut words[len..len + 8],
                [s0, t0, ww0],
                [dsdx, dtdx, dwdx],
                [dsde, dtde, dwde],
                [dsdy, dtdy, dwdy],
            );
            len += 8;
        }

        if zbuf {
            let (z0, dzdx, dzde, dzdy) = plane(v0.z, v1.z, v2.z);
            words[len] = pack_2x16_16(z0, dzdx);
            words[len + 1] = pack_2x16_16(dzde, dzdy);
            len += 2;
        }

        self.push_rdp(&words[..len]);
    }

    /// Handles common RDP pass-through commands `0xE4..=0xFF`. Returns `true` if `op` was handled.
    fn handle_rdp_common<B: HleBus>(
        &mut self,
        op: u8,
        w0: u32,
        w1: u32,
        pc: &mut u32,
        bus: &mut B,
    ) -> bool {
        match op {
            0xE4 | 0xE5 => {
                // G_TEXRECT / G_TEXRECTFLIP:
                // - GBI 0/1 uses `0xB4` (`G_RDPHALF_1`) and `0xB3` (`G_RDPHALF_2`), while Fast3D
                //   and early F3DEX (e.g. Mario Kart 64 `F3DEX 0.95`) also use `0xB200_0000`
                //   (`G_RDPHALF_CONT`, distinct from `G_MODIFYVTX` whose `w0[23:16]` field is non-zero).
                // - F3DEX/F3DLX 1.2x allow `G_RDPHALF_1` to be pre-loaded earlier,
                //   leaving only `G_RDPHALF_2` after `0xE4`/`0xE5` (e.g. All-Star Baseball 99).
                let is_rdphalf_cont = |word: u64| -> bool { (word >> 32) == 0xB200_0000 };
                let (h1_op, h2_op) = (0xB4u8, 0xB3u8);
                let next0 = bus.read_u64(*pc);
                let op0 = (next0 >> 56) as u8;
                if op0 == h1_op {
                    self.rdp_half_1 = next0 as u32;
                    *pc = pc.wrapping_add(8);
                    let next1 = bus.read_u64(*pc);
                    let op1 = (next1 >> 56) as u8;
                    if op1 == h2_op || op1 == 0x00 || is_rdphalf_cont(next1) {
                        self.rdp_half_2 = next1 as u32;
                        *pc = pc.wrapping_add(8);
                    }
                } else if op0 == h2_op {
                    let next1 = bus.read_u64(pc.wrapping_add(8));
                    if is_rdphalf_cont(next1) {
                        self.rdp_half_1 = next0 as u32;
                        self.rdp_half_2 = next1 as u32;
                        *pc = pc.wrapping_add(16);
                    } else {
                        self.rdp_half_2 = next0 as u32;
                        *pc = pc.wrapping_add(8);
                    }
                } else if op0 == 0x00 || is_rdphalf_cont(next0) {
                    self.rdp_half_1 = next0 as u32;
                    let next1 = bus.read_u64(pc.wrapping_add(8));
                    self.rdp_half_2 = next1 as u32;
                    *pc = pc.wrapping_add(16);
                }
                let word0 = (u64::from(w0) << 32) | u64::from(w1);
                let word1 = (u64::from(self.rdp_half_1) << 32) | u64::from(self.rdp_half_2);
                self.push_rdp(&[word0, word1]);
                true
            }
            0xE9 => {
                // G_RDPFULLSYNC
                let word = (u64::from(w0) << 32) | u64::from(w1);
                self.push_rdp(&[word]);
                self.pending_full_sync = true;
                true
            }
            0xEF => {
                // G_RDPSETOTHERMODE
                self.other_mode_h = w0 & 0x00FF_FFFF;
                self.other_mode_l = w1;
                let word = (u64::from(w0) << 32) | u64::from(w1);
                self.push_rdp(&[word]);
                true
            }
            0xFD..=0xFF => {
                // G_SETTIMG / G_SETZIMG / G_SETCIMG: resolve segmented RDRAM address!
                let phys = self.seg_addr(w1);
                let word = (u64::from(w0) << 32) | u64::from(phys);
                self.push_rdp(&[word]);
                true
            }
            0xE6..=0xFC => {
                // Direct 1-word RDP pass-through commands.
                let word = (u64::from(w0) << 32) | u64::from(w1);
                self.push_rdp(&[word]);
                true
            }
            _ => false,
        }
    }

    /// Evaluates `G_CULLDL` over vertex range `start..=end`. Returns `true` if all vertices lie
    /// outside the same homogeneous frustum half-space (so the current display list should return).
    fn cull_dl(&self, start: usize, end: usize, no_near_clip: bool) -> bool {
        if start > end || end >= self.vtx.len() {
            return false;
        }
        // A point on a plane counts as outside (watched on F3DEX 1.23 and 2.08).
        let mut all_out = 0x3Fu8;
        for v in &self.vtx[start..=end] {
            let mut out = 0u8;
            if v.x + v.w <= 0.0 {
                out |= 1 << 0;
            }
            if v.w - v.x <= 0.0 {
                out |= 1 << 1;
            }
            if v.y + v.w <= 0.0 {
                out |= 1 << 2;
            }
            if v.w - v.y <= 0.0 {
                out |= 1 << 3;
            }
            if v.w - v.z <= 0.0 {
                out |= 1 << 4;
            }
            // Without near clipping it is the plane of the eye.
            if if no_near_clip { v.w <= 0.0 } else { v.z + v.w <= 0.0 } {
                out |= 1 << 5;
            }
            all_out &= out;
            if all_out == 0 {
                return false;
            }
        }
        all_out != 0
    }

    /// Drops what the task drew so far, for the exact RSP to run it from the start.
    fn give_up(&mut self) -> bool {
        self.pending_words.clear();
        self.pending_lens.clear();
        self.pending_full_sync = false;
        false
    }

    /// Recognizes the microcode that `G_LOAD_UCODE` names.
    fn loaded_kind<B: HleBus>(
        &mut self,
        code: u32,
        data: u32,
        data_size: u32,
        bus: &mut B,
    ) -> UcodeKind {
        let (code, data) = (code & 0x1FFF_FFFF, data & 0x1FFF_FFFF);
        let fingerprint = loaded_ucode_fingerprint(code, data, bus);
        let known = self.loaded.iter().position(|l| (l.code, l.data) == (code, data));
        if let Some(l) = known.map(|i| self.loaded[i])
            && l.fingerprint == fingerprint
        {
            return l.kind;
        }
        let kind = identify_loaded_ucode(code, data, data_size + 1, bus);
        let entry = LoadedUcode { code, data, fingerprint, kind };
        match known {
            Some(i) => self.loaded[i] = entry,
            None => {
                self.loaded.truncate(15);
                self.loaded.push(entry);
            }
        }
        kind
    }

    /// Goes on with another microcode.
    ///
    /// Segments, matrices, the viewport, other modes and the scissor stay. Geometry mode, texture
    /// state, lights, fog and vertices do not, and GBI 1 also takes other modes back to their start
    /// (watched with F3DZEX and S2DEX of GBI 2, and with F3DLX 1.21 and F3DEX 1.23).
    fn load_ucode(&mut self, variant: Variant) {
        self.reset_ucode_data(variant.gbi, variant.opts);
        (self.fog_mul, self.fog_off) = (0.0, 0.0);
        if variant.gbi != Gbi::F3dex2 {
            (self.other_mode_h, self.other_mode_l) = (FIRST_OTHER_MODES, 0);
        }
        self.vtx = [ClipVert::default(); 64];
        self.highlight = variant.highlight.then(Highlight::new);
        self.s2dex = variant.s2dex.map(|rev| {
            let mut s2dex = S2dex::new(rev);
            if let Some((w0, w1)) = self.scissor {
                s2dex.set_scissor(w0, w1);
            }
            s2dex
        });
    }

    fn run_dl<B: HleBus>(
        &mut self,
        task: &OsTask,
        variant: Variant,
        bus: &mut B,
        counts: &mut HleCounts,
    ) -> bool {
        let ok = if let Some(mem) = bus.rdram_slice() {
            let mut slice_bus = SliceReadBus(mem);
            self.run_dl_walk(task, variant, &mut slice_bus, counts)
        } else {
            self.run_dl_walk(task, variant, bus, counts)
        };
        if ok {
            self.flush_rdp(bus, &mut counts.rdp_cmds);
        }
        ok
    }

    fn run_dl_walk<B: HleBus>(
        &mut self,
        task: &OsTask,
        Variant { mut gbi, mut opts, s2dex, mut lines, mut makes_matrix, highlight }: Variant,
        bus: &mut B,
        counts: &mut HleCounts,
    ) -> bool {
        self.reset_task(gbi, opts);
        self.s2dex = s2dex.map(S2dex::new);
        self.highlight = highlight.then(Highlight::new);
        self.scissor = None;

        let mut pc = task.data_ptr & 0x00FF_FFFF;
        let mut stack = [0u32; 32];
        let mut sp = 0usize;
        let mut steps = 0u32;
        let mut task_unk_ops = 0u64;
        let mut task_last_unk = 0u8;

        let mut sprite: Option<Sprite2d> = None;
        while steps < 250_000 {
            let cur_pc = pc;
            steps += 1;
            let raw = bus.read_u64(pc);
            pc = pc.wrapping_add(8);
            let w0 = (raw >> 32) as u32;
            let w1 = raw as u32;
            let op = (w0 >> 24) as u8;

            // GBI 2 keeps a texture rectangle, and `G_RDPHALF_2` draws it, each time that it comes
            // (watched on F3DEX 2.08).
            if gbi == Gbi::F3dex2 && matches!(op, 0xE4 | 0xE5) {
                self.texture_rectangle = [w0, w1];
                continue;
            }
            if gbi == Gbi::F3dex2 && op == 0xF1 {
                self.rdp_half_2 = w1;
                if self.texture_rectangle[0] == 0 {
                    continue;
                }
                let [w0, w1] = self.texture_rectangle.map(u64::from);
                let half = u64::from(self.rdp_half_1);
                self.push_rdp(&[w0 << 32 | w1, half << 32 | u64::from(self.rdp_half_2)]);
                continue;
            }

            let gbi2 = gbi == Gbi::F3dex2;
            if op == 0xED {
                self.scissor = Some((w0, w1));
            }
            if let Some(s2dex) = &mut self.s2dex {
                let mut env = s2dex::Env {
                    segments: &self.segments,
                    bus: &mut *bus,
                    words: &mut self.pending_words,
                    lens: &mut self.pending_lens,
                };
                match s2dex.exec(w0, w1, &mut env) {
                    Step::Done => continue,
                    Step::Shared => {}
                    Step::Unsupported => return self.give_up(),
                }
            }
            let draws =
                if gbi2 { (0x05..=0x08).contains(&op) } else { matches!(op, 0xB1 | 0xB5 | 0xBF) };
            if lines && draws {
                return self.give_up();
            }
            // From the first sprite on, two numbers of Fast3D mean the commands for sprites.
            if gbi == Gbi::Fast3D && (op == 0x09 || sprite.is_some() && matches!(op, 0xBD | 0xBE)) {
                let mut env = s2dex::Env {
                    segments: &self.segments,
                    bus: &mut *bus,
                    words: &mut self.pending_words,
                    lens: &mut self.pending_lens,
                };
                match (&mut sprite, op) {
                    (Some(s), 0xBE) => s.scale_flip(w0, w1),
                    (Some(s), 0xBD) => {
                        let low = self.other_mode_l;
                        if s.draw(w1, &mut self.other_mode_h, low, &mut env) == Step::Unsupported {
                            return self.give_up();
                        }
                    }
                    _ => sprite = Some(Sprite2d::new(w1, &mut env)),
                }
                continue;
            }
            if op == if gbi2 { 0xDD } else { 0xAF } {
                // G_LOAD_UCODE: the RDPHALF_1 before it has the address of the data.
                let kind = self.loaded_kind(w1, self.rdp_half_1, w0 & 0xFFFF, bus);
                let Some(variant) = Variant::of(kind) else { return self.give_up() };
                (gbi, opts, lines) = (variant.gbi, variant.opts, variant.lines);
                makes_matrix = variant.makes_matrix;
                self.load_ucode(variant);
                sprite = None;
                continue;
            }

            // Common RDP commands (`0xE4..=0xFF`) are shared across Fast3D, F3DEX, and F3DEX2!
            if op >= 0xE4 && self.handle_rdp_common(op, w0, w1, &mut pc, bus) {
                continue;
            }

            match gbi {
                Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => match op {
                    0x00 | 0xC0 => {} // G_SPNOOP / G_NOOP
                    0x09 => {
                        // G_SPRITE2D_BASE, which only Fast3D 2.0H is known to have.
                        return self.give_up();
                    }
                    0x01 => {
                        // G_MTX
                        let flags = ((w0 >> 16) & 0xFF) as u8;
                        let addr = self.seg_addr(w1);
                        self.cmd_mtx(flags, addr, gbi, bus);
                    }
                    0x03 => {
                        // G_MOVEMEM
                        let kind = ((w0 >> 16) & 0xFF) as u8;
                        let addr = self.seg_addr(w1);
                        match kind {
                            0x80 => self.load_viewport(addr, bus),
                            0x82 => self.load_lookat(true, addr, bus),
                            0x84 => self.load_lookat(false, addr, bus),
                            0x86..=0x96 => {
                                let idx = usize::from((kind - 0x86) / 2);
                                self.load_light(idx, addr, bus);
                            }
                            0x9E | 0x98 | 0x9A | 0x9C => {
                                // G_MV_MATRIX_1..4 (`gSPForceMatrix` in GBI 0/1): four 16-byte chunks
                                // into the 64-byte pre-multiplied MVP matrix.
                                let dst_off = match kind {
                                    0x9E => 0,
                                    0x98 => 16,
                                    0x9A => 32,
                                    _ => 48,
                                };
                                bus.rdram_read(
                                    addr,
                                    &mut self.force_mtx_raw[dst_off..dst_off + 16],
                                );
                                self.mvp = Mat4::from_n64_bytes(&self.force_mtx_raw);
                                self.mvp_written = None;
                                self.mvp_dirty = false;
                            }
                            _ => {}
                        }
                    }
                    0x04 => {
                        // G_VTX
                        let (v0, n) = match gbi {
                            Gbi::Fast3D | Gbi::F3dGoldenEye => {
                                (((w0 >> 16) & 0x0F) as usize, (((w0 >> 20) & 0x0F) + 1) as usize)
                            }
                            Gbi::F3dWrus => {
                                // Wave Race 64 `F3DWRUS`: `v0 * 5` in bits 23..16, `n` in bits 15..9.
                                ((((w0 >> 16) & 0xFF) / 5) as usize, ((w0 >> 9) & 0x7F) as usize)
                            }
                            Gbi::F3dex | Gbi::F3dex2 => {
                                // F3DEX (GBI 1): `v0 * 2` is in bits 23..16, `n` is in bits 15..10.
                                (((w0 >> 17) & 0x7F) as usize, ((w0 >> 10) & 0x3F) as usize)
                            }
                        };
                        let addr = self.seg_addr(w1);
                        self.cmd_vtx(v0, n, addr, bus);
                    }
                    0x06 => {
                        // G_DL
                        let branch = ((w0 >> 16) & 0xFF) != 0;
                        if !branch {
                            if sp >= stack.len() {
                                break;
                            }
                            stack[sp] = pc;
                            sp += 1;
                        }
                        pc = self.seg_addr(w1);
                    }
                    0xB1 => {
                        // G_TRI2 (F3DEX) or G_TRI4 (Rare Fast3D / GoldenEye 007).
                        if gbi == Gbi::F3dex {
                            let a0 = ((w0 >> 17) & 0x7F) as usize;
                            let a1 = ((w0 >> 9) & 0x7F) as usize;
                            let a2 = ((w0 >> 1) & 0x7F) as usize;
                            let b0 = ((w1 >> 17) & 0x7F) as usize;
                            let b1 = ((w1 >> 9) & 0x7F) as usize;
                            let b2 = ((w1 >> 1) & 0x7F) as usize;
                            self.draw_tri([a0, a1, a2], 0, gbi, opts);
                            self.draw_tri([b0, b1, b2], 0, gbi, opts);
                        } else if gbi == Gbi::F3dGoldenEye {
                            for t in 0..4 {
                                let i0 = ((w1 >> (t * 8)) & 0x0F) as usize;
                                let i1 = ((w1 >> (t * 8 + 4)) & 0x0F) as usize;
                                let i2 = ((w0 >> (t * 4)) & 0x0F) as usize;
                                if i0 != i1 && i1 != i2 && i0 != i2 {
                                    self.draw_tri([i0, i1, i2], 0, gbi, opts);
                                }
                            }
                        }
                    }
                    0xB2 => {
                        // G_MODIFYVTX (F3DEX)
                        let field = ((w0 >> 16) & 0xFF) as u8;
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        if v_idx < self.vtx.len() {
                            match field {
                                0x10 => {
                                    // G_MWO_POINT_RGBA
                                    self.vtx[v_idx].r = f32::from((w1 >> 24) as u8);
                                    self.vtx[v_idx].g = f32::from((w1 >> 16) as u8);
                                    self.vtx[v_idx].b = f32::from((w1 >> 8) as u8);
                                    self.vtx[v_idx].a = f32::from(w1 as u8);
                                }
                                0x14 => {
                                    // G_MWO_POINT_ST
                                    let s = f32::from((w1 >> 16) as i16);
                                    let t = f32::from(w1 as i16);
                                    self.vtx[v_idx].s = s * (1.0 / 32.0);
                                    self.vtx[v_idx].t = t * (1.0 / 32.0);
                                }
                                0x18 => {
                                    // G_MWO_POINT_XYSCREEN (s13.2 screen coordinates)
                                    let sx = f32::from((w1 >> 16) as i16) * 0.25;
                                    let sy = f32::from(w1 as i16) * 0.25;
                                    let v = &mut self.vtx[v_idx];
                                    if v.w <= 1e-4 {
                                        v.w = 1.0;
                                    }
                                    if self.viewport.scale_x.abs() > 1e-6 {
                                        v.x = ((sx - self.viewport.trans_x)
                                            / self.viewport.scale_x)
                                            * v.w;
                                    }
                                    if self.viewport.scale_y.abs() > 1e-6 {
                                        v.y = ((self.viewport.trans_y - sy)
                                            / self.viewport.scale_y)
                                            * v.w;
                                    }
                                }
                                0x1C => {
                                    // G_MWO_POINT_ZSCREEN (upper 16 bits = screen Z in 0..32767)
                                    let sz = f32::from((w1 >> 16) as u16) * (1.0 / 32.0);
                                    let v = &mut self.vtx[v_idx];
                                    if v.w <= 1e-4 {
                                        v.w = 1.0;
                                    }
                                    if self.viewport.scale_z.abs() > 1e-6 {
                                        v.z = ((sz - self.viewport.trans_z)
                                            / self.viewport.scale_z)
                                            * v.w;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    0xB3 => self.rdp_half_2 = w1,
                    0xB4 => self.rdp_half_1 = w1,
                    0xB5 => {
                        // G_QUAD (F3DEX stride-2, F3DWRUS stride-5; in Fast3D 0xB5 is G_LINE3D, ignored by gspFast3D).
                        if matches!(gbi, Gbi::F3dex | Gbi::F3dWrus) {
                            let div = if gbi == Gbi::F3dWrus { 5 } else { 2 };
                            let i0 = (((w1 >> 24) & 0xFF) / div) as usize;
                            let i1 = (((w1 >> 16) & 0xFF) / div) as usize;
                            let i2 = (((w1 >> 8) & 0xFF) / div) as usize;
                            let i3 = ((w1 & 0xFF) / div) as usize;
                            self.draw_tri([i0, i1, i2], 0, gbi, opts);
                            self.draw_tri([i0, i2, i3], 0, gbi, opts);
                        }
                    }
                    0xB6 => self.geometry_mode &= !w1, // G_CLEARGEOMETRYMODE
                    0xB7 => self.geometry_mode |= w1,  // G_SETGEOMETRYMODE
                    0xB8 => {
                        // G_ENDDL
                        if sp == 0 {
                            break;
                        }
                        sp -= 1;
                        pc = stack[sp];
                    }
                    0xB9 => {
                        // G_SETOTHERMODE_L: real N64 RSP clears `mask` then ORs full `w1`.
                        let shift = (w0 >> 8) & 0xFF;
                        let len = w0 & 0xFF;
                        let mask = other_mode_mask(shift, len);
                        self.other_mode_l = (self.other_mode_l & !mask) | w1;
                        self.emit_other_mode();
                    }
                    0xBA => {
                        // G_SETOTHERMODE_H: real N64 RSP clears `mask` then ORs full `w1`.
                        let shift = (w0 >> 8) & 0xFF;
                        let len = w0 & 0xFF;
                        let mask = other_mode_mask(shift, len);
                        self.other_mode_h = (self.other_mode_h & !mask) | w1;
                        self.emit_other_mode();
                    }
                    0xBB => {
                        // G_TEXTURE
                        self.tex_level = ((w0 >> 11) & 0x07) as u8;
                        self.tex_tile = ((w0 >> 8) & 0x07) as u8;
                        self.tex_on = (w0 & 0xFF) != 0;
                        let ss = (w1 >> 16) & 0xFFFF;
                        let st = w1 & 0xFFFF;
                        self.tex_scale_s = if ss == 0xFFFF { 1.0 } else { (ss as f32) / 65536.0 };
                        self.tex_scale_t = if st == 0xFFFF { 1.0 } else { (st as f32) / 65536.0 };
                    }
                    0xBC => {
                        // G_MOVEWORD
                        let index = (w0 & 0xFF) as u8;
                        let offset = ((w0 >> 8) & 0xFFFF) as u16;
                        match index {
                            0x02 => {
                                // G_MW_NUMLIGHT: Fast3D uses `((w1 - 0x80000000) >> 5) - 1`
                                let n = (w1.wrapping_sub(0x8000_0000) >> 5).saturating_sub(1);
                                self.num_lights = (n as usize).min(8);
                                self.lights_dirty = true;
                            }
                            0x04 => {
                                // G_MW_CLIP: frustum clip ratio (`FRUSTRATIO_1..FRUSTRATIO_6`).
                                let r = f32::from((w1 as i16).unsigned_abs());
                                if (1.0..=6.0).contains(&r) {
                                    self.clip_ratio = r;
                                }
                            }
                            0x06 => {
                                // G_MW_SEGMENT
                                let seg = usize::from(offset >> 2) & 0x0F;
                                self.segments[seg] = w1 & 0x00FF_FFFF;
                            }
                            0x08 => {
                                // G_MW_FOG
                                self.fog_mul = f32::from((w1 >> 16) as i16);
                                self.fog_off = f32::from(w1 as i16);
                            }
                            0x0A => {
                                // G_MW_LIGHTCOL: Fast3D/F3DEX light slots are 32 bytes apart (offset >> 5).
                                let idx = usize::from(offset >> 5);
                                if idx < self.lights.len() {
                                    self.lights[idx].r = f32::from((w1 >> 24) as u8);
                                    self.lights[idx].g = f32::from((w1 >> 16) as u8);
                                    self.lights[idx].b = f32::from((w1 >> 8) as u8);
                                }
                            }
                            0x0C => {
                                // G_MW_FORCEMTX: keep pre-multiplied MVP loaded by G_MV_MATRIX_1..4.
                                self.mvp_dirty = false;
                            }
                            _ => {}
                        }
                    }
                    0xBD => self.cmd_popmtx(1), // G_POPMTX
                    0xBE => {
                        // G_CULLDL (GBI 0: vstart*40 / (vend+1)*40; GBI 1 F3DEX: vstart*2 / vend*2).
                        let (v0, vn) = match gbi {
                            Gbi::F3dex => {
                                (((w0 & 0xFFFF) >> 1) as usize, ((w1 & 0xFFFF) >> 1) as usize)
                            }
                            _ => {
                                let s = ((w0 & 0xFFFF) / 40) as usize;
                                let e_excl = ((w1 & 0xFFFF) / 40) as usize;
                                (s, e_excl.saturating_sub(1))
                            }
                        };
                        if self.cull_dl(v0, vn, opts.no_near_clip) {
                            if sp == 0 {
                                break;
                            }
                            sp -= 1;
                            pc = stack[sp];
                        }
                    }
                    0xBF => {
                        // G_TRI1
                        let div = match gbi {
                            Gbi::Fast3D | Gbi::F3dGoldenEye => 10,
                            Gbi::F3dWrus => 5,
                            Gbi::F3dex | Gbi::F3dex2 => 2,
                        };
                        let flat_vtx = ((w1 >> 24) & 0xFF) as usize;
                        let i0 = (((w1 >> 16) & 0xFF) / div) as usize;
                        let i1 = (((w1 >> 8) & 0xFF) / div) as usize;
                        let i2 = ((w1 & 0xFF) / div) as usize;
                        self.draw_tri([i0, i1, i2], flat_vtx, gbi, opts);
                    }
                    0xB0 => {
                        // G_BRANCH_Z (F3DEX): `w1` is `G_MAXZ << 16` (`s.z << 11`, where `s.z` is `z_screen * 32`).
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        let z_val = w1 as i32;
                        if v_idx < self.vtx.len() {
                            let s = self.to_screen(self.vtx[v_idx]);
                            if ((s.z as i32) << 11) <= z_val {
                                pc = self.seg_addr(self.rdp_half_1);
                            }
                        }
                    }
                    other => {
                        task_unk_ops += 1;
                        task_last_unk = other;
                    }
                },
                Gbi::F3dex2 => match op {
                    0x00 | 0xE0 => {} // G_NOOP / G_SPNOOP
                    0x01 => {
                        // G_VTX
                        let n = ((w0 >> 12) & 0xFF) as usize;
                        let end = ((w0 & 0xFF) >> 1) as usize;
                        let v0 = end.saturating_sub(n);
                        let addr = self.seg_addr(w1);
                        let lit = F3D_LIGHTING | F3D_TEXTURE_GEN;
                        if self.highlight.as_ref().is_some_and(|h| h.table.is_none())
                            && self.geometry_mode & (lit | F3D_FOG) == lit
                        {
                            return self.give_up();
                        }
                        self.cmd_vtx(v0, n, addr, bus);
                    }
                    0x02 => {
                        // G_MODIFYVTX
                        let field = ((w0 >> 16) & 0xFF) as u8;
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        if v_idx < self.vtx.len() {
                            match field {
                                0x10 => {
                                    self.vtx[v_idx].r = f32::from((w1 >> 24) as u8);
                                    self.vtx[v_idx].g = f32::from((w1 >> 16) as u8);
                                    self.vtx[v_idx].b = f32::from((w1 >> 8) as u8);
                                    self.vtx[v_idx].a = f32::from(w1 as u8);
                                }
                                0x14 => {
                                    let s = f32::from((w1 >> 16) as i16);
                                    let t = f32::from(w1 as i16);
                                    self.vtx[v_idx].s = s * (1.0 / 32.0);
                                    self.vtx[v_idx].t = t * (1.0 / 32.0);
                                }
                                0x18 => {
                                    // G_MWO_POINT_XYSCREEN (s13.2 screen coordinates)
                                    let sx = f32::from((w1 >> 16) as i16) * 0.25;
                                    let sy = f32::from(w1 as i16) * 0.25;
                                    let v = &mut self.vtx[v_idx];
                                    if v.w <= 1e-4 {
                                        v.w = 1.0;
                                    }
                                    if self.viewport.scale_x.abs() > 1e-6 {
                                        v.x = ((sx - self.viewport.trans_x)
                                            / self.viewport.scale_x)
                                            * v.w;
                                    }
                                    if self.viewport.scale_y.abs() > 1e-6 {
                                        v.y = ((self.viewport.trans_y - sy)
                                            / self.viewport.scale_y)
                                            * v.w;
                                    }
                                }
                                0x1C => {
                                    // G_MWO_POINT_ZSCREEN (upper 16 bits = screen Z in 0..32767)
                                    let sz = f32::from((w1 >> 16) as u16) * (1.0 / 32.0);
                                    let v = &mut self.vtx[v_idx];
                                    if v.w <= 1e-4 {
                                        v.w = 1.0;
                                    }
                                    if self.viewport.scale_z.abs() > 1e-6 {
                                        v.z = ((sz - self.viewport.trans_z)
                                            / self.viewport.scale_z)
                                            * v.w;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    0x03 => {
                        // G_CULLDL (F3DEX2: vstart*2 in w0[15:0], vend*2 in w1[15:0]).
                        let v0 = ((w0 & 0xFFFF) >> 1) as usize;
                        let vn = ((w1 & 0xFFFF) >> 1) as usize;
                        if self.cull_dl(v0, vn, opts.no_near_clip) {
                            if sp == 0 {
                                break;
                            }
                            sp -= 1;
                            pc = stack[sp];
                        }
                    }
                    0x04 => {
                        // G_BRANCH_Z (F3DEX2): `w1` is `G_MAXZ << 16` (`s.z << 11`, where `s.z` is `z_screen * 32`).
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        let z_val = w1 as i32;
                        if v_idx < self.vtx.len() {
                            let s = self.to_screen(self.vtx[v_idx]);
                            if ((s.z as i32) << 11) <= z_val {
                                pc = self.seg_addr(self.rdp_half_1);
                            }
                        }
                    }
                    0x05 => {
                        // G_TRI1
                        let i0 = ((w0 >> 17) & 0x7F) as usize;
                        let i1 = ((w0 >> 9) & 0x7F) as usize;
                        let i2 = ((w0 >> 1) & 0x7F) as usize;
                        self.draw_tri([i0, i1, i2], 0, gbi, opts);
                    }
                    0x06 | 0x07 => {
                        // G_TRI2 / G_QUAD
                        let a0 = ((w0 >> 17) & 0x7F) as usize;
                        let a1 = ((w0 >> 9) & 0x7F) as usize;
                        let a2 = ((w0 >> 1) & 0x7F) as usize;
                        let b0 = ((w1 >> 17) & 0x7F) as usize;
                        let b1 = ((w1 >> 9) & 0x7F) as usize;
                        let b2 = ((w1 >> 1) & 0x7F) as usize;
                        self.draw_tri([a0, a1, a2], 0, gbi, opts);
                        self.draw_tri([b0, b1, b2], 0, gbi, opts);
                    }
                    // G_SPECIAL_1: the combined matrix is made now from the two current ones, so
                    // that words of it can be written (watched, with any parameter).
                    0xD5 if makes_matrix && w1 == 0 => {
                        self.mvp_dirty = true;
                        self.ensure_mvp();
                    }
                    0x09 | 0xD5 | 0xDD => {
                        // Unsupported Sprite2D (0x09), G_SPECIAL_1 (0xD5) with an address, or
                        // G_LOAD_UCODE (0xDD):
                        // discard buffered RDP commands and fall back cleanly to LLE RSP.
                        return self.give_up();
                    }
                    0xD6 if w0 == highlight::LOAD_TABLE && self.highlight.is_some() => {
                        let mut table = [0; 256];
                        bus.rdram_read(self.seg_addr(w1), &mut table);
                        if let Some(highlight) = &mut self.highlight {
                            highlight.table = Some(table);
                        }
                    }
                    0xD7 => {
                        // G_TEXTURE
                        self.tex_level = ((w0 >> 11) & 0x07) as u8;
                        self.tex_tile = ((w0 >> 8) & 0x07) as u8;
                        self.tex_on = ((w0 >> 1) & 0x7F) != 0;
                        let ss = (w1 >> 16) & 0xFFFF;
                        let st = w1 & 0xFFFF;
                        self.tex_scale_s = if ss == 0xFFFF { 1.0 } else { (ss as f32) / 65536.0 };
                        self.tex_scale_t = if st == 0xFFFF { 1.0 } else { (st as f32) / 65536.0 };
                    }
                    0xD8 => {
                        // G_POPMTX
                        let count = (w1 / 64).max(1) as usize;
                        self.cmd_popmtx(count);
                    }
                    0xD9 => {
                        // G_GEOMETRYMODE: `(mode & clear) | set`
                        self.geometry_mode = (self.geometry_mode & (w0 & 0x00FF_FFFF)) | w1;
                    }
                    0xDA => {
                        // G_MTX
                        let flags = (w0 & 0xFF) as u8;
                        let addr = self.seg_addr(w1);
                        self.cmd_mtx(flags, addr, gbi, bus);
                    }
                    0xDB => {
                        // G_MOVEWORD
                        let index = ((w0 >> 16) & 0xFF) as u8;
                        let offset = (w0 & 0xFFFF) as u16;
                        match index {
                            // G_MW_MATRIX
                            0x00 => self.write_mvp(usize::from(offset), w1),
                            0x02 => {
                                // G_MW_NUMLIGHT: F3DEX2 stores `num_lights * 24`
                                self.num_lights = ((w1 / 24) as usize).min(8);
                                self.lights_dirty = true;
                            }
                            0x04 => {
                                // G_MW_CLIP: frustum clip ratio (`FRUSTRATIO_1..FRUSTRATIO_6`).
                                let r = f32::from((w1 as i16).unsigned_abs());
                                if (1.0..=6.0).contains(&r) {
                                    self.clip_ratio = r;
                                }
                            }
                            0x06 => {
                                // G_MW_SEGMENT
                                let seg = usize::from(offset >> 2) & 0x0F;
                                self.segments[seg] = w1 & 0x00FF_FFFF;
                            }
                            0x08 => {
                                // G_MW_FOG
                                self.fog_mul = f32::from((w1 >> 16) as i16);
                                self.fog_off = f32::from(w1 as i16);
                            }
                            0x0A => {
                                // G_MW_LIGHTCOL
                                let idx = usize::from(offset / 24);
                                if idx < self.lights.len() {
                                    self.lights[idx].r = f32::from((w1 >> 24) as u8);
                                    self.lights[idx].g = f32::from((w1 >> 16) as u8);
                                    self.lights[idx].b = f32::from((w1 >> 8) as u8);
                                }
                            }
                            0x0C => {
                                // G_MW_FORCEMTX: marks pre-multiplied MVP loaded by G_MV_MATRIX as current.
                                self.mvp_dirty = false;
                            }
                            _ => {}
                        }
                    }
                    0xDC => {
                        // G_MOVEMEM
                        let index = (w0 & 0xFF) as u8;
                        let offset = ((w0 >> 8) & 0xFF) as usize;
                        let addr = self.seg_addr(w1);
                        match index {
                            0x08 => self.load_viewport(addr, bus),
                            0x0A => {
                                // G_MV_LIGHT: offset 0=lookat_x, 3=lookat_y, >=6=lights (`(offset*8 - 48)/24`)
                                let byte_off = offset * 8;
                                if byte_off == 0 {
                                    self.load_lookat(false, addr, bus);
                                } else if byte_off == 24 {
                                    self.load_lookat(true, addr, bus);
                                } else if byte_off >= 48 {
                                    let idx = (byte_off - 48) / 24;
                                    self.load_light(idx, addr, bus);
                                }
                            }
                            0x0E => {
                                // G_MV_MATRIX (`gSPForceMatrix`): load pre-multiplied 64-byte MVP directly.
                                let mut raw = [0u8; 64];
                                bus.rdram_read(addr, &mut raw);
                                self.mvp = Mat4::from_n64_bytes(&raw);
                                self.mvp_written = None;
                                self.mvp_dirty = false;
                            }
                            _ => {}
                        }
                    }
                    0xDE => {
                        // G_DL
                        let branch = ((w0 >> 16) & 0xFF) != 0;
                        let target = self.seg_addr(w1);
                        if branch && target == cur_pc {
                            // Self-branching CPU/RSP streaming sentinel (e.g. Midway Gauntlet Legends):
                            // CPU patches this word while RSP spins concurrently, so fall back to LLE RSP.
                            self.pending_words.clear();
                            self.pending_lens.clear();
                            self.pending_full_sync = false;
                            return false;
                        }
                        if !branch {
                            if sp >= stack.len() {
                                break;
                            }
                            stack[sp] = pc;
                            sp += 1;
                        }
                        pc = target;
                    }
                    0xDF => {
                        // G_ENDDL
                        if sp == 0 {
                            break;
                        }
                        sp -= 1;
                        pc = stack[sp];
                    }
                    0xE1 => self.rdp_half_1 = w1,
                    0xE2 => {
                        // G_SETOTHERMODE_L (F3DEX2 encoding: `len = (w0 & 0xFF) + 1`, `shift = 32 - len - ((w0 >> 8) & 0xFF)`)
                        let len = (w0 & 0xFF) + 1;
                        let sft = (w0 >> 8) & 0xFF;
                        let shift = 32u32.saturating_sub(len + sft);
                        let mask = other_mode_mask(shift, len);
                        self.other_mode_l = (self.other_mode_l & !mask) | w1;
                        self.emit_other_mode();
                    }
                    0xE3 => {
                        // G_SETOTHERMODE_H
                        let len = (w0 & 0xFF) + 1;
                        let sft = (w0 >> 8) & 0xFF;
                        let shift = 32u32.saturating_sub(len + sft);
                        let mask = other_mode_mask(shift, len);
                        self.other_mode_h = (self.other_mode_h & !mask) | w1;
                        self.emit_other_mode();
                    }
                    other => {
                        task_unk_ops += 1;
                        task_last_unk = other;
                    }
                },
            }
        }
        if steps >= 250_000 {
            self.pending_words.clear();
            self.pending_lens.clear();
            self.pending_full_sync = false;
            return false;
        }
        if task_unk_ops > 0 {
            counts.unknown_gfx_ops += task_unk_ops;
            counts.last_unknown_gfx_op = task_last_unk;
        }
        true
    }
}

/// Zero-overhead read-only `HleBus` adapter backed by a contiguous RDRAM slice so `run_dl_walk`
/// monomorphizes away per-word bus dispatch and fallback branches during display list traversal.
struct SliceReadBus<'a>(&'a [u8]);

impl HleBus for SliceReadBus<'_> {
    #[inline(always)]
    fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
        let s = (addr & 0x00FF_FFFF) as usize;
        if let Some(src) = self.0.get(s..s + dst.len()) {
            dst.copy_from_slice(src);
        } else {
            dst.fill(0);
        }
    }
    #[inline(always)]
    fn rdram_write(&mut self, _addr: u32, _src: &[u8]) {}
    #[inline(always)]
    fn emit_rdp(&mut self, _words: &[u64]) {}
    #[inline(always)]
    fn rdram_slice(&mut self) -> Option<&[u8]> {
        Some(self.0)
    }
    #[inline(always)]
    fn rdp_full_sync(&mut self) {}
}

/// Computes a safe 32-bit field mask for `G_SETOTHERMODE_L/H`.
#[inline(always)]
fn other_mode_mask(shift: u32, len: u32) -> u32 {
    if shift >= 32 || len == 0 {
        0
    } else if len >= 32 {
        !0u32 << shift
    } else {
        ((1u32 << len) - 1).wrapping_shl(shift)
    }
}

/// Clips a convex polygon against a single linear half-space `dist(v) >= 0`.
fn clip_plane(src: &[ClipVert], dst: &mut [ClipVert; 12], dist: impl Fn(ClipVert) -> f32) -> usize {
    let n = src.len();
    if n < 3 {
        return 0;
    }
    let mut out = 0usize;
    let mut prev = src[n - 1];
    let mut prev_d = dist(prev);

    for &cur in src {
        let cur_d = dist(cur);
        let prev_in = prev_d >= 0.0;
        let cur_in = cur_d >= 0.0;

        if prev_in != cur_in && out < dst.len() {
            let denom = prev_d - cur_d;
            let t = if denom.abs() > 1e-7 { (prev_d / denom).clamp(0.0, 1.0) } else { 0.0 };
            dst[out] = lerp_vert(prev, cur, t);
            out += 1;
        }
        if cur_in && out < dst.len() {
            dst[out] = cur;
            out += 1;
        }
        prev = cur;
        prev_d = cur_d;
    }
    out
}

#[inline(always)]
fn lerp_vert(a: ClipVert, b: ClipVert, t: f32) -> ClipVert {
    ClipVert {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
        z: a.z + (b.z - a.z) * t,
        w: a.w + (b.w - a.w) * t,
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
        s: a.s + (b.s - a.s) * t,
        t: a.t + (b.t - a.t) * t,
    }
}

#[inline(always)]
fn to_fixed_16_16(v: f32) -> i32 {
    (v * 65536.0) as i32
}

#[inline(always)]
fn pack_2x16_16(hi: f32, lo: f32) -> u64 {
    (u64::from(to_fixed_16_16(hi) as u32) << 32) | u64::from(to_fixed_16_16(lo) as u32)
}

#[inline(always)]
fn pack_3ch(dst: &mut [u64], base: [f32; 3], dx: [f32; 3], de: [f32; 3], dy: [f32; 3]) {
    let split = |v: [f32; 3]| -> (u64, u64) {
        let f0 = to_fixed_16_16(v[0]) as u32;
        let f1 = to_fixed_16_16(v[1]) as u32;
        let f2 = to_fixed_16_16(v[2]) as u32;
        let int_w =
            (u64::from(f0 >> 16) << 48) | (u64::from(f1 >> 16) << 32) | (u64::from(f2 >> 16) << 16);
        let frac_w = (u64::from(f0 & 0xFFFF) << 48)
            | (u64::from(f1 & 0xFFFF) << 32)
            | (u64::from(f2 & 0xFFFF) << 16);
        (int_w, frac_w)
    };
    let (b_i, b_f) = split(base);
    let (x_i, x_f) = split(dx);
    let (e_i, e_f) = split(de);
    let (y_i, y_f) = split(dy);
    dst[0] = b_i;
    dst[1] = x_i;
    dst[2] = b_f;
    dst[3] = x_f;
    dst[4] = e_i;
    dst[5] = y_i;
    dst[6] = e_f;
    dst[7] = y_f;
}

#[inline(always)]
fn pack_4ch(dst: &mut [u64], base: [f32; 4], dx: [f32; 4], de: [f32; 4], dy: [f32; 4]) {
    let split = |v: [f32; 4]| -> (u64, u64) {
        let f0 = to_fixed_16_16(v[0]) as u32;
        let f1 = to_fixed_16_16(v[1]) as u32;
        let f2 = to_fixed_16_16(v[2]) as u32;
        let f3 = to_fixed_16_16(v[3]) as u32;
        let int_w = (u64::from(f0 >> 16) << 48)
            | (u64::from(f1 >> 16) << 32)
            | (u64::from(f2 >> 16) << 16)
            | u64::from(f3 >> 16);
        let frac_w = (u64::from(f0 & 0xFFFF) << 48)
            | (u64::from(f1 & 0xFFFF) << 32)
            | (u64::from(f2 & 0xFFFF) << 16)
            | u64::from(f3 & 0xFFFF);
        (int_w, frac_w)
    };
    let (b_i, b_f) = split(base);
    let (x_i, x_f) = split(dx);
    let (e_i, e_f) = split(de);
    let (y_i, y_f) = split(dy);
    dst[0] = b_i;
    dst[1] = x_i;
    dst[2] = b_f;
    dst[3] = x_f;
    dst[4] = e_i;
    dst[5] = y_i;
    dst[6] = e_f;
    dst[7] = y_f;
}

/// Executes a display list with the graphics microcode `kind`. Returns `false` when the exact RSP
/// has to run the task.
pub fn run<B: HleBus>(
    state: &mut GfxState,
    kind: UcodeKind,
    task: &OsTask,
    bus: &mut B,
    counts: &mut HleCounts,
) -> bool {
    Variant::of(kind).is_some_and(|variant| state.run_dl(task, variant, bus, counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockBus {
        rdram: Vec<u8>,
        rdp_cmds: Vec<Vec<u64>>,
        full_syncs: usize,
    }

    impl MockBus {
        fn new() -> Self {
            Self { rdram: vec![0u8; 0x10000], rdp_cmds: Vec::new(), full_syncs: 0 }
        }
        fn write_u64(&mut self, addr: u32, v: u64) {
            let a = addr as usize;
            self.rdram[a..a + 8].copy_from_slice(&v.to_be_bytes());
        }
        fn write_bytes(&mut self, addr: u32, src: &[u8]) {
            let a = addr as usize;
            self.rdram[a..a + src.len()].copy_from_slice(src);
        }
    }

    impl HleBus for MockBus {
        fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
            let a = (addr & 0x00FF_FFFF) as usize;
            dst.copy_from_slice(&self.rdram[a..a + dst.len()]);
        }
        fn rdram_write(&mut self, addr: u32, src: &[u8]) {
            let a = (addr & 0x00FF_FFFF) as usize;
            self.rdram[a..a + src.len()].copy_from_slice(src);
        }
        fn emit_rdp(&mut self, words: &[u64]) {
            self.rdp_cmds.push(words.to_vec());
        }
        fn rdp_full_sync(&mut self) {
            self.full_syncs += 1;
        }
    }

    #[test]
    fn transform_light_dir_matches_rsp_under_non_uniform_scale() {
        // Rotation around Y by ~12 deg combined with a 3x Z-scale (same structure as MK64 logo).
        let mv = Mat4([
            [0.97813416, 0.0, 0.207901, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [-0.623703, 0.0, 2.9344025, 0.0],
            [0.0, 0.0, -2500.0, 1.0],
        ]);
        let lx = mv.transform_light_dir([0.0, 1.0, 0.0]);
        let ly = mv.transform_light_dir([1.0, 0.0, 0.0]);
        assert!((lx[0]).abs() < 1e-5 && (lx[1] - 1.0).abs() < 1e-5 && (lx[2]).abs() < 1e-5);
        // Column 0 is [0.97813416, 0, -0.623703] with norm ~1.160065 -> [+0.8432, 0, -0.5376].
        assert!((ly[0] - 0.84317).abs() < 1e-3, "ly={ly:?}");
        assert!(ly[1].abs() < 1e-5, "ly={ly:?}");
        assert!((ly[2] + 0.53764).abs() < 1e-3, "ly={ly:?}");
    }

    #[test]
    fn f3dex_default_lookat_and_texgen_scale() {
        let mut bus = MockBus::new();
        // Put 3 vertices at 0x2000 with normals (0, 0, 120), (0, -119, 0), (120, 0, 0).
        let verts: [([i16; 3], [i8; 3]); 3] =
            [([0, 0, 0], [0, 0, 120]), ([10, 0, 0], [0, -119, 0]), ([0, 10, 0], [120, 0, 0])];
        for (i, (pos, norm)) in verts.iter().enumerate() {
            let mut v = [0u8; 16];
            v[0..2].copy_from_slice(&pos[0].to_be_bytes());
            v[2..4].copy_from_slice(&pos[1].to_be_bytes());
            v[4..6].copy_from_slice(&pos[2].to_be_bytes());
            v[12] = norm[0] as u8;
            v[13] = norm[1] as u8;
            v[14] = norm[2] as u8;
            v[15] = 0xFF;
            bus.write_bytes(0x2000 + (i as u32) * 16, &v);
        }

        let mut st = GfxState::default();
        st.reset_task(Gbi::F3dex, DlOpts::default());
        st.geometry_mode = F3D_LIGHTING | F3D_TEXTURE_GEN;
        st.tex_scale_s = (0x07C0 as f32) / 65536.0; // 31 / 1024 -> 31.0 texels at u = 1.0
        st.tex_scale_t = (0x07C0 as f32) / 65536.0;
        st.cmd_vtx(0, 3, 0x2000, &mut bus);

        // Default GBI 0/1 ambient light is (255, 0, 0).
        assert_eq!(st.vtx[0].r, 255.0);
        assert_eq!(st.vtx[0].g, 0.0);
        assert_eq!(st.vtx[0].b, 0.0);
        // Default GBI 0/1 lookat_x = (0, 1, 0), lookat_y = (1, 0, 0) with * 1024.0 scale.
        // v0 normal=(0,0,120) -> tx=0, ty=0 -> (15.5, 15.5)
        assert!((st.vtx[0].s - 15.5).abs() < 1e-3);
        assert!((st.vtx[0].t - 15.5).abs() < 1e-3);
        // v1 normal=(0,-119,0) -> tx=-119/128, ty=0 -> s ≈ 1.09, t = 15.5
        assert!((st.vtx[1].s - ((1.0 - 119.0 / 128.0) * 0.5 * 31.0)).abs() < 1e-3);
        assert!((st.vtx[1].t - 15.5).abs() < 1e-3);
        // v2 normal=(120,0,0) -> tx=0, ty=+120/128 -> s = 15.5, t ≈ 30.03
        assert!((st.vtx[2].s - 15.5).abs() < 1e-3);
        assert!((st.vtx[2].t - ((1.0 + 120.0 / 128.0) * 0.5 * 31.0)).abs() < 1e-3);
    }

    #[test]
    fn texgen_linear_increases_monotonically_with_dot_product() {
        let mut bus = MockBus::new();
        let verts: [[i8; 3]; 3] = [[-128, 0, 0], [0, 0, 127], [127, 0, 0]];
        for (i, norm) in verts.iter().enumerate() {
            let mut v = [0u8; 16];
            v[12] = norm[0] as u8;
            v[13] = norm[1] as u8;
            v[14] = norm[2] as u8;
            v[15] = 0xFF;
            bus.write_bytes(0x3000 + (i as u32) * 16, &v);
        }

        let mut st = GfxState::default();
        st.reset_task(Gbi::F3dex2, DlOpts::default());
        st.geometry_mode = F3D_LIGHTING | F3D_TEXTURE_GEN | F3D_TEXTURE_GEN_LINEAR;
        st.tex_scale_s = (0x0800 as f32) / 65536.0; // 32.0 texels at u = 1.0
        st.tex_scale_t = (0x0800 as f32) / 65536.0;
        st.cmd_vtx(0, 3, 0x3000, &mut bus);

        assert!(st.vtx[0].s.abs() < 1e-3, "s(-1) should be 0, got {}", st.vtx[0].s);
        assert!((st.vtx[1].s - 16.0).abs() < 1e-3, "s(0) should be 16, got {}", st.vtx[1].s);
        assert!(st.vtx[2].s > 29.0 && st.vtx[2].s <= 32.0, "s(+127/128) got {}", st.vtx[2].s);
        // Sanity check that `run` executes an empty DL cleanly via `MockBus`.
        bus.write_u64(0x1000, 0xDF00_0000_0000_0000);
        let task = OsTask {
            task_type: 1,
            flags: 0,
            ucode_boot: 0,
            ucode_boot_size: 0,
            ucode: 0,
            ucode_size: 0,
            ucode_data: 0,
            ucode_data_size: 0,
            dram_stack: 0,
            dram_stack_size: 0,
            output_buff: 0,
            output_buff_size: 0,
            data_ptr: 0x1000,
            data_size: 8,
            yield_data_ptr: 0,
            yield_data_size: 0,
        };
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dex2, &task, &mut bus, &mut counts));
    }

    #[test]
    fn fog_behind_camera_clamps_to_near_plane_instead_of_max_fog() {
        let mut bus = MockBus::new();
        // Vertex at (0, 0, +100) behind camera and at (0, 0, 0) on the eye plane.
        let verts: [[i16; 3]; 3] = [[0, 0, 100], [0, 0, 0], [0, 0, -500]];
        for (i, pos) in verts.iter().enumerate() {
            let mut v = [0u8; 16];
            v[0..2].copy_from_slice(&pos[0].to_be_bytes());
            v[2..4].copy_from_slice(&pos[1].to_be_bytes());
            v[4..6].copy_from_slice(&pos[2].to_be_bytes());
            v[12..16].copy_from_slice(&[255, 255, 255, 255]);
            bus.write_bytes(0x4000 + (i as u32) * 16, &v);
        }

        // Standard N64 perspective projection (near=100, far=20000): w = -z_eye,
        // z_clip = -((f+n)/(f-n))*z_eye - 2*f*n/(f-n).
        let n = 100.0f32;
        let f = 20000.0f32;
        let mut st = GfxState::default();
        st.reset_task(Gbi::Fast3D, DlOpts::default());
        st.mvp = Mat4([
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, -(f + n) / (f - n), -1.0],
            [0.0, 0.0, -(2.0 * f * n) / (f - n), 0.0],
        ]);
        st.mvp_dirty = false;
        st.geometry_mode = F3D_FOG | F3D_SHADE;
        // Standard fog range [980, 1000]: fog_mul = 6400, fog_off = -6144.
        st.fog_mul = 6400.0;
        st.fog_off = -6144.0;
        st.cmd_vtx(0, 3, 0x4000, &mut bus);

        // Behind camera (w = -100, z < 0) and on the eye plane (w = 0): must get near fog (0),
        // never far-plane max fog (255) from dividing negative z by negative w.
        assert!(st.vtx[0].w < 0.0);
        assert_eq!(st.vtx[0].a, 0.0, "behind-camera vertex got fog alpha {}", st.vtx[0].a);
        assert_eq!(st.vtx[1].w, 0.0);
        assert_eq!(st.vtx[1].a, 0.0, "eye-plane vertex got fog alpha {}", st.vtx[1].a);
        assert!(st.vtx[2].w > 0.0);
        assert_eq!(st.vtx[2].a, 0.0, "near in-front vertex got fog alpha {}", st.vtx[2].a);
    }

    #[test]
    fn goldeneye_tri4_emits_non_degenerate_triangles() {
        let mut bus = MockBus::new();
        // 4 CCW vertices forming a quad: (0,1,2) and (0,2,3).
        let verts: [[i16; 3]; 4] = [[-1, -1, 0], [1, -1, 0], [1, 1, 0], [-1, 1, 0]];
        for (i, pos) in verts.iter().enumerate() {
            let mut v = [0u8; 16];
            v[0..2].copy_from_slice(&pos[0].to_be_bytes());
            v[2..4].copy_from_slice(&pos[1].to_be_bytes());
            v[4..6].copy_from_slice(&pos[2].to_be_bytes());
            v[12..16].copy_from_slice(&[255, 255, 255, 255]);
            bus.write_bytes(0x2000 + (i as u32) * 16, &v);
        }
        // G_VTX (v0=0, n=4) at 0x2000, G_TRI4 ((0,1,2) and (0,2,3), plus 2 degenerate (0,0,0)), G_ENDDL.
        bus.write_u64(0x1000, 0x0430_0040_0000_2000);
        bus.write_u64(0x1008, 0xB100_0032_0000_2010);
        bus.write_u64(0x1010, 0xB800_0000_0000_0000);
        let task = OsTask { task_type: 1, data_ptr: 0x1000, data_size: 24, ..OsTask::default() };
        let mut st = GfxState::default();
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dGoldenEye, &task, &mut bus, &mut counts));
        assert_eq!(bus.rdp_cmds.len(), 2, "G_TRI4 should emit 2 non-degenerate triangles");
    }

    #[test]
    fn f3dex_rej_ignores_cull_front_and_clip_ratio_defaults_match_gbi() {
        let mut bus = MockBus::new();
        // Front-facing CCW triangle extending to +/-1.5 in NDC (outside 1.0w, inside 2.0w).
        let verts: [[i16; 3]; 3] = [[-1, -1, 0], [1, -1, 0], [0, 1, 0]];
        for (i, pos) in verts.iter().enumerate() {
            let mut v = [0u8; 16];
            v[0..2].copy_from_slice(&(pos[0] * 15).to_be_bytes());
            v[2..4].copy_from_slice(&(pos[1] * 15).to_be_bytes());
            v[4..6].copy_from_slice(&pos[2].to_be_bytes());
            v[12..16].copy_from_slice(&[255, 255, 255, 255]);
            bus.write_bytes(0x2000 + (i as u32) * 16, &v);
        }
        let mut st = GfxState::default();
        st.reset_task(Gbi::F3dex, DlOpts::default());
        assert_eq!(st.clip_ratio, 1.0, "GBI 0/1 must default clip_ratio to FRUSTRATIO_1");
        st.reset_task(Gbi::F3dex2, DlOpts::default());
        assert_eq!(st.clip_ratio, 2.0, "F3DEX2 must default clip_ratio to FRUSTRATIO_2");

        st.reset_task(Gbi::F3dex, DlOpts::default());
        st.clip_ratio = 2.0;
        st.mvp = Mat4([
            [0.1, 0.0, 0.0, 0.0],
            [0.0, 0.1, 0.0, 0.0],
            [0.0, 0.0, 0.1, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]);
        st.mvp_dirty = false;
        st.geometry_mode = F3D_CULL_FRONT | F3D_CULL_BACK;
        st.cmd_vtx(0, 3, 0x2000, &mut bus);
        // With `ignore_cull_front = true` (F3DLX.Rej), front-facing triangle is NOT culled and NOT split.
        st.draw_tri(
            [0, 1, 2],
            0,
            Gbi::F3dex,
            DlOpts { no_near_clip: true, reject_mode: true, no_subpixel: true },
        );
        assert_eq!(st.pending_lens.len(), 1);
    }

    #[test]
    fn gbi1_force_matrix_loads_premultiplied_mvp_from_four_movemem_chunks() {
        let mut bus = MockBus::new();
        // Build a 64-byte N64 fixed-point matrix translating X by +0.5 (16.16: int=0, frac=0x8000).
        let mut mtx = [0u8; 64];
        // Diagonal 1.0 in integer half (rows 0..3, cols 0..3).
        for i in 0..4 {
            let off = (i * 4 + i) * 2;
            mtx[off..off + 2].copy_from_slice(&1u16.to_be_bytes());
        }
        // Translation X = +0.5 at row 3, col 0 (frac half offset = 32 + 24 = 56).
        mtx[56..58].copy_from_slice(&0x8000u16.to_be_bytes());
        bus.write_bytes(0x3000, &mtx);

        // Vertex at origin (0, 0, 0).
        let mut v = [0u8; 16];
        v[12..16].copy_from_slice(&[255, 255, 255, 255]);
        bus.write_bytes(0x2000, &v);

        // G_MOVEMEM 0x9E, 0x98, 0x9A, 0x9C + G_MOVEWORD G_MW_FORCEMTX (0x0C) + G_VTX(v0=0, n=1) + G_ENDDL.
        bus.write_u64(0x1000, 0x039E_0010_0000_3000);
        bus.write_u64(0x1008, 0x0398_0010_0000_3010);
        bus.write_u64(0x1010, 0x039A_0010_0000_3020);
        bus.write_u64(0x1018, 0x039C_0010_0000_3030);
        bus.write_u64(0x1020, 0xBC00_000C_0000_0000);
        bus.write_u64(0x1028, 0x0400_0400_0000_2000);
        bus.write_u64(0x1030, 0xB800_0000_0000_0000);

        let task = OsTask { task_type: 1, data_ptr: 0x1000, data_size: 56, ..OsTask::default() };
        let mut st = GfxState::default();
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dex, &task, &mut bus, &mut counts));
        assert!(
            (st.vtx[0].x - 0.5).abs() < 1e-4,
            "expected forced-matrix X=0.5, got {}",
            st.vtx[0].x
        );
    }

    #[test]
    fn sliver_triangle_uses_quantized_plane_gradients_without_blowup() {
        let mut st = GfxState::default();
        st.reset_task(Gbi::F3dex2, DlOpts::default());
        st.geometry_mode = F3D_SHADE;
        // Nearly collinear in float (unquantized area ~ 0.004) but quantizes to distinct 13.2 coords
        // (10.0, 10.0), (10.25, 11.0), (10.25, 12.0) with quantized area = 0.25.
        let v0 = ScreenVert {
            x: 10.24,
            y: 10.0,
            z: 100.0,
            inv_w: 1.0,
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        let v1 = ScreenVert {
            x: 10.25,
            y: 11.0,
            z: 100.0,
            inv_w: 1.0,
            r: 100.0,
            g: 100.0,
            b: 100.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        let v2 = ScreenVert {
            x: 10.262,
            y: 12.0,
            z: 100.0,
            inv_w: 1.0,
            r: 200.0,
            g: 200.0,
            b: 200.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.emit_screen_tri([v0, v1, v2], false, false, false);
        assert_eq!(st.pending_lens.len(), 1);
        // Unpack drdx (word 5 int + word 7 frac, upper 16 bits = R channel).
        let int_r = ((st.pending_words[5] >> 48) & 0xFFFF) as u32;
        let frac_r = ((st.pending_words[7] >> 48) & 0xFFFF) as u32;
        let drdx = (((int_r << 16) | frac_r) as i32 as f32) / 65536.0;
        assert!(drdx.abs() < 500.0, "sliver drdx exploded to {drdx}");
    }

    #[test]
    fn f3dex2_texrect_respects_preloaded_rdphalf1_and_does_not_eat_following_dl() {
        let mut bus = MockBus::new();
        // Pre-load G_RDPHALF_1 = 0x0000_0000, emit G_TEXRECT followed by only G_RDPHALF_2,
        // then G_SETPRIMCOLOR (0xFA), then G_ENDDL (0xDF).
        bus.write_u64(0x1000, 0xE100_0000_0000_0000);
        bus.write_u64(0x1008, 0xE428_C078_0024_C048);
        bus.write_u64(0x1010, 0xF100_0000_0400_0400);
        bus.write_u64(0x1018, 0xFA00_0000_FFFF_FFFF);
        bus.write_u64(0x1020, 0xDF00_0000_0000_0000);
        let task = OsTask { task_type: 1, data_ptr: 0x1000, data_size: 40, ..OsTask::default() };
        let mut st = GfxState::default();
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dex2, &task, &mut bus, &mut counts));
        assert_eq!(bus.rdp_cmds.len(), 2);
        assert_eq!(bus.rdp_cmds[0], vec![0xE428_C078_0024_C048, 0x0000_0000_0400_0400]);
        assert_eq!(bus.rdp_cmds[1], vec![0xFA00_0000_FFFF_FFFF]);

        // GBI 1 (F3DEX/F3DLX) must also respect pre-loaded `0xB4` (`G_RDPHALF_1`) followed by
        // `0xE4` + `0xB3` (`G_RDPHALF_2`) without eating the subsequent command (All-Star Baseball 99).
        let mut bus1 = MockBus::new();
        bus1.write_u64(0x1000, 0xB400_0000_0000_0000);
        bus1.write_u64(0x1008, 0xE487_410C_0083_4100);
        bus1.write_u64(0x1010, 0xB300_0000_0400_0400);
        bus1.write_u64(0x1018, 0xFA00_0000_1234_5678);
        bus1.write_u64(0x1020, 0xB800_0000_0000_0000);
        assert!(run(&mut st, UcodeKind::GfxF3dlxNoN, &task, &mut bus1, &mut counts));
        assert_eq!(bus1.rdp_cmds.len(), 2);
        assert_eq!(bus1.rdp_cmds[0], vec![0xE487_410C_0083_4100, 0x0000_0000_0400_0400]);
        assert_eq!(bus1.rdp_cmds[1], vec![0xFA00_0000_1234_5678]);

        // Early F3DEX 0.95 (Mario Kart 64) emits `0xE4` followed by `0xB3` + `0xB200_0000`
        // (`G_RDPHALF_CONT`) for S/T and dsdx/dtdy, which must be paired cleanly.
        let mut bus_mk64 = MockBus::new();
        bus_mk64.write_u64(0x1000, 0xE450_0008_0000_0000);
        bus_mk64.write_u64(0x1008, 0xB300_0000_0000_0000);
        bus_mk64.write_u64(0x1010, 0xB200_0000_0400_0400);
        bus_mk64.write_u64(0x1018, 0xFA00_0000_CAFE_BABE);
        bus_mk64.write_u64(0x1020, 0xB800_0000_0000_0000);
        assert!(run(&mut st, UcodeKind::GfxF3dex, &task, &mut bus_mk64, &mut counts));
        assert_eq!(bus_mk64.rdp_cmds.len(), 2);
        assert_eq!(bus_mk64.rdp_cmds[0], vec![0xE450_0008_0000_0000, 0x0000_0000_0400_0400]);
        assert_eq!(bus_mk64.rdp_cmds[1], vec![0xFA00_0000_CAFE_BABE]);
    }

    #[test]
    fn a_volume_on_a_plane_is_culled_and_non_leaves_the_near_plane_out() {
        // The identity matrix leaves w at 1. Positions, and whether the list is culled.
        for (at, kind, culled) in [
            ([1i16, 0, 0], UcodeKind::GfxF3dex2, true),
            ([0, -1, 0], UcodeKind::GfxF3dex2, true),
            ([0, 0, 0], UcodeKind::GfxF3dex2, false),
            ([0, 0, -2], UcodeKind::GfxF3dex2, true),
            ([0, 0, -2], UcodeKind::GfxF3dex2NoN, false),
            ([0, 0, 1], UcodeKind::GfxF3dex2NoN, true),
        ] {
            let mut bus = MockBus::new();
            for (i, half) in at.iter().enumerate() {
                for vertex in [0x2000, 0x2010] {
                    bus.write_bytes(vertex + i as u32 * 2, &half.to_be_bytes());
                }
            }
            bus.write_u64(0x1000, 0x0100_2004_0000_2000);
            bus.write_u64(0x1008, 0x0300_0000_0000_0002);
            bus.write_u64(0x1010, 0xFA00_0000_DEAD_BEEF);
            bus.write_u64(0x1018, 0xDF00_0000_0000_0000);
            let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            assert!(run(&mut st, kind, &task, &mut bus, &mut counts));
            assert_eq!(bus.rdp_cmds.is_empty(), culled, "{at:?} {kind:?}");
        }
    }

    #[test]
    fn a_volume_behind_the_eye_is_culled_without_near_clipping() {
        let behind = |w: f32| {
            let mut st = GfxState::default();
            // Corners to the left and to the right, so that no side has them all.
            for (vertex, x) in st.vtx.iter_mut().zip([-83.0, 83.0]) {
                *vertex = ClipVert { x, y: 0.0, z: -84.0, w, ..ClipVert::default() };
            }
            st.cull_dl(0, 1, true)
        };
        assert!(behind(-64.0));
        assert!(!behind(64.0));
    }

    #[test]
    fn a_word_of_the_combined_matrix_counts_only_once_that_matrix_is_made() {
        const MODEL: u64 = 0xDA38_0003_0000_2000;
        const WORD: u64 = 0xDB00_0000_0003_0000; // m00 = 3, m01 = 0
        const FRACTION: u64 = 0xDB00_0020_8000_0000;
        const MAKE: u64 = 0xD500_0001_0000_0000;
        const VERTEX: u64 = 0x0100_1002_0000_2100;
        let x = |kind, list: &[u64]| {
            let mut bus = MockBus::new();
            for i in 0..4 {
                bus.write_bytes(0x2000 + i * 10, &1u16.to_be_bytes());
            }
            bus.write_bytes(0x2100, &10i16.to_be_bytes());
            for (i, word) in list.iter().chain(&[0xDF00_0000_0000_0000]).enumerate() {
                bus.write_u64(0x1000 + i as u32 * 8, *word);
            }
            let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            run(&mut st, kind, &task, &mut bus, &mut counts).then_some(st.vtx[0].x)
        };
        let (hal, plain) = (UcodeKind::GfxF3dex2V204H, UcodeKind::GfxF3dex2);
        assert_eq!(x(hal, &[MODEL, WORD, VERTEX]), Some(10.0));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, VERTEX]), Some(30.0));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, FRACTION, VERTEX]), Some(35.0));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, MAKE, VERTEX]), Some(10.0));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, MODEL, VERTEX]), Some(10.0));
        assert_eq!(x(plain, &[MODEL, VERTEX, WORD, VERTEX]), Some(30.0));
        assert_eq!(x(plain, &[MODEL, MAKE, VERTEX]), None);
    }

    #[test]
    fn a_table_gives_the_alpha_of_a_lit_vertex_in_f3dflx_rej() {
        let alpha = |loads_table: bool| {
            let mut bus = MockBus::new();
            for i in 0..4 {
                bus.write_bytes(0x2000 + i * 10, &1u16.to_be_bytes());
            }
            bus.write_bytes(0x2100 + 12, &[100, 0, 0, 255]); // normal and alpha
            bus.write_bytes(0x2200 + 8, &0x4000i16.to_be_bytes()); // the vector, along x
            bus.write_bytes(0x3000 + 128 + 99, &[77]);
            for (i, word) in [
                0xDA38_0003_0000_2000u64,
                0xDC08_030A_0000_2200,
                0xD900_0000_0006_0000, // lighting and G_TEXTURE_GEN
                if loads_table { 0xD622_C0FF_0000_3000 } else { 0 },
                0x0100_1002_0000_2100,
                0xDF00_0000_0000_0000,
            ]
            .into_iter()
            .enumerate()
            {
                bus.write_u64(0x1000 + i as u32 * 8, word);
            }
            let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            run(&mut st, UcodeKind::GfxF3dflx2Rej, &task, &mut bus, &mut counts)
                .then_some(st.vtx[0].a)
        };
        assert_eq!(alpha(true), Some(77.0));
        assert_eq!(alpha(false), None);
    }

    #[test]
    fn a_task_starts_without_dither() {
        // Each list changes one bit of the low half, which shows the high half.
        for (kind, change, end) in [
            (UcodeKind::GfxFast3D, 0xB900_0002_0000_0001u64, 0xB800_0000_0000_0000u64),
            (UcodeKind::GfxF3dex, 0xB900_0002_0000_0001, 0xB800_0000_0000_0000),
            (UcodeKind::GfxF3dex2, 0xE200_1E01_0000_0001, 0xDF00_0000_0000_0000),
        ] {
            let mut bus = MockBus::new();
            bus.write_u64(0x1000, change);
            bus.write_u64(0x1008, end);
            let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            assert!(run(&mut st, kind, &task, &mut bus, &mut counts));
            assert_eq!(bus.rdp_cmds, [[0xEF08_0CFF_0000_0001]], "{kind:?}");
        }
    }

    #[test]
    fn gbi_2_draws_a_texture_rectangle_with_each_second_half_and_not_without() {
        let mut bus = MockBus::new();
        for (i, word) in [
            0xE41E_81E8_000E_80E8u64,
            0xFA00_0000_1122_3344, // nothing is drawn yet
            0xF100_0000_0100_0200,
            0xF100_0000_0500_0600,
            0xE41E_81E8_000E_80E8, // never drawn
            0xDF00_0000_0000_0000,
        ]
        .into_iter()
        .enumerate()
        {
            bus.write_u64(0x1000 + i as u32 * 8, word);
        }
        let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
        let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
        assert!(run(&mut st, UcodeKind::GfxF3dex2, &task, &mut bus, &mut counts));
        assert_eq!(
            bus.rdp_cmds,
            [
                vec![0xFA00_0000_1122_3344],
                vec![0xE41E_81E8_000E_80E8, 0x0100_0200],
                vec![0xE41E_81E8_000E_80E8, 0x0500_0600],
            ]
        );
    }

    /// Draws a triangle after `G_LOAD_UCODE` to a microcode with this banner, with S2DEX between.
    fn after_load(banner: &str) -> (bool, MockBus) {
        let mut bus = MockBus::new();
        bus.write_bytes(0x4000, banner.as_bytes());
        bus.write_bytes(0x5000, b"RSP Gfx ucode S2DEX       fifo 2.08  ");
        // An object of S2DEX: 16 by 16 texels.
        for (i, half) in [40u16, 1024, 512, 0, 40, 1024, 512, 0, 4, 0, 2, 0].iter().enumerate() {
            bus.write_bytes(0x3000 + i as u32 * 2, &half.to_be_bytes());
        }
        let list: [u64; 9] = [
            0xED00_0000_0050_03C0, // the scissor stays for S2DEX
            0xE300_0A01_0010_0000, // other modes stay
            0xD900_0000_0000_0005, // the geometry mode does not
            0xE100_0000_0000_5000,
            0xDD00_07FF_0000_6000,
            0x0100_0017_0000_3000,
            0xE100_0000_0000_4000,
            0xDD00_07FF_0000_7000,
            0xDF00_0000_0000_0000,
        ];
        for (i, word) in list.into_iter().enumerate() {
            bus.write_u64(0x1000 + i as u32 * 8, word);
        }
        let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
        let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
        let handled = run(&mut st, UcodeKind::GfxF3dex2, &task, &mut bus, &mut counts);
        if handled {
            assert_eq!(st.geometry_mode, 0);
            assert_eq!(st.other_mode_h & 0x0030_0000, 0x0010_0000);
        }
        (handled, bus)
    }

    #[test]
    fn a_list_goes_on_with_the_microcodes_that_it_loads() {
        let (handled, bus) = after_load("RSP Gfx ucode F3DEX       fifo 2.08  ");
        assert!(handled);
        assert!(bus.rdp_cmds.iter().any(|c| c[0] >> 56 & 63 == 0x24), "S2DEX's rectangle");
    }

    #[test]
    fn a_list_that_loads_an_unknown_microcode_is_left_to_the_exact_rsp_as_a_whole() {
        let (handled, bus) = after_load("RSP Gfx ucode F3DEXBG     fifo 2.08  ");
        assert!(!handled);
        assert!(bus.rdp_cmds.is_empty());
    }

    #[test]
    fn a_list_for_lines_is_taken_unless_it_draws() {
        for (command, handled) in [(0xFA00_0000_1234_5678, true), (0x0800_0200_0000_0000, false)] {
            let mut bus = MockBus::new();
            bus.write_u64(0x1000, command);
            bus.write_u64(0x1008, 0xDF00_0000_0000_0000);
            let task = OsTask { task_type: 1, data_ptr: 0x1000, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            assert_eq!(run(&mut st, UcodeKind::GfxL3dex2, &task, &mut bus, &mut counts), handled);
        }
    }

    #[test]
    fn culldl_skips_offscreen_sub_display_list() {
        let mut bus = MockBus::new();
        // Put 2 vertices at x=+500 (outside +w when w=1) at 0x2000.
        for i in 0..2 {
            let mut v = [0u8; 16];
            v[0..2].copy_from_slice(&500i16.to_be_bytes());
            bus.write_bytes(0x2000 + (i as u32) * 16, &v);
        }
        // Main DL at 0x1000: call sub-DL at 0x1100, then emit SetEnvColor (0xFB), then G_ENDDL.
        bus.write_u64(0x1000, 0xDE00_0000_0000_1100);
        bus.write_u64(0x1008, 0xFB00_0000_1122_3344);
        bus.write_u64(0x1010, 0xDF00_0000_0000_0000);
        // Sub-DL at 0x1100: load 2 verts, G_CULLDL(0, 1), then SetPrimColor (0xFA) which must be skipped!
        bus.write_u64(0x1100, 0x0100_2004_0000_2000);
        bus.write_u64(0x1108, 0x0300_0000_0000_0002);
        bus.write_u64(0x1110, 0xFA00_0000_DEAD_BEEF);
        bus.write_u64(0x1118, 0xDF00_0000_0000_0000);
        let task = OsTask { task_type: 1, data_ptr: 0x1000, data_size: 24, ..OsTask::default() };
        let mut st = GfxState::default();
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dex2, &task, &mut bus, &mut counts));
        assert_eq!(bus.rdp_cmds, vec![vec![0xFB00_0000_1122_3344]]);
    }

    #[test]
    fn f3dlx_truncates_y_to_integer_scanlines_and_rej_uses_guard_band_box() {
        let mut st = GfxState::default();
        st.reset_task(
            Gbi::F3dex,
            DlOpts { no_near_clip: true, reject_mode: false, no_subpixel: true },
        );
        // Sub-scanline triangle (y in 10.25..10.75): dropped by F3DLX integer-Y truncation.
        let sub = [
            ScreenVert {
                x: 10.0,
                y: 10.25,
                z: 100.0,
                inv_w: 1.0,
                r: 255.0,
                g: 255.0,
                b: 255.0,
                a: 255.0,
                s: 0.0,
                t: 0.0,
            },
            ScreenVert {
                x: 20.0,
                y: 10.50,
                z: 100.0,
                inv_w: 1.0,
                r: 255.0,
                g: 255.0,
                b: 255.0,
                a: 255.0,
                s: 0.0,
                t: 0.0,
            },
            ScreenVert {
                x: 15.0,
                y: 10.75,
                z: 100.0,
                inv_w: 1.0,
                r: 255.0,
                g: 255.0,
                b: 255.0,
                a: 255.0,
                s: 0.0,
                t: 0.0,
            },
        ];
        st.emit_screen_tri(sub, false, false, true);
        assert_eq!(st.pending_lens.len(), 0, "F3DLX must drop sub-scanline triangles");

        // `.Rej` mode keeps an off-screen triangle whose vertices all lie inside [-2w, +2w]
        // (e.g. y in [1.2w, 1.8w]) and rejects one with a vertex outside [-2w, +2w].
        let rej_opts = DlOpts { no_near_clip: true, reject_mode: true, no_subpixel: true };
        st.reset_task(Gbi::F3dex, rej_opts);
        assert_eq!(st.clip_ratio, 2.0);
        st.vtx[0] = ClipVert {
            x: -0.5,
            y: 1.2,
            z: 0.0,
            w: 1.0,
            r: 255.0,
            g: 255.0,
            b: 255.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.vtx[1] = ClipVert {
            x: 0.5,
            y: 1.2,
            z: 0.0,
            w: 1.0,
            r: 255.0,
            g: 255.0,
            b: 255.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.vtx[2] = ClipVert {
            x: 0.0,
            y: 1.8,
            z: 0.0,
            w: 1.0,
            r: 255.0,
            g: 255.0,
            b: 255.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.draw_tri([0, 1, 2], 0, Gbi::F3dex, rej_opts);
        assert_eq!(st.pending_lens.len(), 1, ".Rej must keep triangles inside [-2w, +2w]");

        st.vtx[2].y = 2.5; // Outside 2.0w rejection box -> rejected cleanly.
        st.draw_tri([0, 1, 2], 0, Gbi::F3dex, rej_opts);
        assert_eq!(st.pending_lens.len(), 1, ".Rej must reject triangles outside [-2w, +2w]");
    }

    #[test]
    fn f3dex2_always_clips_even_when_bit_23_is_zero() {
        let mut st = GfxState::default();
        let opts = DlOpts::default();
        st.reset_task(Gbi::F3dex2, opts);
        // Simulate `gSPLoadGeometryMode(G_ZBUFFER | G_SHADE)` in F3DEX2 (bit 0x0080_0000 is 0).
        st.geometry_mode = F3D_ZBUFFER | F3D_SHADE;
        // Triangle crossing far Z (`z = 2.0 > w = 1.0`): clipping splits it into 2 triangles.
        st.vtx[0] = ClipVert {
            x: -0.5,
            y: -0.5,
            z: 0.0,
            w: 1.0,
            r: 255.0,
            g: 255.0,
            b: 255.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.vtx[1] = ClipVert {
            x: 0.5,
            y: -0.5,
            z: 0.0,
            w: 1.0,
            r: 255.0,
            g: 255.0,
            b: 255.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.vtx[2] = ClipVert {
            x: 0.0,
            y: 0.5,
            z: 2.0,
            w: 1.0,
            r: 255.0,
            g: 255.0,
            b: 255.0,
            a: 255.0,
            s: 0.0,
            t: 0.0,
        };
        st.draw_tri([0, 1, 2], 0, Gbi::F3dex2, opts);
        assert_eq!(
            st.pending_lens.len(),
            2,
            "F3DEX2 must still clip against far Z when geometry_mode bit 23 is cleared"
        );
    }
}
