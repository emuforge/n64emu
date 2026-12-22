//! **N64 Graphics Display List HLE (Fast3D / F3DEX / F3DEX2) feeding `RealRdp`.**
//!
//! Walks standard libultra GBI display lists in RDRAM, performs 3D matrix transformation,
//! lighting, fog, texture coordinate generation, 6-plane frustum clipping, and triangle setup
//! natively in Rust, then emits standard 64-bit RDP commands directly to `RealRdp`.

use crate::diddy::{self, Diddy};
use crate::gfx_setup::{
    Arith, Gbi2Rev, Mtx, TriStyle, Vertex, Viewport, cosine, crossing, dir_to_model, fine_cosine,
    modified_depth, texgen_linear, triangle, vector_to_model,
};
use crate::point_light::{Corner, LIGHT_SIZE, PointLights};
use crate::s2dex::{self, S2dex, Step};
use crate::sprite2d::Sprite2d;
use crate::{
    HleBus, HleCounts, OsTask, UcodeKind, identify_loaded_ucode, loaded_ucode_fingerprint,
};

// Common geometry mode bits (Fast3D / F3DEX).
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

/// Conker's microcode with normals: lights with positions count the normal too.
const CONKER_LIGHT_NORMALS: u32 = 0x0040_0000;

/// Vertices that a list can hold: F3DLP.Rej has the most.
const VERTICES: usize = 80;

/// High half of the other modes that a task starts with: perspective, bilinear filter and no
/// dither (watched on Fast3D and on F3DEX, F3DLX and S2DEX of both GBIs).
const OTHER_MODE_H: u32 = 0x0008_0CFF;

/// Where F3DFLX has its table of alphas in DMEM: F-Zero X loads it there.
const ALPHA_TABLE_AT: usize = 0x8B0;

/// Per-task microcode behavior flags (near clipping, `.Rej` rejection mode, subpixel Y).
#[derive(Clone, Copy, Debug, Default)]
struct DlOpts {
    no_near_clip: bool,
    reject_mode: bool,
    no_subpixel: bool,
    /// F3DEX 0.9x: `0xB4` is `G_PERSPNORMALIZE` and `0xB5` is a quadrangle.
    early: bool,
    /// F3DFLX: texture generation looks the alpha up in a table and leaves `s` and `t` alone.
    alpha_table: bool,
    /// Conker's microcodes: `0x10..=0x1F` are four triangles, and lights have positions.
    conker: bool,
    /// The one of the two that has normals.
    normal_table: bool,
    /// F3DEX 2.04H: `G_SPECIAL_1` makes the combined matrix.
    makes_matrix: bool,
    /// Perfect Dark's Fast3D: a vertex has 12 bytes, and its colour stands in a table.
    colour_table: bool,
    /// F3DLP: textures have no perspective.
    low_precision: bool,
    /// Diddy Kong Racing's microcode, which has `diddy.rs`.
    diddy: bool,
    /// Jet Force Gemini's, which is made from it.
    jet: bool,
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

/// A light as the game gives it.
#[derive(Clone, Copy, Debug, Default)]
struct Light {
    rgb: [u8; 3],
    dir: [i8; 3],
}

/// Persistent graphics HLE state across graphics tasks.
#[derive(Debug)]
pub struct GfxState {
    segments: [u32; 16],
    mv_stack: Vec<Mtx>,
    mv: Mtx,
    proj: Mtx,
    mvp: Mtx,
    mvp_dirty: bool,
    /// Staging buffer for GBI 0/1 `gSPForceMatrix` (`G_MV_MATRIX_1..4` = 0x9E/0x98/0x9A/0x9C).
    force_mtx_raw: [u8; 64],
    vtx: [Vertex; VERTICES],
    viewport: Viewport,
    /// A `.Rej` microcode, which marks the vertices outside its box as it loads them.
    rejects: bool,
    lights: [Light; 10], // 0..num_lights = directional, lights[num_lights] = ambient
    lookat_x: [i8; 3],
    lookat_y: [i8; 3],
    light_dirs_model: [[i32; 3]; 8],
    lookat_x_model: [i32; 3],
    /// Red and green of the vertical look-at vector: GBI 0 and 1 weigh `s` and `t` with them.
    lookat_y_rg: [u8; 2],
    /// F3DFLX: the vector in the place of the vertical look-at, and the table that the command `0xD6` loads.
    alpha_table: Option<Box<[u8; 256]>>,
    /// The lights of Conker's microcodes.
    point_lights: Option<Box<PointLights>>,
    /// Perfect Dark's colours or normals, which `0x07` loads.
    colour_table: Option<Box<[u8; 256]>>,
    diddy: Option<Box<Diddy>>,
    alpha_vector: [i16; 3],
    alpha_vector_model: [i32; 3],
    lookat_y_model: [i32; 3],
    lights_dirty: bool,
    num_lights: usize,
    geometry_mode: u32,
    other_mode_h: u32,
    other_mode_l: u32,
    tex_on: bool,
    tex_tile: u8,
    tex_level: u8,
    tex_scale: [u16; 2],
    fog_mul: i16,
    fog_off: i16,
    /// Scale of `w` before its reciprocal is taken (`G_PERSPNORMALIZE`).
    persp_norm: u16,
    /// Horizontal/vertical frustum clip guard ratio (`G_MW_CLIP`, defaults to `1.0` on GBI 0/1 and `2.0` on F3DEX2).
    clip_ratio: i32,
    /// Which formulas the task's microcode uses.
    arith: Arith,
    rdp_half_1: u32,
    rdp_half_2: u32,
    /// The texture rectangle that `G_RDPHALF_2` draws (GBI 2).
    texture_rectangle: [u32; 2],
    /// Buffered RDP command words for the active task so an unsupported mid-list opcode
    /// (`G_LOAD_UCODE`, `G_SPRITE2D_BASE`, `G_SPECIAL_1`) can cleanly fall back to LLE without
    /// leaving partial RDP commands in the pipeline.
    pending_words: Vec<u64>,
    /// The start of an RDP command that the list spells out.
    raw_words: Vec<u64>,
    pending_lens: Vec<u8>,
    pending_full_sync: bool,
    /// The state of S2DEX, while the task's microcode is that one.
    s2dex: Option<S2dex>,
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

/// How a graphics microcode reads a display list and computes.
#[derive(Clone, Copy, Debug)]
struct Variant {
    gbi: Gbi,
    arith: Arith,
    opts: DlOpts,
    s2dex: Option<s2dex::Rev>,
    /// L3DEX, which draws lines, also for the sides of a triangle.
    lines: bool,
}

impl Variant {
    fn of(kind: UcodeKind) -> Option<Self> {
        let plain = DlOpts::default();
        let non = DlOpts { no_near_clip: true, ..plain };
        let lines = DlOpts { no_subpixel: true, ..plain };
        let rej = DlOpts { reject_mode: true, ..non };
        let new = |gbi, arith, opts| Self { gbi, arith, opts, s2dex: None, lines: false };
        let gbi1 = |gbi, opts| new(gbi, Arith::Gbi1, opts);
        let gbi2 = |rev, opts| new(Gbi::F3dex2, Arith::Gbi2(rev), opts);
        Some(match kind {
            UcodeKind::GfxFast3D => gbi1(Gbi::Fast3D, plain),
            UcodeKind::GfxF3dGoldenEye => gbi1(Gbi::F3dGoldenEye, non),
            UcodeKind::GfxF3dPerfectDark => {
                gbi1(Gbi::F3dGoldenEye, DlOpts { colour_table: true, ..non })
            }
            UcodeKind::GfxF3dDiddy => gbi1(Gbi::Fast3D, DlOpts { diddy: true, ..plain }),
            UcodeKind::GfxF3dJet => gbi1(Gbi::Fast3D, DlOpts { diddy: true, jet: true, ..plain }),
            UcodeKind::GfxF3dWrus => gbi1(Gbi::F3dWrus, plain),
            UcodeKind::GfxF3dexEarly => gbi1(Gbi::F3dex, DlOpts { early: true, ..plain }),
            UcodeKind::GfxF3dex => gbi1(Gbi::F3dex, plain),
            UcodeKind::GfxF3dexNoN => gbi1(Gbi::F3dex, non),
            UcodeKind::GfxF3dlx => gbi1(Gbi::F3dex, lines),
            UcodeKind::GfxF3dlxNoN => gbi1(Gbi::F3dex, DlOpts { no_near_clip: true, ..lines }),
            UcodeKind::GfxF3dexRej => gbi1(Gbi::F3dex, DlOpts { no_subpixel: true, ..rej }),
            UcodeKind::GfxF3dlpRej => {
                gbi1(Gbi::F3dex, DlOpts { no_subpixel: true, low_precision: true, ..rej })
            }
            UcodeKind::GfxF3dex2(rev) => gbi2(rev, plain),
            UcodeKind::GfxF3dex2V204H => {
                gbi2(Gbi2Rev::V203, DlOpts { makes_matrix: true, ..plain })
            }
            UcodeKind::GfxF3dex2NoN(rev) => gbi2(rev, non),
            UcodeKind::GfxF3dex2Rej(rev) => gbi2(rev, rej),
            UcodeKind::GfxF3dlx2Rej(rev) => gbi2(rev, DlOpts { no_subpixel: true, ..rej }),
            UcodeKind::GfxF3dflx2Rej(rev) => {
                gbi2(rev, DlOpts { no_subpixel: true, alpha_table: true, ..rej })
            }
            UcodeKind::GfxF3dexBgNoN => gbi2(Gbi2Rev::V208, DlOpts { conker: true, ..non }),
            UcodeKind::GfxF3dexNoNConker => {
                gbi2(Gbi2Rev::V208, DlOpts { conker: true, normal_table: true, ..non })
            }
            UcodeKind::GfxL3dex => Self { lines: true, ..gbi1(Gbi::F3dex, plain) },
            UcodeKind::GfxL3dex2 => Self { lines: true, ..gbi2(Gbi2Rev::V208, plain) },
            UcodeKind::GfxS2dex(rev) => {
                let base = match rev {
                    s2dex::Rev::V2 => gbi2(Gbi2Rev::V208, plain),
                    _ => gbi1(Gbi::F3dex, plain),
                };
                Self { s2dex: Some(rev), ..base }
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
            mv: Mtx::IDENTITY,
            proj: Mtx::IDENTITY,
            mvp: Mtx::IDENTITY,
            mvp_dirty: false,
            force_mtx_raw: [0; 64],
            vtx: [Vertex::default(); VERTICES],
            viewport: Viewport::default(),
            rejects: false,
            lights: [Light::default(); 10],
            lookat_x: [127, 0, 0],
            lookat_y: [0, 127, 0],
            light_dirs_model: [[0; 3]; 8],
            lookat_x_model: [127, 0, 0],
            lookat_y_rg: [0, 128],
            alpha_table: None,
            point_lights: None,
            colour_table: None,
            diddy: None,
            alpha_vector: [0; 3],
            alpha_vector_model: [0; 3],
            lookat_y_model: [0, 127, 0],
            lights_dirty: true,
            num_lights: 0,
            geometry_mode: 0,
            other_mode_h: OTHER_MODE_H,
            other_mode_l: 0,
            tex_on: false,
            tex_tile: 0,
            tex_level: 0,
            tex_scale: [0xFFFF; 2],
            fog_mul: 0,
            fog_off: 0,
            persp_norm: 0xFFFF,
            clip_ratio: 1,
            arith: Arith::Gbi1,
            rdp_half_1: 0,
            rdp_half_2: 0,
            texture_rectangle: [0; 2],
            pending_words: Vec::with_capacity(4096),
            raw_words: Vec::new(),
            pending_lens: Vec::with_capacity(1024),
            pending_full_sync: false,
            s2dex: None,
            scissor: None,
            loaded: Vec::new(),
        }
    }
}

impl GfxState {
    fn reset_task(&mut self, gbi: Gbi, opts: DlOpts) {
        self.segments = [0; 16];
        self.mv_stack.clear();
        // Without a matrix, or without one of the two, every vertex is at zero with a `w` of zero.
        self.mv = Mtx::ZERO;
        self.proj = Mtx::ZERO;
        self.mvp = Mtx::ZERO;
        self.mvp_dirty = false;
        self.viewport = Viewport::default();
        self.force_mtx_raw = [0; 64];
        self.other_mode_h = OTHER_MODE_H;
        self.other_mode_l = 0;
        self.persp_norm = 0xFFFF;
        self.reset_ucode_data(gbi, opts);
        self.rdp_half_1 = 0;
        self.rdp_half_2 = 0;
        self.texture_rectangle = [0; 2];
        self.pending_words.clear();
        self.raw_words.clear();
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
        self.tex_scale = [0xFFFF; 2];
        self.num_lights = usize::from(opts.alpha_table);
        self.lights = [Light::default(); 10];
        self.rejects = opts.reject_mode;
        self.alpha_table = opts.alpha_table.then(|| Box::new([0; 256]));
        self.point_lights = opts.conker.then(|| Box::new(PointLights::new(opts.normal_table)));
        self.colour_table = opts.colour_table.then(|| Box::new([0; 256]));
        self.diddy = opts.diddy.then(|| Box::new(Diddy::new(opts.jet)));
        self.alpha_vector = [0; 3];
        // Fast3D / F3DEX (GBI 0/1) static DMEM defaults place `(1, 0, 0)` in `G_MV_LOOKATY` (0x82),
        // and `(0, 1, 0)` in `G_MV_LOOKATX` (0x84), and one light: a black one, with the ambient
        // light after it red. Games that enable `G_TEXTURE_GEN` without calling `gSPLookAt`
        // (such as Mario Kart 64's spinning Nintendo logo) rely on these defaults.
        match gbi {
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                self.lookat_x = [0, 127, 0];
                self.lookat_y = [127, 0, 0];
                self.lookat_y_rg = [0, 128];
                self.num_lights = 1;
                self.lights[1].rgb[0] = 255;
                self.clip_ratio = if opts.reject_mode { 2 } else { 1 };
            }
            Gbi::F3dex2 => {
                self.lookat_x = [0; 3];
                self.lookat_y = [0; 3];
                self.clip_ratio = 2;
            }
        }
        self.lights_dirty = true;
    }

    /// Drops what the task drew so far, so that the exact RSP can run it. Always `false`.
    fn give_up(&mut self) -> bool {
        self.pending_words.clear();
        self.pending_lens.clear();
        self.pending_full_sync = false;
        false
    }

    #[inline(always)]
    fn push_rdp(&mut self, words: &[u64]) {
        self.pending_words.extend_from_slice(words);
        self.pending_lens.push(words.len() as u8);
    }

    /// Adds a word of an RDP command that a list spells out, and gives the command out when it is
    /// complete.
    fn push_raw(&mut self, word: u64) {
        self.raw_words.push(word);
        let len = match (self.raw_words[0] >> 56) as u8 & 0x3F {
            op @ 0x08..=0x0F => {
                4 + usize::from(op >> 2 & 1) * 8
                    + usize::from(op >> 1 & 1) * 8
                    + usize::from(op & 1) * 2
            }
            0x24 | 0x25 => 2,
            _ => 1,
        };
        if self.raw_words.len() == len {
            let words = std::mem::take(&mut self.raw_words);
            self.push_rdp(&words);
        }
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
        }
    }

    /// Writes one word of the combined matrix: two whole parts, or two fractions. It is lost when
    /// that matrix has yet to be made (watched on F3DEX 2.04H).
    fn write_mvp(&mut self, offset: usize, word: u32) {
        if self.mvp_dirty {
            return;
        }
        let cells = self.mvp.0.as_flattened_mut();
        for (cell, half) in cells[offset / 2 % 16..].iter_mut().zip([word >> 16, word & 0xFFFF]) {
            let old = *cell as u32;
            *cell =
                if offset < 32 { half << 16 | old & 0xFFFF } else { old & !0xFFFF | half } as i32;
        }
    }

    #[inline(always)]
    fn ensure_lights(&mut self) {
        if self.lights_dirty {
            let n = self.num_lights.min(8);
            for (model, light) in self.light_dirs_model.iter_mut().zip(&self.lights[..n]) {
                *model = if self.alpha_table.is_some() {
                    vector_to_model(&self.mv, light.dir.map(|c| i16::from(c) << 8))
                } else {
                    dir_to_model(&self.mv, light.dir, self.arith)
                };
            }
            if let Some(lights) = &mut self.point_lights {
                lights.turn(&self.mv);
            }
            self.alpha_vector_model = vector_to_model(&self.mv, self.alpha_vector);
            self.lookat_x_model = dir_to_model(&self.mv, self.lookat_x, self.arith);
            self.lookat_y_model = dir_to_model(&self.mv, self.lookat_y, self.arith);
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
        let at = |o: usize| i16::from_be_bytes([raw[o], raw[o + 1]]);
        self.viewport = Viewport { scale: [at(0), at(2), at(4)], trans: [at(8), at(10), at(12)] };
    }

    fn load_light<B: HleBus>(&mut self, idx: usize, addr: u32, bus: &mut B) {
        if idx >= self.lights.len() {
            return;
        }
        let mut raw = [0u8; 16];
        bus.rdram_read(addr, &mut raw);
        self.lights[idx] = Light {
            rgb: [raw[0], raw[1], raw[2]],
            dir: [raw[8] as i8, raw[9] as i8, raw[10] as i8],
        };
        self.lights_dirty = true;
    }

    fn load_lookat<B: HleBus>(&mut self, is_y: bool, addr: u32, bus: &mut B) {
        let mut raw = [0u8; 16];
        bus.rdram_read(addr, &mut raw);
        let dir = [raw[8] as i8, raw[9] as i8, raw[10] as i8];
        if is_y {
            self.lookat_y = dir;
            self.lookat_y_rg = [raw[0], raw[1]];
            self.alpha_vector = [8, 10, 12].map(|o| i16::from_be_bytes([raw[o], raw[o + 1]]));
        } else {
            self.lookat_x = dir;
        }
        self.lights_dirty = true;
    }

    fn cmd_mtx<B: HleBus>(&mut self, flags: u8, addr: u32, gbi: Gbi, bus: &mut B) {
        let m = if let Some(mem) = bus.rdram_slice()
            && let Some(slice) = mem.get(addr as usize..addr as usize + 64)
            && let Ok(arr) = <&[u8; 64]>::try_from(slice)
        {
            Mtx::from_bytes(arr)
        } else {
            let mut raw = [0u8; 64];
            bus.rdram_read(addr, &mut raw);
            Mtx::from_bytes(&raw)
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
        let mut stack_raw = [0u8; VERTICES * 16];
        let raw: &[u8] = if let Some(table) = self.colour_table.as_deref() {
            let mut short = [0u8; VERTICES * 12];
            bus.rdram_read(addr, &mut short[..n * 12]);
            for (to, from) in
                stack_raw.as_chunks_mut::<16>().0.iter_mut().zip(short.as_chunks::<12>().0)
            {
                to[..8].copy_from_slice(&from[..8]);
                to[8..12].copy_from_slice(&from[8..]);
                let colour = usize::from(from[7] & 0xFC);
                to[12..].copy_from_slice(&table[colour..colour + 4]);
            }
            &stack_raw[..bytes_len]
        } else if let Some(mem) = bus.rdram_slice()
            && let Some(slice) = mem.get(addr as usize..addr as usize + bytes_len)
        {
            slice
        } else {
            bus.rdram_read(addr, &mut stack_raw[..bytes_len]);
            &stack_raw[..bytes_len]
        };

        let mvp = self.mvp;
        let arith = self.arith;
        let rejects = self.rejects;
        let old = arith == Arith::Gbi2(Gbi2Rev::V203);
        let alpha_table = self.alpha_table.as_deref();
        let point_lights = self.point_lights.as_deref();
        let tex_scale = self.tex_scale.map(i32::from);
        let num_lights = self.num_lights.min(8);
        let amb = self.lights[self.num_lights.min(self.lights.len() - 1)];

        for ((i, slot), raw) in (v0..).zip(&mut self.vtx[v0..v0 + n]).zip(raw.as_chunks::<16>().0) {
            let at = |o: usize| i16::from_be_bytes([raw[o], raw[o + 1]]);
            let mut v = Vertex { clip: mvp.transform([at(0), at(2), at(4)]), ..Vertex::default() };
            v.project(&self.viewport, self.persp_norm, arith);
            if rejects {
                v.mark_outside(self.clip_ratio, &self.viewport, self.persp_norm, arith);
            }

            let mut st = [i32::from(at(8)), i32::from(at(10))];
            v.rgba = [raw[12], raw[13], raw[14], raw[15]];
            if lighting {
                let n = match point_lights {
                    Some(lights) => lights.normal(i, raw[7] as i8),
                    None => [12, 13, 14].map(|o| i32::from(raw[o] as i8)),
                };
                // F3DEX2 takes its ambient light and alpha times 0x7FFF / 0x8000.
                let ambient = |c: u8| match arith {
                    Arith::Gbi1 => (i64::from(c) << 23) + 0x8000,
                    Arith::Gbi2(_) => (i64::from(c) << 8) * 0x7FFF + 0x8000,
                };
                if let Some(lights) = point_lights {
                    // The sign of the 16 bits after the position turns lighting off for a vertex.
                    if raw[6] < 0x80 {
                        let rgb = [raw[12], raw[13], raw[14]];
                        let by_normal = gm & CONKER_LIGHT_NORMALS != 0;
                        let corner = Corner { clip: v.clip, normal: n, rgb, by_normal };
                        v.rgba[..3].copy_from_slice(&lights.light(&corner));
                    }
                } else {
                    let mut lit = amb.rgb.map(ambient);
                    for (dir, light) in self.light_dirs_model.iter().zip(&self.lights[..num_lights])
                    {
                        let d = if alpha_table.is_some() {
                            fine_cosine(n, *dir)
                        } else {
                            cosine(n, *dir)
                        };
                        // Up to 2.04, a cosine of 1 or more, from a normal that is too long, gives none.
                        let d = if old && d > 0x7FFF { 0 } else { d.clamp(0, 0x7FFF) };
                        let d = i64::from(d);
                        for (sum, c) in lit.iter_mut().zip(light.rgb) {
                            *sum += (i64::from(c) << 8) * d;
                        }
                    }
                    for (out, sum) in v.rgba.iter_mut().zip(lit) {
                        *out = (sum >> 23).min(255) as u8;
                    }
                    if let Some(table) = alpha_table {
                        v.rgba[3] = raw[15];
                        if texgen {
                            let at = 128 + (fine_cosine(n, self.alpha_vector_model) >> 8);
                            v.rgba[3] = table[at.clamp(0, 255) as usize];
                        }
                    } else {
                        v.rgba[3] = (ambient(raw[15]) >> 23) as u8;
                    }
                }
                if texgen && alpha_table.is_none() {
                    let [x, y] = [self.lookat_x_model, self.lookat_y_model]
                        .map(|axis| cosine(n, axis).clamp(-0x8000, 0x7FFF));
                    let cos = if arith == Arith::Gbi1 {
                        let [r, g] = self.lookat_y_rg.map(i32::from);
                        [(x + ((y * r) >> 7)).clamp(-0x8000, 0x7FFF), (y * g) >> 7]
                    } else {
                        [x, y]
                    };
                    st = cos.map(|c| {
                        if texgen_lin { texgen_linear(c, arith) } else { 0x4000 + (c >> 1) }
                    });
                }
            }
            v.st = [(st[0] * tex_scale[0]) >> 16, (st[1] * tex_scale[1]) >> 16]
                .map(|c| c.clamp(-0x8000, 0x7FFF) as i16);

            if fog {
                v.rgba[3] = v.fog(self.persp_norm, self.fog_mul, self.fog_off);
            }
            *slot = v;
        }
    }

    /// Runs a command that only Diddy Kong Racing's microcode has. Returns `false` for the others.
    fn diddy_command<B: HleBus>(&mut self, op: u8, w0: u32, w1: u32, bus: &mut B) -> bool {
        let addr = self.seg_addr(w1);
        let Some(diddy) = self.diddy.as_deref_mut() else { return false };
        match (op, w0 & 0xFF) {
            (0x01, _) => {
                let mut raw = [0; 64];
                bus.rdram_read(addr + diddy.matrix_base(), &mut raw);
                diddy.load(w0, Mtx::from_bytes(&raw));
            }
            (0xBC, 0x02) => diddy.around_first = w1 & 1 != 0,
            (0xBC, 0x0A) => diddy.choose(w1),
            (0xBF, _) if diddy.jet() => diddy.set_bases(w0, w1),
            (0x04, _) => {
                let (first, count) = diddy.vertices(w0);
                let count = count.min(VERTICES.saturating_sub(first));
                let mut matrix = *diddy.matrix();
                if diddy.around_first {
                    let anchor = self.vtx[0].clip;
                    for (to, from) in matrix.0[3].iter_mut().zip(anchor) {
                        *to = to.saturating_add(from);
                    }
                }
                let mut raw = [0; VERTICES * diddy::VERTEX_BYTES];
                let addr = addr + diddy.vertex_base();
                bus.rdram_read(addr, &mut raw[..count * diddy::VERTEX_BYTES]);
                let raw = raw.as_chunks::<{ diddy::VERTEX_BYTES }>().0;
                for (slot, raw) in self.vtx[first..first + count].iter_mut().zip(raw) {
                    let at = |o: usize| i16::from_be_bytes([raw[o], raw[o + 1]]);
                    let clip = matrix.transform([at(0), at(2), at(4)]);
                    let mut v = Vertex { clip, ..Vertex::default() };
                    v.project(&self.viewport, self.persp_norm, self.arith);
                    v.rgba = [raw[6], raw[7], raw[8], raw[9]];
                    if self.geometry_mode & F3D_FOG != 0 {
                        v.rgba[3] = v.fog(self.persp_norm, self.fog_mul, self.fog_off);
                    }
                    *slot = v;
                }
            }
            (0x05, _) => {
                self.tex_on = w0 >> 16 & 1 != 0;
                let mode = self.geometry_mode & !(F3D_CULL_FRONT | F3D_CULL_BACK);
                for i in 0..(w0 >> 20 & 15) + 1 {
                    let mut raw = [0; diddy::TRIANGLE_BYTES];
                    bus.rdram_read(addr + i * diddy::TRIANGLE_BYTES as u32, &mut raw);
                    let at = |o: usize| i16::from_be_bytes([raw[o], raw[o + 1]]);
                    let corners = [0, 1, 2].map(|c| {
                        let v = self.vtx[usize::from(raw[1 + c]) % VERTICES];
                        Vertex { st: [at(4 + 4 * c), at(6 + 4 * c)], ..v }
                    });
                    // The other side of a triangle shows when its flag says so.
                    self.geometry_mode = mode | if raw[0] & 0x40 == 0 { F3D_CULL_BACK } else { 0 };
                    self.draw_corners(corners, 0, Gbi::Fast3D, DlOpts::default());
                }
                self.geometry_mode = mode;
            }
            _ => return false,
        }
        true
    }

    fn draw_tri(&mut self, corners: [usize; 3], flat_vtx: usize, gbi: Gbi, opts: DlOpts) {
        if corners.iter().all(|&i| i < self.vtx.len()) {
            self.draw_corners(corners.map(|i| self.vtx[i]), flat_vtx, gbi, opts);
        }
    }

    fn draw_corners(&mut self, [v0, v1, v2]: [Vertex; 3], flat_vtx: usize, gbi: Gbi, opts: DlOpts) {
        let gm = self.geometry_mode;
        let smooth = match gbi {
            Gbi::F3dex2 => (gm & F3DEX2_SHADING_SMOOTH) != 0,
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                (gm & F3D_SHADING_SMOOTH) != 0
            }
        };
        let flat = (!smooth).then_some([v0, v1, v2][flat_vtx.min(2)].rgba);

        let (mut cull_front, cull_back) = match gbi {
            Gbi::F3dex2 => ((gm & F3DEX2_CULL_FRONT) != 0, (gm & F3DEX2_CULL_BACK) != 0),
            Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => {
                ((gm & F3D_CULL_FRONT) != 0, (gm & F3D_CULL_BACK) != 0)
            }
        };
        if gbi == Gbi::F3dWrus || opts.reject_mode && gbi != Gbi::F3dex2 {
            // F3DWRUS and the GBI 1 `.Rej` microcodes ignore `G_CULL_FRONT`.
            cull_front = false;
        }

        let style = TriStyle {
            arith: self.arith,
            // The `.Rej` microcodes of GBI 1 send shades even without `G_SHADE`.
            shade: (gm & F3D_SHADE) != 0 || opts.reject_mode && gbi != Gbi::F3dex2,
            texture: self.tex_on,
            depth: (gm & F3D_ZBUFFER) != 0,
            tile_bits: ((self.tex_level & 7) << 3) | (self.tex_tile & 7),
            flat,
            cull_front,
            cull_back,
            whole_lines: opts.no_subpixel,
            reject: opts.reject_mode,
            low_precision: opts.low_precision,
        };
        let f3dex = gbi == Gbi::F3dex;

        let cr = i64::from(self.clip_ratio);
        let clip = [v0, v1, v2].map(|v| v.clip.map(i64::from));
        if opts.reject_mode {
            // `.Rej` microcodes never clip: a corner outside the box drops the triangle.
            if ![v0, v1, v2].iter().any(|v| v.is_marked(self.arith)) {
                self.emit_tri([&v0, &v1, &v2], &style, f3dex);
            }
            return;
        }

        // A corner that lies on a plane counts as outside.
        let all = |f: &dyn Fn([i64; 4]) -> bool| clip.into_iter().all(f);
        if all(&|[.., w]| w <= 0)
            || all(&|[x, .., w]| x <= -w)
            || all(&|[x, .., w]| x >= w)
            || all(&|[_, y, _, w]| y <= -w)
            || all(&|[_, y, _, w]| y >= w)
            || all(&|[_, _, z, w]| z > w)
            || (!opts.no_near_clip && all(&|[_, _, z, w]| z < -w))
        {
            return;
        }

        // In GBI 1 `F3DLX` / `F3DLP`, clearing `G_CLIPPING` (0x0080_0000) disables frustum clipping.
        // In `F3DEX2`, clipping is always enabled (`G_CLIPPING` is 0 in `gbi.h`).
        let clipping_enabled = !opts.no_subpixel || (gm & F3D_CLIPPING) != 0;
        let crosses = |[x, y, z, w]: [i64; 4]| {
            w <= 0
                || (clipping_enabled
                    && ((!opts.no_near_clip && z <= -w)
                        || z >= w
                        || x.abs() >= w * cr
                        || y.abs() >= w * cr))
        };
        if !clip.into_iter().any(crosses) {
            self.emit_tri([&v0, &v1, &v2], &style, f3dex);
            return;
        }

        let mut poly = Polygon::new([v0, v1, v2]);
        let arith = self.arith;
        let near = !opts.no_near_clip;
        let depth = |poly: &mut Polygon| {
            if near {
                poly.clip(arith, |[_, _, z, w]| z + w);
            } else {
                poly.clip(arith, |[.., w]| w - 1);
            }
            poly.clip(arith, |[_, _, z, w]| w - z);
        };
        let right = |[x, .., w]: [i64; 4]| w * cr - x;
        let left = |[x, .., w]: [i64; 4]| x + w * cr;
        let top = |[_, y, _, w]: [i64; 4]| w * cr - y;
        let bottom = |[_, y, _, w]: [i64; 4]| y + w * cr;
        if arith == Arith::Gbi1 {
            depth(&mut poly);
            poly.clip(arith, top);
            poly.clip(arith, right);
            poly.clip(arith, bottom);
            poly.clip(arith, left);
        } else {
            poly.clip(arith, bottom);
            poly.clip(arith, top);
            poly.clip(arith, left);
            poly.clip(arith, right);
            depth(&mut poly);
        }
        let n = poly.len;
        let v = &mut poly.v[..n];
        // `blend` leaves `inv_w` at 0, and a corner that is left of the old ones has `w > 0`.
        for v in v.iter_mut().filter(|v| v.inv_w == 0) {
            v.project(&self.viewport, self.persp_norm, arith);
            // GBI 0 and 1 give a new corner the fog of its own depth, GBI 2 a blend.
            if arith == Arith::Gbi1 && gm & F3D_FOG != 0 {
                v.rgba[3] = v.fog(self.persp_norm, self.fog_mul, self.fog_off);
            }
        }
        // The pieces that lie beside the screen are left out.
        let beside = |t: [usize; 3]| {
            let c = t.map(|i| v[i].clip);
            c.iter().all(|c| c[0] <= -c[3])
                || c.iter().all(|c| c[0] >= c[3])
                || c.iter().all(|c| c[1] <= -c[3])
                || c.iter().all(|c| c[1] >= c[3])
        };
        for k in 2..n {
            let t = match arith {
                Arith::Gbi1 => [n - k, n - k + 1, 0],
                Arith::Gbi2(Gbi2Rev::V203) => [0, n - k, n - k + 1],
                Arith::Gbi2(_) => [k - 2, k - 1, n - 1],
            };
            if arith == Arith::Gbi1 || !beside(t) {
                self.emit_tri(t.map(|i| &v[i]), &style, f3dex);
            }
        }
    }

    /// Draws a quadrangle, cut along the diagonal that spans fewer lines. The order of the corners
    /// decides which is the first of two at one height.
    fn draw_quad(&mut self, [a, b, c, d]: [usize; 4], gbi: Gbi, opts: DlOpts) {
        if [a, b, c, d].iter().any(|&i| i >= self.vtx.len()) {
            return;
        }
        let span = |i: usize, j: usize| (self.vtx[i].y - self.vtx[j].y).abs();
        let (ac, bd) = (span(a, c), span(b, d));
        let tris = match gbi {
            Gbi::F3dWrus if ac <= bd => [[c, d, a], [a, b, c]],
            Gbi::F3dWrus => [[b, c, d], [d, a, b]],
            _ if ac < bd => [[a, b, c], [a, c, d]],
            _ => [[b, c, d], [b, d, a]],
        };
        for tri in tris {
            self.draw_tri(tri, 0, gbi, opts);
        }
    }

    #[inline(always)]
    fn emit_tri(&mut self, corners: [&Vertex; 3], style: &TriStyle, f3dex: bool) {
        let mut words = [0u64; 22];
        let len = triangle(corners, style, f3dex, &mut words);
        if len > 0 {
            self.push_rdp(&words[..len]);
        }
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
                // In GBI 0 and 1 the commands that set a part do not build on it; in S2DEX they do.
                if self.arith != Arith::Gbi1 || self.s2dex.is_some() {
                    self.other_mode_h = w0 & 0x00FF_FFFF;
                    self.other_mode_l = w1;
                }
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

    /// `G_MODIFYVTX`: replaces one field of a vertex that is already transformed.
    fn modify_vtx(&mut self, idx: usize, field: u8, val: u32) {
        let (arith, rejects) = (self.arith, self.rejects);
        let v = &mut self.vtx[idx];
        let (hi, lo) = ((val >> 16) as i16, val as i16);
        match field {
            0x10 => v.rgba = val.to_be_bytes(),
            0x14 => v.st = [hi, lo],
            0x18 => (v.x, v.y) = (hi.into(), lo.into()),
            0x1C => v.z = modified_depth(val as i32, arith, rejects),
            _ => {}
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
            let [x, y, z, w] = v.clip.map(i64::from);
            // Without near clipping it is the plane of the eye.
            let near = if no_near_clip { w <= 0 } else { z <= -w };
            let sides = [x <= -w, x >= w, y <= -w, y >= w, z >= w, near];
            for (bit, outside) in sides.into_iter().enumerate() {
                out |= u8::from(outside) << bit;
            }
            all_out &= out;
            if all_out == 0 {
                return false;
            }
        }
        all_out != 0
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
        self.arith = variant.arith;
        (self.fog_mul, self.fog_off) = (0, 0);
        if variant.gbi != Gbi::F3dex2 {
            (self.other_mode_h, self.other_mode_l) = (OTHER_MODE_H, 0);
        }
        self.vtx = [Vertex::default(); VERTICES];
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
        Variant { mut gbi, arith, mut opts, s2dex, mut lines }: Variant,
        bus: &mut B,
        counts: &mut HleCounts,
    ) -> bool {
        self.arith = arith;
        self.reset_task(gbi, opts);
        self.s2dex = s2dex.map(S2dex::new);
        self.scissor = None;

        let mut pc = task.data_ptr & 0x00FF_FFFF;
        let mut stack = [(0u32, None); 32];
        // Commands that are left of a list with a length.
        let mut left: Option<u32> = None;
        let mut sp = 0usize;
        let mut steps = 0u32;
        let mut task_unk_ops = 0u64;
        let mut task_last_unk = 0u8;

        let mut sprite: Option<Sprite2d> = None;
        while steps < 250_000 {
            if let Some(n) = &mut left {
                if *n == 0 {
                    if sp == 0 {
                        break;
                    }
                    sp -= 1;
                    (pc, left) = stack[sp];
                    continue;
                }
                *n -= 1;
            }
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
                let copies = self.other_mode_h & 1 << 21 != 0;
                let mut env = s2dex::Env {
                    copies,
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
                let copies = self.other_mode_h & 1 << 21 != 0;
                let mut env = s2dex::Env {
                    copies,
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
                self.load_ucode(variant);
                sprite = None;
                continue;
            }

            // Common RDP commands (`0xE4..=0xFF`) are shared across Fast3D, F3DEX, and F3DEX2!
            if op >= 0xE4 && self.handle_rdp_common(op, w0, w1, &mut pc, bus) {
                continue;
            }

            if opts.diddy && self.diddy_command(op, w0, w1, bus) {
                continue;
            }

            match gbi {
                Gbi::Fast3D | Gbi::F3dGoldenEye | Gbi::F3dWrus | Gbi::F3dex => match op {
                    0x07 if opts.diddy => {
                        if sp >= stack.len() {
                            return self.give_up();
                        }
                        stack[sp] = (pc, left);
                        sp += 1;
                        pc = self.seg_addr(w1);
                        left = Some(w0 >> 16 & 0xFF);
                    }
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
                                self.mvp = Mtx::from_bytes(&self.force_mtx_raw);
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
                    0x07 if opts.colour_table => {
                        let addr = self.seg_addr(w1);
                        if let Some(table) = self.colour_table.as_deref_mut() {
                            let len = (w0 as usize & 0xFFFF).min(table.len());
                            bus.rdram_read(addr, &mut table[..len]);
                        }
                    }
                    0x06 => {
                        // G_DL
                        let branch = ((w0 >> 16) & 0xFF) != 0;
                        if !branch {
                            if sp >= stack.len() {
                                break;
                            }
                            stack[sp] = (pc, left.take());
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
                            self.draw_tri([b0, b1, b2], 0, gbi, opts);
                            self.draw_tri([a0, a1, a2], 0, gbi, opts);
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
                    0xB2 | 0xB3 if gbi == Gbi::F3dGoldenEye => {
                        // Each half after `G_RDPHALF_1` gives the RDP a word, by which GoldenEye
                        // draws its sky with triangles of its own.
                        self.push_raw(u64::from(self.rdp_half_1) << 32 | u64::from(w1));
                    }
                    0xB2 => {
                        // G_MODIFYVTX (F3DEX)
                        let field = ((w0 >> 16) & 0xFF) as u8;
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        if v_idx < self.vtx.len() {
                            self.modify_vtx(v_idx, field, w1);
                        }
                    }
                    0xB3 => self.rdp_half_2 = w1,
                    0xB4 => {
                        // G_RDPHALF_1; Fast3D and the first F3DEX have G_PERSPNORMALIZE here.
                        self.rdp_half_1 = w1;
                        if opts.early || matches!(gbi, Gbi::Fast3D | Gbi::F3dWrus) {
                            self.persp_norm = w1 as u16;
                        }
                    }
                    0xB5 => {
                        // G_QUAD; Fast3D and F3DEX 1.x draw nothing.
                        if opts.early || gbi == Gbi::F3dWrus {
                            let div = if gbi == Gbi::F3dWrus { 5 } else { 2 };
                            let [i0, i1, i2, i3] = w1.to_be_bytes().map(|i| usize::from(i / div));
                            self.draw_quad([i0, i1, i2, i3], gbi, opts);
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
                        (pc, left) = stack[sp];
                    }
                    0xB9 | 0xBA => {
                        // G_SETOTHERMODE_L and G_SETOTHERMODE_H: the RSP clears the part and ORs
                        // all of `w1` in.
                        let mask = other_mode_mask((w0 >> 8) & 0xFF, w0 & 0xFF);
                        let half = if op == 0xB9 {
                            &mut self.other_mode_l
                        } else {
                            &mut self.other_mode_h
                        };
                        *half = (*half & !mask) | w1;
                        // S2DEX sends only the last of several that follow each other.
                        let more = |next: u64| matches!(next >> 56, 0xB9 | 0xBA);
                        if self.s2dex.is_none() || !more(bus.read_u64(pc)) {
                            self.emit_other_mode();
                        }
                    }
                    0xBB => {
                        // G_TEXTURE
                        self.tex_level = ((w0 >> 11) & 0x07) as u8;
                        self.tex_tile = ((w0 >> 8) & 0x07) as u8;
                        self.tex_on = (w0 & 0xFF) != 0;
                        self.tex_scale = [(w1 >> 16) as u16, w1 as u16];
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
                                let r = i32::from((w1 as i16).unsigned_abs());
                                if (1..=6).contains(&r) {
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
                                self.fog_mul = (w1 >> 16) as i16;
                                self.fog_off = w1 as i16;
                            }
                            0x0A => {
                                // G_MW_LIGHTCOL: Fast3D/F3DEX light slots are 32 bytes apart (offset >> 5).
                                let idx = usize::from(offset >> 5);
                                if idx < self.lights.len() {
                                    self.lights[idx].rgb =
                                        [(w1 >> 24) as u8, (w1 >> 16) as u8, (w1 >> 8) as u8];
                                }
                            }
                            0x0E => self.persp_norm = w1 as u16, // G_MW_PERSPNORM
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
                            (pc, left) = stack[sp];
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
                        if v_idx < self.vtx.len() && (self.vtx[v_idx].z >> 16) << 11 <= z_val {
                            pc = self.seg_addr(self.rdp_half_1);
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
                        // With lighting and no lights the RSP never comes to the end of the list.
                        if self.geometry_mode & F3D_LIGHTING != 0 && self.num_lights == 0 {
                            return self.give_up();
                        }
                        self.cmd_vtx(v0, n, addr, bus);
                    }
                    0x02 => {
                        // G_MODIFYVTX
                        let field = ((w0 >> 16) & 0xFF) as u8;
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        if v_idx < self.vtx.len() {
                            self.modify_vtx(v_idx, field, w1);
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
                            (pc, left) = stack[sp];
                        }
                    }
                    0x04 => {
                        // G_BRANCH_Z (F3DEX2): `w1` is `G_MAXZ << 16` (`s.z << 11`, where `s.z` is `z_screen * 32`).
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        let z_val = w1 as i32;
                        if v_idx < self.vtx.len() && (self.vtx[v_idx].z >> 16) << 11 <= z_val {
                            pc = self.seg_addr(self.rdp_half_1);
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
                        // `.Rej` draws them in the order of the command, the others the last first.
                        let tris = [[a0, a1, a2], [b0, b1, b2]];
                        let first = usize::from(!opts.reject_mode);
                        self.draw_tri(tris[first], 0, gbi, opts);
                        self.draw_tri(tris[1 - first], 0, gbi, opts);
                    }
                    0x10..=0x1F if opts.conker => {
                        // Twelve numbers of 5 bits; the last of the fourth triangle is in two parts.
                        let five = |w: u32, at: u32| (w >> at & 0x1F) as usize;
                        let last = (w0 >> 13 & 0x1C | w1 >> 30) as usize;
                        for tri in [
                            [five(w1, 25), five(w1, 20), five(w1, 15)],
                            [five(w1, 10), five(w1, 5), five(w1, 0)],
                            [five(w0, 10), five(w0, 5), five(w0, 0)],
                            [five(w0, 23), five(w0, 18), last],
                        ] {
                            self.draw_tri(tri, 0, gbi, opts);
                        }
                    }
                    // G_SPECIAL_1: the combined matrix is made now from the two current ones, so
                    // that words of it can be written (watched, with any parameter).
                    0xD5 if opts.makes_matrix && w1 == 0 => {
                        self.mvp_dirty = true;
                        self.ensure_mvp();
                    }
                    0x09 | 0xD5 | 0xDD => {
                        // Unsupported Sprite2D (0x09), G_SPECIAL_1 (0xD5) with an address, or
                        // G_LOAD_UCODE (0xDD):
                        // discard buffered RDP commands and fall back cleanly to LLE RSP.
                        return self.give_up();
                    }
                    0xD6 if opts.alpha_table => {
                        // 0xD6: bits 13..=22 are the address in DMEM in units of 8 bytes.
                        let (to_ram, at) = (w0 >> 23 & 1 != 0, (w0 >> 13 & 0x3FF) as usize * 8);
                        let len = (w0 & 0xFFF) as usize + 1;
                        let slot = at.checked_sub(ALPHA_TABLE_AT).map(|at| at..at + len);
                        let from = self.seg_addr(w1);
                        let table = self.alpha_table.as_deref_mut();
                        let part = slot.zip(table).and_then(|(slot, table)| table.get_mut(slot));
                        if let Some(part) = part.filter(|_| !to_ram) {
                            bus.rdram_read(from, part);
                        } else {
                            return self.give_up();
                        }
                    }
                    0xD7 => {
                        // G_TEXTURE
                        self.tex_level = ((w0 >> 11) & 0x07) as u8;
                        self.tex_tile = ((w0 >> 8) & 0x07) as u8;
                        self.tex_on = ((w0 >> 1) & 0x7F) != 0;
                        self.tex_scale = [(w1 >> 16) as u16, w1 as u16];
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
                            0x00 if offset <= 60 && offset.is_multiple_of(4) => {
                                self.write_mvp(usize::from(offset), w1);
                            }
                            0x00 => return self.give_up(),
                            0x02 => {
                                // G_MW_NUMLIGHT: F3DEX2 stores `num_lights * 24`
                                if let Some(lights) = &mut self.point_lights
                                    && !lights.set_count(w1)
                                {
                                    return self.give_up();
                                }
                                // F3DFLX.Rej has one light, whatever the number says.
                                if self.alpha_table.is_none() {
                                    self.num_lights = ((w1 / 24) as usize).min(8);
                                }
                                self.lights_dirty = true;
                            }
                            0x04 => {
                                // G_MW_CLIP: frustum clip ratio (`FRUSTRATIO_1..FRUSTRATIO_6`).
                                let r = i32::from((w1 as i16).unsigned_abs());
                                if (1..=6).contains(&r) {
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
                                self.fog_mul = (w1 >> 16) as i16;
                                self.fog_off = w1 as i16;
                            }
                            0x0A => {
                                // G_MW_LIGHTCOL
                                let idx = usize::from(offset / 24);
                                if idx < self.lights.len() {
                                    self.lights[idx].rgb =
                                        [(w1 >> 24) as u8, (w1 >> 16) as u8, (w1 >> 8) as u8];
                                }
                            }
                            0x0E => self.persp_norm = w1 as u16, // G_MW_PERSPNORM
                            0x10 => {
                                if let Some(lights) = &mut self.point_lights {
                                    lights.set_space(usize::from(offset), w1);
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
                                if let Some(lights) = &mut self.point_lights
                                    && let Some(at) = byte_off.checked_sub(2 * LIGHT_SIZE)
                                {
                                    let mut raw = [0; LIGHT_SIZE];
                                    bus.rdram_read(addr, &mut raw);
                                    lights.set_light(at / LIGHT_SIZE, &raw);
                                    self.lights_dirty = true;
                                    continue;
                                }
                                let second = if opts.conker { LIGHT_SIZE } else { 24 };
                                if byte_off == 0 {
                                    self.load_lookat(false, addr, bus);
                                } else if byte_off == second {
                                    self.load_lookat(true, addr, bus);
                                } else if byte_off >= 48 && !opts.conker {
                                    let idx = (byte_off - 48) / 24;
                                    self.load_light(idx, addr, bus);
                                }
                            }
                            0x0E => {
                                // G_MV_MATRIX (`gSPForceMatrix`): load pre-multiplied 64-byte MVP directly.
                                // Conker's microcodes have a table of normals under this number.
                                let mut raw = [0u8; 64];
                                bus.rdram_read(addr, &mut raw);
                                if let Some(lights) = &mut self.point_lights {
                                    lights.set_normals(&raw);
                                } else {
                                    self.mvp = Mtx::from_bytes(&raw);
                                    self.mvp_dirty = false;
                                }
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
                            stack[sp] = (pc, left.take());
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
                        (pc, left) = stack[sp];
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

/// The part of a triangle that is inside the clip planes so far.
struct Polygon {
    v: [Vertex; 10],
    len: usize,
}

impl Polygon {
    fn new(tri: [Vertex; 3]) -> Self {
        let mut v = [Vertex::default(); 10];
        v[..3].copy_from_slice(&tri);
        Self { v, len: 3 }
    }

    /// Keeps the part where `dist` of the clip coordinates is not negative. The new outline
    /// starts at the edge that leaves this part in GBI 0 and 1, else at the old first corner.
    fn clip(&mut self, arith: Arith, dist: impl Fn([i64; 4]) -> i64) {
        let (src, n) = (self.v, self.len);
        let mut d = [0i64; 10];
        for (d, v) in d.iter_mut().zip(&src[..n]) {
            *d = dist(v.clip.map(i64::from));
        }
        if d[..n].iter().all(|&d| d >= 0) {
            return;
        }
        let before = |i: usize| if i == 0 { n - 1 } else { i - 1 };
        let first = if arith == Arith::Gbi1 {
            (0..n).find(|&i| d[before(i)] >= 0 && d[i] < 0).unwrap_or(0)
        } else {
            0
        };
        self.len = 0;
        for i in (first..n).chain(0..first) {
            let j = before(i);
            if (d[j] >= 0) != (d[i] >= 0) && self.len < self.v.len() {
                let (from, to) = if d[j] >= 0 { (j, i) } else { (i, j) };
                self.v[self.len] = blend(&src[from], &src[to], crossing(d[from], d[to], arith));
                self.len += 1;
            }
            if d[i] >= 0 && self.len < self.v.len() {
                self.v[self.len] = src[i];
                self.len += 1;
            }
        }
    }
}

/// The point `t` (0.16) of the way from `a` to `b`, without its place on the screen.
fn blend(a: &Vertex, b: &Vertex, t: i64) -> Vertex {
    let mix = |a: i32, b: i32| ((i64::from(a) * (0x1_0000 - t) + i64::from(b) * t) >> 16) as i32;
    Vertex {
        clip: std::array::from_fn(|i| mix(a.clip[i], b.clip[i])),
        rgba: std::array::from_fn(|i| mix(a.rgba[i].into(), b.rgba[i].into()) as u8),
        st: std::array::from_fn(|i| mix(a.st[i].into(), b.st[i].into()) as i16),
        ..Vertex::default()
    }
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

    const ONE: i32 = 0x1_0000;
    const DATA: u32 = 0x8000;

    struct MockBus {
        rdram: Vec<u8>,
        rdp_cmds: Vec<Vec<u64>>,
    }

    impl MockBus {
        fn new() -> Self {
            Self { rdram: vec![0u8; 0x10000], rdp_cmds: Vec::new() }
        }
        fn write_bytes(&mut self, addr: u32, src: &[u8]) {
            let a = addr as usize;
            self.rdram[a..a + src.len()].copy_from_slice(src);
        }
        fn write_u64(&mut self, addr: u32, word: u64) {
            self.write_bytes(addr, &word.to_be_bytes());
        }
    }

    impl HleBus for MockBus {
        fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
            let a = (addr & 0x00FF_FFFF) as usize;
            dst.copy_from_slice(&self.rdram[a..a + dst.len()]);
        }
        fn rdram_write(&mut self, addr: u32, src: &[u8]) {
            self.write_bytes(addr & 0x00FF_FFFF, src);
        }
        fn emit_rdp(&mut self, words: &[u64]) {
            self.rdp_cmds.push(words.to_vec());
        }
        fn rdp_full_sync(&mut self) {}
    }

    /// A display list at address 0 with its data at `DATA`, for GBI 1 or GBI 2.
    struct List {
        bus: MockBus,
        gbi2: bool,
        pc: u32,
        data: u32,
    }

    /// Position, texture coordinates, and colour or normal with alpha.
    type RawVertex = ([i16; 3], [i16; 2], [u8; 4]);

    impl List {
        fn new(gbi2: bool) -> Self {
            Self { bus: MockBus::new(), gbi2, pc: 0, data: DATA }
        }

        /// The state for the tests: smooth shading and depth, `x` and `y` in pixels from the middle.
        fn flat(gbi2: bool) -> Self {
            let mut l = Self::new(gbi2);
            l.geometry_mode(F3D_ZBUFFER | F3D_SHADE | F3D_SHADING_SMOOTH);
            l.viewport();
            l.matrix(&[[ONE, 0, 0, 0], [0, ONE, 0, 0], [0, 0, ONE, 0], [0, 0, 0, ONE]], false);
            l.matrix(&[[409, 0, 0, 0], [0, 546, 0, 0], [0, 0, 64, 0], [0, 0, 0, ONE]], true);
            l
        }

        fn command(&mut self, w: u64) {
            self.bus.write_bytes(self.pc, &w.to_be_bytes());
            self.pc += 8;
        }

        fn put(&mut self, bytes: &[u8]) -> u64 {
            let at = self.data;
            self.bus.write_bytes(at, bytes);
            self.data += (bytes.len() as u32 + 7) & !7;
            u64::from(at)
        }

        fn matrix(&mut self, m: &[[i32; 4]; 4], projection: bool) {
            let halves = [16, 0].map(|shift| m.as_flattened().iter().map(move |v| v >> shift));
            let bytes: Vec<u8> =
                halves.into_iter().flatten().flat_map(|v| (v as i16).to_be_bytes()).collect();
            let at = self.put(&bytes);
            self.command(
                match (self.gbi2, projection) {
                    (true, true) => 0xDA38_0007_0000_0000,
                    (true, false) => 0xDA38_0003_0000_0000,
                    (false, true) => 0x0103_0040_0000_0000,
                    (false, false) => 0x0102_0040_0000_0000,
                } | at,
            );
        }

        fn viewport(&mut self) {
            let vp = [640i16, 480, 511, 0, 640, 480, 511, 0];
            let at = self.put(&vp.map(i16::to_be_bytes).concat());
            self.command(if self.gbi2 { 0xDC08_0008 } else { 0x0380_0010 } << 32 | at);
        }

        fn geometry_mode(&mut self, set: u32) {
            // The shading bits have other places in GBI 2, and `G_SHADING_SMOOTH` is bit 21.
            if self.gbi2 {
                let moved = set & !F3D_SHADING_SMOOTH
                    | if set & F3D_SHADING_SMOOTH == 0 { 0 } else { 0x20_0000 };
                self.command(0xD900_0000 << 32 | u64::from(moved));
            } else {
                self.command(0xB600_0000 << 32 | 0xFFFF_FFFF);
                self.command(0xB700_0000 << 32 | u64::from(set));
            }
        }

        fn move_word(&mut self, index: u32, offset: u32, value: u32) {
            let head = if self.gbi2 {
                0xDB00_0000 | index << 16 | offset
            } else {
                0xBC00_0000 | offset << 8 | index
            };
            self.command(u64::from(head) << 32 | u64::from(value));
        }

        fn vertices(&mut self, v: &[RawVertex]) {
            let mut bytes = Vec::new();
            for (pos, st, rgba) in v {
                for half in [pos[0], pos[1], pos[2], 0, st[0], st[1]] {
                    bytes.extend(half.to_be_bytes());
                }
                bytes.extend(rgba);
            }
            let (at, n) = (self.put(&bytes), v.len() as u64);
            self.command(if self.gbi2 {
                (0x0100_0000 | n << 12 | n << 1) << 32 | at
            } else {
                (0x0400_0000 | n << 10 | (n * 16 - 1)) << 32 | at
            });
        }

        fn triangle(&mut self, [a, b, c]: [u64; 3]) {
            let corners = a << 17 | b << 9 | c << 1;
            self.command(if self.gbi2 {
                (0x0500_0000 | corners) << 32
            } else {
                0xBF00_0000 << 32 | corners
            });
        }

        fn task(&mut self) -> OsTask {
            self.command(if self.gbi2 { 0xDF00_0000 } else { 0xB800_0000 } << 32);
            OsTask { task_type: 1, data_ptr: 0, data_size: self.pc, ..OsTask::default() }
        }

        /// Runs the list with the arithmetic of `arith`, and returns the RDP commands.
        fn run_with(mut self, arith: Arith, opts: DlOpts) -> Vec<Vec<u64>> {
            self.draw(arith, opts);
            self.bus.rdp_cmds
        }

        /// The state that the list leaves.
        fn state(mut self, arith: Arith) -> GfxState {
            self.draw(arith, DlOpts::default())
        }

        fn draw(&mut self, arith: Arith, opts: DlOpts) -> GfxState {
            let task = self.task();
            let gbi = if self.gbi2 { Gbi::F3dex2 } else { Gbi::F3dex };
            let variant = Variant { gbi, arith, opts, s2dex: None, lines: false };
            let mut st = GfxState::default();
            assert!(st.run_dl(&task, variant, &mut self.bus, &mut HleCounts::default()));
            st
        }

        /// Runs the list as the microcode `kind`.
        fn run_as(mut self, kind: UcodeKind) -> Vec<Vec<u64>> {
            let task = self.task();
            let mut st = GfxState::default();
            assert!(run(&mut st, kind, &task, &mut self.bus, &mut HleCounts::default()));
            self.bus.rdp_cmds
        }

        fn run(self, arith: Arith) -> Vec<Vec<u64>> {
            self.run_with(arith, DlOpts::default())
        }
    }

    const FAMILIES: [Arith; 5] = [
        Arith::Gbi1,
        Arith::Gbi2(Gbi2Rev::V203),
        Arith::Gbi2(Gbi2Rev::V205),
        Arith::Gbi2(Gbi2Rev::V207),
        Arith::Gbi2(Gbi2Rev::V208),
    ];

    /// Top, middle and bottom of each triangle, in quarter lines.
    fn heights(cmds: &[Vec<u64>]) -> Vec<[i32; 3]> {
        let field = |w: u64, shift: u32| ((((w >> shift) & 0x3FFF) as i32) << 18) >> 18;
        cmds.iter()
            .filter(|c| matches!(c[0] >> 56, 0xC8..=0xCF))
            .map(|c| [field(c[0], 0), field(c[0], 16), field(c[0], 32)])
            .collect()
    }

    /// The bits of a shaded, textured triangle with depth that mean something to the RDP.
    fn meaningful(cmd: &[u64]) -> Vec<u64> {
        let padded = |i: usize| matches!(i, 12..=19);
        cmd.iter().enumerate().map(|(i, w)| if padded(i) { w & !0xFFFF } else { *w }).collect()
    }

    /// What the microcodes themselves gave for the list below, on the LLE RSP.
    const GBI1_WORDS: [u64; 22] = [
        0xCF80_0289_0230_0127,
        0x00D5_4000_FFFB_EECE,
        0x00AC_EBEE_FFFF_7018,
        0x00AC_09F2_0000_9D6D,
        0x00C5_00FF_0086_0000,
        0x0000_0000_0000_0000,
        0x6825_AD90_BA95_8000,
        0xE619_339A_387F_0000,
        0xFFFE_FFFF_FFFF_0000,
        0xFFFF_FFFF_FFFF_0000,
        0xCA7A_C340_B1E4_0000,
        0x4BD3_E042_D1A7_0000,
        0x005D_0331_3B45_0000,
        0x0017_FFFD_FFDE_0000,
        0x76CC_CFFC_E03B_0000,
        0x6046_846F_3025_0000,
        0xFFFE_FFF6_000D_0000,
        0x000C_FFF5_FFFA_0000,
        0xF3FB_D623_8C31_0000,
        0x17F2_70DE_8A72_0000,
        0x4469_C9C0_0014_AEC0,
        0xFFF7_EF00_0003_8F60,
    ];
    const V203_WORDS: [u64; 22] = [
        0xCF80_0289_0230_0127,
        0x00D5_4000_FFFB_EEE5,
        0x00AC_EBDB_FFFF_7031,
        0x00AC_09EE_0000_9D6D,
        0x00C5_00FF_0086_0000,
        0x0000_0000_0000_0000,
        0x6813_AD8C_BA8F_8000,
        0xE618_3399_387F_0000,
        0xFFFE_FFFF_FFFF_0000,
        0xFFFF_FFFF_FFFF_0000,
        0xCA91_C345_B1EB_0000,
        0x4BD3_E042_D1A8_0000,
        0x005D_0332_3B49_0000,
        0x0017_FFFD_FFDE_0000,
        0x7A97_0062_62B9_0000,
        0x617F_844D_2EAD_0000,
        0xFFFE_FFF6_000D_0000,
        0x000C_FFF5_FFFA_0000,
        0xF636_D567_88D3_0000,
        0x1894_704C_898E_0000,
        0x4469_C840_0014_AEE0,
        0xFFF7_F100_0003_8F80,
    ];
    const V208_WORDS: [u64; 22] = [
        0xCF80_0289_0230_0127,
        0x00D5_4000_FFFB_EECE,
        0x00AC_EBEE_FFFF_7018,
        0x00AC_09F2_0000_9D6D,
        0x00C5_00FF_0086_0000,
        0x0000_0000_0000_0000,
        0x6823_AD90_BA94_8000,
        0xE618_3399_387F_0000,
        0xFFFE_FFFF_FFFF_0000,
        0xFFFF_FFFF_FFFF_0000,
        0xCA7B_C340_B1E5_0000,
        0x4BD3_E042_D1A8_0000,
        0x005D_0332_3B49_0000,
        0x0017_FFFD_FFDE_0000,
        0x7C4E_0034_603F_0000,
        0x617F_844D_2EAD_0000,
        0xFFFE_FFF6_000D_0000,
        0x000C_FFF5_FFFA_0000,
        0xF3ED_D5A5_8C21_0000,
        0x1894_704C_898E_0000,
        0x4469_C9C0_0014_AEE0,
        0xFFF7_EF00_0003_8F80,
    ];

    #[test]
    fn a_lit_fogged_textured_triangle_has_the_words_of_the_microcode() {
        for (arith, words) in [
            (Arith::Gbi1, GBI1_WORDS),
            (Arith::Gbi2(Gbi2Rev::V203), V203_WORDS),
            (Arith::Gbi2(Gbi2Rev::V205), V203_WORDS),
            (Arith::Gbi2(Gbi2Rev::V208), V208_WORDS),
        ] {
            let gbi2 = arith != Arith::Gbi1;
            let mut l = List::flat(gbi2);
            l.geometry_mode(F3D_ZBUFFER | F3D_SHADE | F3D_SHADING_SMOOTH | F3D_LIGHTING | F3D_FOG);
            l.matrix(&[[409, 0, 0, 0], [0, 546, 0, 0], [0, 0, 64, 100], [0, 0, 0, ONE]], true);
            l.matrix(
                &[
                    [60000, 9000, -3000, 0],
                    [-9000, 60000, 2000, 0],
                    [3000, -2000, 60000, 0],
                    [0, 0, 0, ONE],
                ],
                false,
            );
            l.command(if gbi2 { 0xD700_0002 } else { 0xBB00_0001 } << 32 | 0x8000_4000);
            l.move_word(8, 0, 0x2000_F000);
            let light = l.put(&[200, 100, 50, 0, 200, 100, 50, 0, 40, 50, 100, 0, 0, 0, 0, 0]);
            let ambient = l.put(&[20, 200, 90, 0, 20, 200, 90, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            if gbi2 {
                l.move_word(2, 0, 24);
                l.command(0xDC08_060A << 32 | light);
                l.command(0xDC08_090A << 32 | ambient);
            } else {
                l.move_word(2, 0, 0x8000_0040);
                l.command(0x0386_0010 << 32 | light);
                l.command(0x0388_0010 << 32 | ambient);
            }
            l.vertices(&[
                ([-50, -40, 30], [0, 0], [0x7F, 0, 0, 0xFF]),
                ([60, -30, 200], [9000, 100], [0, 0x40, 0x60, 0xFF]),
                ([20, 57, 90], [400, 7000], [0x10, 0x20, 0x70, 0xFF]),
            ]);
            l.triangle([0, 1, 2]);
            let cmds = l.run(arith);
            assert_eq!(cmds.len(), 1);
            assert_eq!(meaningful(&cmds[0]), words, "{arith:?}");
        }
    }

    #[test]
    fn a_clipped_triangle_is_cut_into_the_pieces_of_its_microcode() {
        let pieces = |arith: Arith| {
            let mut l = List::flat(arith != Arith::Gbi1);
            for (offset, ratio) in [(4, 1i16), (12, 1), (20, -1), (28, -1)] {
                l.move_word(4, offset, u32::from(ratio as u16));
            }
            l.vertices(&[
                ([-250, -40, 30], [0, 0], [255; 4]),
                ([260, -30, 200], [0, 0], [255; 4]),
                ([20, 190, 90], [0, 0], [255; 4]),
            ]);
            l.triangle([0, 1, 2]);
            heights(&l.run(arith))
        };
        assert_eq!(
            pieces(Arith::Gbi1),
            [[-1, -1, 334], [-1, 234, 334], [234, 334, 607], [334, 607, 632]]
        );
        assert_eq!(
            pieces(Arith::Gbi2(Gbi2Rev::V203)),
            [[0, 0, 234], [0, 234, 607], [0, 607, 632], [0, 334, 632]]
        );
        for rev in [Gbi2Rev::V205, Gbi2Rev::V207, Gbi2Rev::V208] {
            assert_eq!(
                pieces(Arith::Gbi2(rev)),
                [[0, 0, 334], [0, 334, 632], [0, 607, 632], [0, 234, 607]]
            );
        }
    }

    #[test]
    fn the_second_triangle_of_a_pair_is_drawn_first() {
        for arith in FAMILIES {
            let gbi2 = arith != Arith::Gbi1;
            let mut l = List::flat(gbi2);
            l.vertices(&[
                ([0, 0, 0], [0, 0], [255; 4]),
                ([20, 0, 0], [0, 0], [255; 4]),
                ([0, 20, 0], [0, 0], [255; 4]),
                ([0, -20, 0], [0, 0], [255; 4]),
            ]);
            let head = if gbi2 { 0x0600_0204u64 } else { 0xB100_0204 };
            l.command(head << 32 | 0x0000_0602);
            let tops: Vec<i32> = heights(&l.run(arith)).iter().map(|h| h[0] / 40).collect();
            assert_eq!(tops, [12, 10], "{arith:?}");
        }
    }

    #[test]
    fn only_early_f3dex_draws_a_quadrangle_and_splits_it_along_the_flatter_diagonal() {
        let quad = |early: bool| {
            let mut l = List::flat(false);
            l.vertices(&[
                ([0, 0, 0], [0, 0], [255; 4]),
                ([30, 5, 0], [0, 0], [255; 4]),
                ([30, 40, 0], [0, 0], [255; 4]),
                ([0, 10, 0], [0, 0], [255; 4]),
            ]);
            l.command(0xB500_0000 << 32 | 0x0002_0406);
            heights(&l.run_with(Arith::Gbi1, DlOpts { early, ..DlOpts::default() }))
        };
        assert_eq!(quad(true).len(), 2);
        assert!(quad(false).is_empty());
        // The corners b and d are 5 lines apart, a and c 40: the cut goes from b to d.
        assert!(quad(true).iter().all(|h| h.contains(&460) && h.contains(&440)));
    }

    #[test]
    fn a_quadrangle_of_equal_diagonals_is_cut_between_b_and_d_or_in_wave_race_a_and_c() {
        let bytes: Vec<u8> = [[0i16, 0], [0, 10], [40, 40], [40, 50]]
            .iter()
            .flat_map(|[x, y]| [*x, *y, 0, 0, 0, 0, -1, -1])
            .flat_map(i16::to_be_bytes)
            .collect();
        let quad = |kind: UcodeKind, vertices: u64, corners: u64| {
            let mut l = List::flat(false);
            let at = l.put(&bytes);
            l.command((0x0400_0000 | vertices | 63) << 32 | at);
            l.command(0xB500_0000 << 32 | corners);
            heights(&l.run_as(kind))
        };
        let early = quad(UcodeKind::GfxF3dexEarly, 4 << 10, 0x0002_0406);
        assert_eq!(early, [[280, 320, 440], [280, 440, 480]]);
        let wave_race = quad(UcodeKind::GfxF3dWrus, 4 << 9, 0x0005_0A0F);
        assert_eq!(wave_race, [[280, 320, 480], [320, 440, 480]]);
    }

    #[test]
    fn wave_race_culls_no_fronts() {
        let drawn = |cull: u32, order: u64| {
            let mut l = List::flat(false);
            let corners = [[0i16, 0], [0, 40], [40, 0]].map(|[x, y]| [x, y, 0, 0, 0, 0, -1, -1]);
            let at =
                l.put(&corners.concat().iter().flat_map(|h| h.to_be_bytes()).collect::<Vec<_>>());
            l.command((0x0400_0000 | 3 << 9 | 47) << 32 | at);
            l.geometry_mode(cull);
            l.command(0xBF00_0000 << 32 | order);
            l.run_as(UcodeKind::GfxF3dWrus).len()
        };
        let orders = [0x0000_050A, 0x0000_0A05];
        assert_eq!(orders.map(|o| drawn(F3D_CULL_FRONT, o)), [1, 1]);
        assert_eq!(orders.map(|o| drawn(F3D_CULL_BACK, o)).iter().sum::<usize>(), 1);
    }

    #[test]
    fn the_perspective_scale_changes_no_position_but_the_size_of_w() {
        for arith in FAMILIES {
            let st = [0xFFFFu16, 0x4000].map(|scale| {
                let mut l = List::flat(arith != Arith::Gbi1);
                l.move_word(0x0E, 0, u32::from(scale));
                l.vertices(&[([40, 30, 0], [0, 0], [255; 4])]);
                let st = l.state(arith);
                st.vtx[0]
            });
            assert!((st[0].x - st[1].x).abs() <= 1 && (st[0].y - st[1].y).abs() <= 1);
            assert_eq!(st[0].w, 0xFFFF);
            assert_eq!(st[1].w, 0x4000);
        }
    }

    #[test]
    fn a_light_keeps_its_length_under_a_scaled_matrix() {
        // A turn about Y with three times the depth.
        let mv =
            Mtx([[64103, 0, 13625, 0], [0, ONE, 0, 0], [-40875, 0, 192_309, 0], [0, 0, 0, ONE]]);
        assert_eq!(dir_to_model(&mv, [0, 127, 0], Arith::Gbi1), [0, 127, 0]);
        let d = dir_to_model(&mv, [127, 0, 0], Arith::Gbi1);
        assert_eq!(d, [107, 0, -69]);
    }

    #[test]
    fn a_direction_under_a_small_matrix_is_as_long_as_the_microcode_makes_it() {
        let small = Mtx([[-337, 362, -276, 0], [-467, 155, 32, 0], [313, -297, 336, 0], [0; 4]]);
        let dir = |arith| dir_to_model(&small, [111, -30, 45], arith);
        assert_eq!(dir(Arith::Gbi1), [-119, -108, 113]);
        assert_eq!(dir(Arith::Gbi2(Gbi2Rev::V208)), [-119, -108, 114]);
    }

    fn normals(arith: Arith, mode: u32, normals: &[[i8; 3]]) -> Vec<Vertex> {
        let mut l = List::flat(arith != Arith::Gbi1);
        l.geometry_mode(F3D_LIGHTING | mode);
        if l.gbi2 {
            l.move_word(2, 0, 24); // without a light the RSP does not end such a list
        }
        let v: Vec<RawVertex> = normals
            .iter()
            .map(|n| ([0; 3], [0; 2], [n[0] as u8, n[1] as u8, n[2] as u8, 255]))
            .collect();
        l.vertices(&v);
        let st = l.state(arith);
        st.vtx[..normals.len()].to_vec()
    }

    #[test]
    fn perfect_dark_takes_the_colours_of_its_short_vertices_from_a_table() {
        let mut l = List::flat(false);
        let colours = l.put(&[[1u8, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]].concat());
        let corners = [[0i16, 0, 0, 0x108], [0, 40, 0, 0x100], [40, 0, 0, 0x104]];
        let bytes: Vec<u8> = corners
            .iter()
            .flat_map(|[x, y, z, colour]| [*x, *y, *z, *colour, 64, 96])
            .flat_map(i16::to_be_bytes)
            .collect();
        let at = l.put(&bytes);
        l.command((0x0700_0000 | 8 << 16 | 12) << 32 | colours);
        l.command((0x0400_0000 | 2 << 20 | 36) << 32 | at);
        l.command(0xB100_0002 << 32 | 0x10);
        let task = l.task();
        let mut st = GfxState::default();
        assert!(run(
            &mut st,
            UcodeKind::GfxF3dPerfectDark,
            &task,
            &mut l.bus,
            &mut HleCounts::default()
        ));
        let v = &st.vtx[..3];
        assert_eq!(
            [v[0].rgba, v[1].rgba, v[2].rgba],
            [[9, 10, 11, 12], [1, 2, 3, 4], [5, 6, 7, 8]]
        );
        assert_eq!([v[0].x, v[1].y, v[2].x], [640, 320, 799]);
        assert_eq!(l.bus.rdp_cmds.len(), 1);
    }

    /// A vertex of Diddy Kong Racing.
    fn short_vertex(x: i16, y: i16, z: i16) -> Vec<u8> {
        [&[x, y, z].map(i16::to_be_bytes).concat()[..], &[1, 2, 3, 4]].concat()
    }

    /// A triangle of Diddy Kong Racing, with texture coordinates of its own.
    fn own_triangle(flags: u8, corners: [u8; 3]) -> Vec<u8> {
        let st = [0i16, 0, 32, 0, 0, 32].map(i16::to_be_bytes).concat();
        [&[flags][..], &corners, &st].concat()
    }

    #[test]
    fn a_triangle_of_diddy_kong_racing_shows_its_back_when_its_flag_says_so() {
        for (corners, flags, drawn) in
            [([0, 1, 2], 0, 1), ([0, 2, 1], 0, 0), ([0, 1, 2], 0x40, 1), ([0, 2, 1], 0x40, 1)]
        {
            let mut l = List::flat(false);
            let v = [(0, 0), (40, 0), (0, 40)].map(|(x, y)| short_vertex(x, y, 0)).concat();
            let at = l.put(&v);
            l.command((0x0400_0000 | 2 << 19) << 32 | at);
            let at = l.put(&own_triangle(flags, corners));
            l.command(0x0501_0010 << 32 | at);
            let cmds = l.run_as(UcodeKind::GfxF3dDiddy);
            assert_eq!(heights(&cmds).len(), drawn, "{corners:?} {flags:x}");
        }
    }

    #[test]
    fn a_sprite_of_diddy_kong_racing_stands_around_its_first_vertex() {
        let mut l = List::flat(false);
        let at = l.put(&short_vertex(20, 10, 0));
        l.command(0x0400_0000 << 32 | at);
        l.move_word(2, 0, 1);
        let at = l.put(&[short_vertex(0, 0, 0), short_vertex(40, 0, 0)].concat());
        l.command((0x0401_0000 | 1 << 19) << 32 | at);
        let task = l.task();
        let mut st = GfxState::default();
        let kind = UcodeKind::GfxF3dDiddy;
        assert!(run(&mut st, kind, &task, &mut l.bus, &mut HleCounts::default()));
        // The sum has a `w` of 2, which halves the distance from the middle of the screen.
        assert_eq!(st.vtx[1].clip, st.vtx[0].clip.map(|c| c + if c == ONE { ONE } else { 0 }));
        assert_eq!(st.vtx[2].clip[0] - st.vtx[1].clip[0], 40 * 409);
    }

    #[test]
    fn a_display_list_of_diddy_kong_racing_ends_after_its_number_of_commands() {
        let mut l = List::flat(false);
        let full_sync = 0xE900_0000_0000_0000u64;
        let at = l.put(&[full_sync, full_sync, full_sync].map(u64::to_be_bytes).concat());
        l.command((0x0700_0000 | 2 << 16 | 16) << 32 | at);
        l.command(0xE700_0000 << 32);
        let ops: Vec<u64> = l.run_as(UcodeKind::GfxF3dDiddy).iter().map(|c| c[0] >> 56).collect();
        assert_eq!(ops, [0xE9, 0xE9, 0xE7]);
    }

    #[test]
    fn jet_force_gemini_counts_addresses_from_bases_and_joins_matrices_with_the_first() {
        let mut l = List::new(false);
        l.viewport();
        let scale = |x: i32, w: i32| {
            let m = [[x, 0, 0, 0], [0, ONE, 0, 0], [0, 0, ONE, 0], [0, 0, 0, w]];
            let halves = [16, 0].map(|shift| m.map(|r| r.map(|v| (v >> shift) as i16)));
            halves.as_flattened().as_flattened().iter().flat_map(|v| v.to_be_bytes()).collect()
        };
        let (first, second): (Vec<u8>, Vec<u8>) = (scale(2 * ONE, 160 * ONE), scale(3 * ONE, ONE));
        let base = l.put(&first);
        l.put(&second);
        let v = l.put(&short_vertex(5, 0, 0));
        l.command(0x0100_0040 << 32 | base);
        l.command((0xBF00_0000 | base) << 32 | v);
        l.command(0x0181_0040 << 32 | 64);
        l.command((0x0400_0000 | 1 << 19 | 7 << 9 | 8) << 32);
        let task = l.task();
        let mut st = GfxState::default();
        let kind = UcodeKind::GfxF3dJet;
        assert!(run(&mut st, kind, &task, &mut l.bus, &mut HleCounts::default()));
        assert_eq!(st.vtx[7].clip, [30 * ONE, 0, 0, 160 * ONE]);
        assert_eq!(st.vtx[8].clip, [0; 4]);
    }

    #[test]
    fn a_triangle_that_only_touches_an_edge_from_outside_is_dropped_unless_rej() {
        let touching = [
            [[-10, 0, 0], [-10, 5, 0], [-15, 0, 0]],
            [[10, 0, 0], [10, 5, 0], [15, 0, 0]],
            [[0, -10, 0], [5, -10, 0], [0, -15, 0]],
            [[0, 10, 0], [5, 10, 0], [0, 15, 0]],
        ];
        for pos in touching {
            for gbi in [Gbi::Fast3D, Gbi::F3dex, Gbi::F3dex2] {
                let drawn = draw(gbi, DlOpts::default(), F3D_SHADE, Some(2), pos);
                assert_eq!(drawn, 0, "{gbi:?} {pos:?}");
            }
            assert_eq!(draw(Gbi::F3dex2, REJ, F3D_SHADE, Some(2), pos), 1, "{pos:?}");
        }
        let into = [[-10, 0, 0], [-9, 5, 0], [-15, 0, 0]];
        assert_eq!(draw(Gbi::F3dex, DlOpts::default(), F3D_SHADE, Some(2), into), 1);
    }

    /// The kinds that drop triangles outside their box, and whether they are of GBI 2.
    const REJECTING: [(UcodeKind, bool); 5] = [
        (UcodeKind::GfxF3dexRej, false),
        (UcodeKind::GfxF3dlpRej, false),
        (UcodeKind::GfxF3dex2Rej(Gbi2Rev::V205), true),
        (UcodeKind::GfxF3dlx2Rej(Gbi2Rev::V208), true),
        (UcodeKind::GfxF3dflx2Rej(Gbi2Rev::V203), true),
    ];

    /// `G_MODIFYVTX`, which gives a vertex of the last load one field.
    fn modify(l: &mut List, vertex: u64, field: u64, value: u64) {
        let op = if l.gbi2 { 0x02 } else { 0xB2 };
        l.command((op << 24 | field << 16 | (vertex * 2)) << 32 | value);
    }

    #[test]
    fn a_rej_microcode_draws_what_is_outside_once_the_game_places_it_and_at_the_largest_depth() {
        for (kind, gbi2) in REJECTING {
            let drawn = |placed: bool, depth: Option<u64>| {
                let mut l = List::flat(gbi2);
                l.vertices(&[
                    ([0, 60, 100], [0; 2], [255; 4]),
                    ([-5000, 60, 100], [0; 2], [255; 4]),
                    ([0, -68, 100], [0; 2], [255; 4]),
                ]);
                if placed {
                    modify(&mut l, 1, 0x18, 0x0180_00F0);
                }
                if let Some(depth) = depth {
                    modify(&mut l, 1, 0x1C, depth);
                }
                l.triangle([0, 1, 2]);
                let sent = l.run_as(kind);
                // The depth is in the last two words. It starts at the highest corner, the second.
                sent.first().map(|t| (t[t.len() - 2] >> 32) as u32)
            };
            let largest = if gbi2 { 0x7FFF_FFE0 } else { 0xFFFC_A020 };
            assert_eq!(drawn(false, None), None, "{kind:?}");
            assert_eq!(drawn(false, Some(0x0100_0000)), None, "{kind:?}");
            assert_eq!(drawn(true, None), Some(largest), "{kind:?}");
            assert_eq!(drawn(true, Some(0x0100_0000)), Some(0x2000_0000), "{kind:?}");
        }
    }

    #[test]
    fn a_depth_that_the_game_sets_is_taken_times_32_and_each_family_limits_it_in_its_way() {
        let (gbi1, gbi2) = (Arith::Gbi1, Arith::Gbi2(Gbi2Rev::V208));
        for (z, limited, run_over, cut) in [
            (0x0000_1234u32, 0x0002_4680u32, 0x0002_4680u32, 0x0002_4680u32),
            (0x03FF_8000, 0x7FF0_0000, 0x7FF0_0000, 0x7FF0_0000),
            (0x0400_1234, 0x7FFF_FFFF, 0x8002_4680, 0x7FFF_4680),
            (0x7FFF_1234, 0x7FFF_FFFF, 0xFFE2_4680, 0x7FFF_4680),
            (0xFFFF_0000, 0xFFE0_0000, 0xFFE0_0000, 0xFFE0_0000),
            (0x8000_0800, 0x8000_0000, 0x0001_0000, 0x8000_0000),
        ] {
            let depth = |arith, rejects| modified_depth(z as i32, arith, rejects) as u32;
            assert_eq!(depth(gbi1, false), limited, "{z:x}");
            assert_eq!(depth(gbi1, true), run_over, "{z:x}");
            assert_eq!(depth(gbi2, false), cut, "{z:x}");
            assert_eq!(depth(gbi2, true), cut, "{z:x}");
        }
    }

    #[test]
    fn a_task_starts_without_matrices_and_viewport() {
        // Which of the model's matrix, the projection and the viewport a list sets.
        let drawn = |gbi2, set: [bool; 3]| {
            let mut l = List::new(gbi2);
            l.geometry_mode(F3D_SHADE);
            if set[0] {
                l.matrix(&[[ONE, 0, 0, 0], [0, ONE, 0, 0], [0, 0, ONE, 0], [0, 0, 0, ONE]], false);
            }
            if set[1] {
                l.matrix(&[[409, 0, 0, 0], [0, 546, 0, 0], [0, 0, 64, 0], [0, 0, 0, ONE]], true);
            }
            if set[2] {
                l.viewport();
            }
            let corner = |x, y| ([x, y, 0], [0; 2], [255; 4]);
            l.vertices(&[corner(0, 60), corner(-64, 60), corner(0, -68)]);
            l.triangle([0, 1, 2]);
            l.run_as(if gbi2 { UcodeKind::GfxF3dex2(Gbi2Rev::V208) } else { UcodeKind::GfxF3dex })
                .len()
        };
        for gbi2 in [false, true] {
            assert_eq!(drawn(gbi2, [true; 3]), 1);
            for left_out in 0..3 {
                let set = std::array::from_fn(|i| i != left_out);
                assert_eq!(drawn(gbi2, set), 0, "GBI 2 {gbi2}, without {left_out}");
            }
        }
    }

    #[test]
    fn only_gbi_2_and_s2dex_change_parts_of_other_modes_that_were_sent_whole() {
        let (kept, start) = (0xEF12_3456_89AB_CDE1u64, 0xEF08_0CFF_0000_0001u64);
        for (kind, gbi2, expected) in [
            (UcodeKind::GfxFast3D, false, start),
            (UcodeKind::GfxF3dex, false, start),
            (UcodeKind::GfxS2dex(s2dex::Rev::V1_03), false, kept),
            (UcodeKind::GfxS2dex(s2dex::Rev::V1_06), false, kept),
            (UcodeKind::GfxF3dex2(Gbi2Rev::V208), true, kept),
        ] {
            let mut l = List::new(gbi2);
            l.command(0xEF12_3456_89AB_CDE0);
            l.command(if gbi2 { 0xE200_1E01 } else { 0xB900_0002 } << 32 | 1);
            assert_eq!(l.run_as(kind), [[0xEF12_3456_89AB_CDE0], [expected]], "{kind:?}");
        }
    }

    #[test]
    fn a_sprite_that_the_rdp_copies_has_its_last_pixel_inside_and_steps_four_texels() {
        // Measured on the exact RSP with S2DEX 1.03, 1.06, 2.06 and 2.08.
        let object = [101u16, 1024, 2048, 0, 50, 700, 965, 0, 4, 3, 0x0201, 0x0510];
        let object: Vec<u8> = object.iter().flat_map(|half| half.to_be_bytes()).collect();
        let one = [0x2416_40E0_0006_4030, 0x0000_03C4_0400_FD44];
        let copied = [0x2416_00DC_0006_4030, 0x0000_03C4_1000_FD44];
        for (rev, gbi2) in
            [(s2dex::Rev::V1_03, false), (s2dex::Rev::V1_06, false), (s2dex::Rev::V2, true)]
        {
            for (cycle, expected) in [(0, one), (1, one), (2, copied), (3, copied)] {
                let mut l = List::new(gbi2);
                let at = l.put(&object);
                l.command(0xED00_0000_0050_03C0);
                l.command(if gbi2 { 0xE300_0A01 } else { 0xBA00_1402 } << 32 | cycle << 20);
                l.command(if gbi2 { 0x0100_0017 } else { 0x0300_0017 } << 32 | at);
                let sent = l.run_as(UcodeKind::GfxS2dex(rev));
                let rectangle = sent.iter().find(|c| c[0] >> 56 == 0x24);
                assert_eq!(rectangle.unwrap(), &expected, "{rev:?} cycle type {cycle}");
            }
        }
    }

    #[test]
    fn s2dex_sends_only_the_last_of_the_other_modes_that_follow_each_other() {
        let sent = |kind| {
            let mut l = List::new(false);
            l.command(0xB900_0002 << 32 | 2);
            l.command(0xBA00_0002 << 32 | 1);
            l.command(0xE700_0000 << 32);
            l.command(0xB900_0002 << 32 | 1);
            l.run_as(kind).concat()
        };
        let (pair, last) = (0xEF08_0CFD_0000_0002, 0xEF08_0CFD_0000_0001);
        assert_eq!(sent(UcodeKind::GfxS2dex(s2dex::Rev::V1_03)), [pair, 0xE700_0000 << 32, last]);
        let first = 0xEF08_0CFF_0000_0002;
        assert_eq!(sent(UcodeKind::GfxF3dex), [first, pair, 0xE700_0000 << 32, last]);
    }

    #[test]
    fn f3dex2_leaves_lighting_without_lights_to_the_exact_rsp_and_f3dflx_has_one_light() {
        let run_with_lights = |kind, count: u32| {
            let mut l = List::flat(true);
            l.geometry_mode(F3D_SHADE | F3D_LIGHTING);
            for slot in [2, 3] {
                let light = l.put(&[90, 80, 70, 0, 90, 80, 70, 0, 0, 0, 127, 0, 0, 0, 0, 0]);
                l.command((0xDC08_000A | ((slot * 3) << 8)) << 32 | light);
            }
            l.move_word(2, 0, count * 24);
            let corner = |x, y| ([x, y, 0], [0, 0], [0, 0, 127, 255]);
            l.vertices(&[corner(0, 0), corner(0, 40), corner(40, 0)]);
            l.triangle([0, 1, 2]);
            let task = l.task();
            let mut st = GfxState::default();
            let whole = run(&mut st, kind, &task, &mut l.bus, &mut HleCounts::default());
            whole.then(|| (st.vtx[0].rgba[0], l.bus.rdp_cmds.len()))
        };
        for rev in [Gbi2Rev::V203, Gbi2Rev::V205, Gbi2Rev::V208] {
            assert_eq!(run_with_lights(UcodeKind::GfxF3dex2(rev), 0), None, "{rev:?}");
            assert_eq!(run_with_lights(UcodeKind::GfxF3dex2(rev), 1), Some((178, 1)), "{rev:?}");
        }
        let f3dflx = UcodeKind::GfxF3dflx2Rej(Gbi2Rev::V203);
        for count in 0..3 {
            assert_eq!(run_with_lights(f3dflx, count), Some((179, 1)), "{count}");
        }
    }

    #[test]
    fn gbi_1_starts_with_one_black_light_and_a_red_ambient_light() {
        let lit = |count: Option<u32>, slot: Option<u64>| {
            let mut l = List::flat(false);
            l.geometry_mode(F3D_LIGHTING);
            if let Some(slot) = slot {
                let light = l.put(&[90, 80, 70, 0, 90, 80, 70, 0, 0, 0, 127, 0, 0, 0, 0, 0]);
                l.command((0x0386_0010 + (slot << 17)) << 32 | light);
            }
            if let Some(count) = count {
                l.move_word(2, 0, 0x8000_0000 + 32 * (count + 1));
            }
            l.vertices(&[([0; 3], [0; 2], [0, 0, 127, 255])]);
            let [r, g, b, _] = l.state(Arith::Gbi1).vtx[0].rgba;
            [r, g, b]
        };
        assert_eq!(lit(None, None), [255, 0, 0]);
        assert_eq!(lit(Some(1), None), [255, 0, 0]);
        assert_eq!(lit(Some(0), None), [0, 0, 0]);
        assert_eq!(lit(None, Some(0)), [255, 78, 68]);
        assert_eq!(lit(None, Some(1)), [90, 80, 70]);
        assert_eq!(lit(Some(0), Some(0)), [90, 80, 70]);
    }

    #[test]
    fn gbi_1_rounds_the_sum_of_the_lights_by_half_of_a_65536th() {
        let mut l = List::flat(false);
        l.geometry_mode(F3D_LIGHTING);
        let mut light = [0u8; 32]; // the light, and after it the ambient one
        light[..3].copy_from_slice(&[129; 3]);
        light[10] = 127;
        let at = l.put(&light);
        l.command(0x0386_0010 << 32 | at);
        l.command(0x0388_0010 << 32 | (at + 16));
        l.move_word(2, 0, 0x8000_0040);
        l.vertices(&[([0; 3], [0; 2], [0, 0, 64, 255])]);
        assert_eq!(l.state(Arith::Gbi1).vtx[0].rgba[0], 64); // of 63.996
    }

    #[test]
    fn without_look_at_vectors_gbi_1_takes_s_from_y_and_t_from_x() {
        let v = normals(Arith::Gbi1, F3D_TEXTURE_GEN, &[[0, 0, 120], [0, -119, 0], [120, 0, 0]]);
        // The ambient light is red until a game sets one.
        assert_eq!(v[0].rgba, [255, 0, 0, 255]);
        assert_eq!(v[0].st, [0x3FFF, 0x3FFF]);
        assert_eq!(v[1].st, [0x3FFF - 119 * 127, 0x3FFF]);
        assert_eq!(v[2].st, [0x3FFF, 0x3FFF + 120 * 127]);
    }

    #[test]
    fn without_look_at_vectors_gbi_2_gives_the_middle_of_the_texture() {
        let v = normals(Arith::Gbi2(Gbi2Rev::V208), F3D_TEXTURE_GEN, &[[90, -80, 10]]);
        assert_eq!(v[0].st, [0x3FFF, 0x3FFF]);
        // Alpha passes through the lighting, which loses one level at the top.
        assert_eq!(v[0].rgba[3], 254);
    }

    #[test]
    fn linear_texture_generation_rises_from_0_to_the_full_scale() {
        for arith in [Arith::Gbi1, Arith::Gbi2(Gbi2Rev::V208)] {
            let at = |cos| texgen_linear(cos, arith);
            assert!((-0x7FFF..0x7C00).step_by(0x100).all(|c| at(c) < at(c + 0x100)));
            assert_eq!(at(0), 0x4000);
            assert!(at(0x7FFF) >= 0x7FFD);
        }
        assert!(texgen_linear(-0x7FFF, Arith::Gbi2(Gbi2Rev::V208)).abs() <= 2);
    }

    #[test]
    fn up_to_2_04_linear_texture_generation_lacks_the_linear_part() {
        let at = |cos| texgen_linear(cos, Arith::Gbi2(Gbi2Rev::V203));
        for (cos, coord) in [(-0x8000, 17618), (0, 25192), (14984, 25916), (29904, 30950)] {
            assert!((at(cos) - coord).abs() <= 1, "{cos}: {}", at(cos));
        }
    }

    #[test]
    fn up_to_2_04_a_normal_that_is_too_long_is_not_lit() {
        let red = |rev, normal: [i8; 3]| {
            let mut l = List::flat(true);
            l.geometry_mode(F3D_LIGHTING);
            let light = l.put(&[255, 0, 0, 0, 255, 0, 0, 0, 73, 73, 73, 0, 0, 0, 0, 0]);
            let ambient = l.put(&[0; 16]);
            l.move_word(2, 0, 24);
            l.command(0xDC08_060A << 32 | light);
            l.command(0xDC08_090A << 32 | ambient);
            l.vertices(&[([0; 3], [0; 2], [normal[0] as u8, normal[1] as u8, normal[2] as u8, 0])]);
            let st = l.state(Arith::Gbi2(rev));
            st.vtx[0].rgba[0]
        };
        assert_eq!(red(Gbi2Rev::V203, [100; 3]), 0);
        assert!(red(Gbi2Rev::V203, [70; 3]) > 230);
        assert!(red(Gbi2Rev::V205, [100; 3]) > 250);
    }

    #[test]
    fn f3dflx_takes_the_alpha_of_a_lit_corner_from_its_table() {
        let kind = UcodeKind::GfxF3dflx2Rej(Gbi2Rev::V203);
        // What the microcode gave for a table that holds its own index.
        for (vector, normal, alpha) in [
            ([0x7F, 0, 0], [127, 0, 0], 191),
            ([0x7F, 0, 0], [73, 73, 73], 164),
            ([0x7F, 0, 0], [-127, 0, 0], 65),
            ([0, 0x7F00, 0], [73, 73, 73], 200),
            ([0, 0x7F00, 0], [0, -127, 0], 1),
        ] {
            let mut l = List::flat(true);
            l.geometry_mode(F3D_LIGHTING | F3D_TEXTURE_GEN);
            let table: Vec<u8> = (0..=255).collect();
            let table = l.put(&table);
            l.command(0xD622_C0FF << 32 | table);
            let mut look_at = [0u8; 16];
            for (at, half) in look_at[8..].chunks_mut(2).zip(vector) {
                at.copy_from_slice(&i16::to_be_bytes(half));
            }
            let look_at = l.put(&look_at);
            l.command(0xDC08_030A << 32 | look_at);
            let [x, y, z] = normal.map(|c: i8| c as u8);
            l.vertices(&[([0; 3], [640, 320], [x, y, z, 9])]);
            let task = l.task();
            let mut st = GfxState::default();
            assert!(run(&mut st, kind, &task, &mut l.bus, &mut HleCounts::default()));
            assert_eq!(st.vtx[0].rgba[3], alpha, "{vector:x?} {normal:?}");
            assert_eq!(st.vtx[0].st, [639, 319]);
        }
    }

    #[test]
    fn f3dexbg_draws_four_triangles_with_one_command() {
        let mut l = List::flat(true);
        // Each corner has its own height: number `i` is at line `120 - 10 * i`.
        let v: Vec<RawVertex> =
            (0..10).map(|i| ([i % 3 * 20, i * 10, 0], [0; 2], [255; 4])).collect();
        l.vertices(&v);
        l.command(0x1424_9907_C862_98E5); // (4,6,5) (6,7,5) (6,8,7) (8,9,7)
        let cmds = l.run_as(UcodeKind::GfxF3dexBgNoN);
        let lines: Vec<[i32; 3]> = heights(&cmds).iter().map(|h| h.map(|y| 12 - y / 40)).collect();
        assert_eq!(lines, [[6, 5, 4], [7, 6, 5], [8, 7, 6], [9, 8, 7]]);
    }

    #[test]
    fn with_flat_shading_only_gbi_2_keeps_the_alpha_smooth() {
        let slopes = |gbi2, kind| {
            let mut l = List::flat(gbi2);
            l.geometry_mode(F3D_SHADE);
            if gbi2 {
                l.command(0xD9DF_FFFF << 32);
            }
            let corner = |x, y, a| ([x, y, 0], [0; 2], [a, a, a, a]);
            l.vertices(&[corner(0, 0, 0), corner(40, 0, 80), corner(0, 40, 160)]);
            l.triangle([0, 1, 2]);
            let cmd = l.run_as(kind).remove(0);
            // Red and alpha of the change per pixel.
            [(cmd[5] >> 48) as i16, cmd[5] as i16]
        };
        assert_eq!(slopes(true, UcodeKind::GfxF3dex2(Gbi2Rev::V208)), [0, 2]);
        assert_eq!(slopes(true, UcodeKind::GfxF3dlx2Rej(Gbi2Rev::V208)), [0, 2]);
        assert_eq!(slopes(true, UcodeKind::GfxF3dflx2Rej(Gbi2Rev::V203)), [0, 0]);
        assert_eq!(slopes(false, UcodeKind::GfxF3dex), [0, 0]);
    }

    #[test]
    fn f3dflx_leaves_other_transfers_to_the_exact_rsp() {
        let mut l = List::flat(true);
        l.command(0xD600_00FF << 32);
        let task = l.task();
        let mut counts = HleCounts::default();
        let kind = UcodeKind::GfxF3dflx2Rej(Gbi2Rev::V203);
        assert!(!run(&mut GfxState::default(), kind, &task, &mut l.bus, &mut counts));
        assert!(l.bus.rdp_cmds.is_empty());
    }

    #[test]
    fn a_vertex_behind_the_camera_has_no_fog() {
        for arith in FAMILIES {
            let mut l = List::flat(arith != Arith::Gbi1);
            // w = -z, and the near plane is 100 units away.
            l.matrix(
                &[[ONE, 0, 0, 0], [0, ONE, 0, 0], [0, 0, -66195, -ONE], [0, 0, -201 * ONE, 0]],
                true,
            );
            l.geometry_mode(F3D_FOG | F3D_SHADE);
            l.move_word(0x0E, 0, 6);
            l.move_word(8, 0, (6400 << 16) | (-6144i16 as u16 as u32));
            l.vertices(&[
                ([0, 0, 100], [0, 0], [255; 4]),
                ([0, 0, 0], [0, 0], [255; 4]),
                ([0, 0, -500], [0, 0], [255; 4]),
                ([0, 0, -20000], [0, 0], [255; 4]),
            ]);
            let st = l.state(arith);
            let fog: Vec<u8> = st.vtx[..4].iter().map(|v| v.rgba[3]).collect();
            assert_eq!(fog[..3], [0, 0, 0], "{arith:?}");
            assert!(fog[3] >= 250, "{arith:?}: {fog:?}");
        }
    }

    #[test]
    fn goldeneye_tri4_emits_non_degenerate_triangles() {
        let mut l = List::flat(false);
        l.vertices(&[
            ([-10, -10, 0], [0, 0], [255; 4]),
            ([10, -10, 0], [0, 0], [255; 4]),
            ([10, 10, 0], [0, 0], [255; 4]),
            ([-10, 10, 0], [0, 0], [255; 4]),
        ]);
        // The vertex command of Fast3D counts otherwise.
        l.pc -= 8;
        l.command(0x0430_0040 << 32 | u64::from(l.data - 64));
        // (0,1,2) and (0,2,3), and two that are only a point.
        l.command(0xB100_0032_0000_2010);
        let task = l.task();
        let mut st = GfxState::default();
        assert!(run(
            &mut st,
            UcodeKind::GfxF3dGoldenEye,
            &task,
            &mut l.bus,
            &mut HleCounts::default()
        ));
        assert_eq!(heights(&l.bus.rdp_cmds).len(), 2);
    }

    /// Runs three vertices at `pos` (in clip units of `1 / 10`) through `draw_tri`.
    fn draw(gbi: Gbi, opts: DlOpts, mode: u32, ratio: Option<i32>, pos: [[i32; 3]; 3]) -> usize {
        let mut st = GfxState::default();
        st.reset_task(gbi, opts);
        if gbi == Gbi::F3dex2 {
            st.arith = Arith::Gbi2(Gbi2Rev::V208);
        }
        st.viewport = Viewport { scale: [640, 480, 511], trans: [640, 480, 511] };
        st.geometry_mode = mode;
        if let Some(r) = ratio {
            st.clip_ratio = r;
        }
        for (v, p) in st.vtx.iter_mut().zip(pos) {
            v.clip = [p[0] * ONE / 10, p[1] * ONE / 10, p[2] * ONE / 10, ONE];
            v.project(&st.viewport, st.persp_norm, st.arith);
            if opts.reject_mode {
                v.mark_outside(st.clip_ratio, &st.viewport, st.persp_norm, st.arith);
            }
        }
        st.draw_tri([0, 1, 2], 0, gbi, opts);
        st.pending_lens.len()
    }

    const REJ: DlOpts = DlOpts {
        no_near_clip: true,
        reject_mode: true,
        no_subpixel: true,
        early: false,
        alpha_table: false,
        conker: false,
        normal_table: false,
        makes_matrix: false,
        colour_table: false,
        low_precision: false,
        diddy: false,
        jet: false,
    };

    #[test]
    fn rej_ignores_front_culling_and_clip_ratios_start_as_their_gbi_has_them() {
        let mut st = GfxState::default();
        st.reset_task(Gbi::F3dex, DlOpts::default());
        assert_eq!(st.clip_ratio, 1);
        st.reset_task(Gbi::F3dex2, DlOpts::default());
        assert_eq!(st.clip_ratio, 2);
        // It reaches out of the screen, and stays in twice its size.
        let pos = [[-15, -15, 0], [15, -15, 0], [0, 15, 0]];
        assert_eq!(draw(Gbi::F3dex, REJ, F3D_CULL_FRONT | F3D_CULL_BACK, Some(2), pos), 1);
    }

    #[test]
    fn rej_drops_a_triangle_with_a_corner_outside_twice_the_screen() {
        let mode = F3D_SHADE;
        assert_eq!(draw(Gbi::F3dex, REJ, mode, None, [[-5, 12, 0], [5, 12, 0], [0, 18, 0]]), 1);
        assert_eq!(draw(Gbi::F3dex, REJ, mode, None, [[-5, 12, 0], [5, 12, 0], [0, 25, 0]]), 0);
    }

    #[test]
    fn in_gbi_2_the_box_of_rej_is_as_deep_as_it_is_wide() {
        let at = |z| [[-5, -5, 0], [5, -5, 0], [0, 5, z]];
        for (z, drawn) in [(-19, 1), (-21, 0), (19, 1), (21, 0)] {
            assert_eq!(draw(Gbi::F3dex2, REJ, F3D_SHADE, None, at(z)), drawn, "{z}");
        }
        for (z, drawn) in [(-21, 1), (9, 1), (11, 0)] {
            assert_eq!(draw(Gbi::F3dex, REJ, F3D_SHADE, None, at(z)), drawn, "{z}");
        }
    }

    /// Two triangles with their tops at lines 100 and 110, in one command.
    fn pair_of_triangles(kind: UcodeKind, gbi2: bool) -> Vec<Vec<u64>> {
        let mut l = List::flat(gbi2);
        let corner = |x, y| ([x, y, 0], [32, 32], [200, 100, 50, 255]);
        l.vertices(&[corner(0, 20), corner(20, 0), corner(0, 0), corner(20, 10)]);
        l.move_word(0x0E, 0, 0xFFFF);
        l.command(if gbi2 { 0xD700_0002 } else { 0xBB00_0001 } << 32 | 0xFFFF_FFFF);
        l.command(if gbi2 { 0x0600_0204_0004_0206 } else { 0xB100_0204_0004_0206 });
        l.run_as(kind)
    }

    #[test]
    fn rej_draws_the_first_triangle_of_a_pair_first_in_gbi_2_only() {
        let tops = |kind, gbi2| -> Vec<i32> {
            heights(&pair_of_triangles(kind, gbi2)).iter().map(|h| h[0] / 4).collect()
        };
        assert_eq!(tops(UcodeKind::GfxF3dex2Rej(Gbi2Rev::V208), true), [100, 110]);
        assert_eq!(tops(UcodeKind::GfxF3dex2(Gbi2Rev::V208), true), [110, 100]);
        assert_eq!(tops(UcodeKind::GfxF3dexRej, false), [110, 100]);
    }

    #[test]
    fn f3dlp_draws_textures_without_perspective_and_nothing_per_line() {
        let cmds = pair_of_triangles(UcodeKind::GfxF3dlpRej, false);
        assert_eq!(cmds.len(), 2);
        for cmd in cmds {
            // The upper halves of the changes per line, for shades and for `s`, `t` and `w`.
            assert_eq!([cmd[9], cmd[11], cmd[17], cmd[19]], [0; 4]);
            assert_eq!(cmd[12] & 0xFFFF_0000, 0x7FFF_0000);
            assert_eq!((cmd[12] >> 48, cmd[14] >> 48), (31, 0));
        }
    }

    #[test]
    fn f3dlx_rej_draws_textures_with_perspective_from_whole_numbers() {
        let cmds = pair_of_triangles(UcodeKind::GfxF3dexRej, false);
        assert_eq!(cmds.len(), 2);
        for cmd in cmds {
            // The changes of the shades per line, then `s`, `t` and `w` at the start.
            assert_eq!([cmd[9], cmd[11]], [0; 2]);
            assert_eq!(cmd[14], 0);
            // Texture coordinates lie at half of theirs, as in F3DEX2.
            assert_eq!(cmd[12], 0x000F_000F_3FFF_0000);
        }
    }

    #[test]
    fn rej_sends_shades_without_g_shade_in_gbi_1_only() {
        for (kind, gbi2, op) in [
            (UcodeKind::GfxF3dexRej, false, 0xCC),
            (UcodeKind::GfxF3dlpRej, false, 0xCC),
            (UcodeKind::GfxF3dex, false, 0xC8),
            (UcodeKind::GfxF3dex2Rej(Gbi2Rev::V208), true, 0xC8),
        ] {
            let mut l = List::flat(gbi2);
            l.geometry_mode(0);
            l.vertices(&[
                ([0, 0, 0], [0, 0], [9; 4]),
                ([0, 40, 0], [0, 0], [9; 4]),
                ([40, 0, 0], [0, 0], [9; 4]),
            ]);
            l.triangle([0, 1, 2]);
            assert_eq!(l.run_as(kind)[0][0] >> 56, op, "{kind:?}");
        }
    }

    #[test]
    fn f3dlp_has_80_vertices() {
        let mut l = List::flat(false);
        let mut bytes = [0; 48];
        (bytes[19], bytes[32 + 1]) = (40, 40); // the second is up by 40, and the third to the right
        let at = l.put(&bytes);
        l.command((0x0400_0000 | 154 << 16 | 3 << 10 | 47) << 32 | at);
        l.triangle([77, 78, 79]);
        assert_eq!(l.run_as(UcodeKind::GfxF3dlpRej).len(), 1);
    }

    #[test]
    fn goldeneye_spells_a_command_out_in_halves() {
        let mut l = List::flat(false);
        for (command, half) in [
            (0xB4u64, 0xC800_0010u64), // a triangle of four words
            (0xB2, 1),
            (0xB4, 2),
            (0xB2, 3),
            (0xB4, 4),
            (0xB2, 5),
            (0xB4, 6),
            (0xB3, 7),
        ] {
            l.command(command << 56 | half);
        }
        let words = [0xC800_0010 << 32 | 1, 2 << 32 | 3, 4 << 32 | 5, 6 << 32 | 7];
        assert_eq!(l.run_as(UcodeKind::GfxF3dGoldenEye), [words]);
    }

    #[test]
    fn whole_lines_are_the_nearest_ones() {
        let top = |y: i16| {
            let mut l = List::flat(false);
            l.matrix(&[[103, 0, 0, 0], [0, 137, 0, 0], [0, 0, 64, 0], [0, 0, 0, ONE]], true);
            let corner = |x, y| ([x, y, 0], [0; 2], [255; 4]);
            l.vertices(&[corner(0, -y), corner(80, -40), corner(0, -80)]);
            l.triangle([0, 1, 2]);
            heights(&l.run_as(UcodeKind::GfxF3dlx))[0][0]
        };
        assert_eq!([0, 1, 2, 5, 6].map(top), [480, 480, 484, 484, 488]);
    }

    #[test]
    fn f3dex2_clips_even_when_bit_23_is_zero() {
        let pos = [[-5, -5, 0], [5, -5, 0], [0, 5, 20]];
        let mode = F3D_ZBUFFER | F3D_SHADE;
        assert_eq!(draw(Gbi::F3dex2, DlOpts::default(), mode, None, pos), 2);
    }

    #[test]
    fn f3dlx_drops_a_triangle_inside_one_line() {
        let opts = DlOpts { no_near_clip: true, no_subpixel: true, ..DlOpts::default() };
        let run = |opts| {
            let mut st = GfxState::default();
            st.reset_task(Gbi::F3dex, opts);
            let corner = |x, y| Vertex { x, y, w: ONE, inv_w: ONE, ..Vertex::default() };
            for (v, c) in st.vtx.iter_mut().zip([(40, 42), (80, 43), (60, 45)]) {
                *v = corner(c.0, c.1);
                v.clip[3] = ONE;
            }
            st.draw_tri([0, 1, 2], 0, Gbi::F3dex, opts);
            st.pending_lens.len()
        };
        assert_eq!(run(opts), 0);
        assert_eq!(run(DlOpts::default()), 1);
    }

    #[test]
    fn a_forced_matrix_replaces_the_product_of_the_two() {
        let mut l = List::new(false);
        // The identity, with x moved by one half.
        let mut mtx = [0u8; 64];
        for i in 0..4 {
            mtx[i * 10 + 1] = 1;
        }
        mtx[56] = 0x80;
        let at = l.put(&mtx);
        for (i, index) in [0x9E, 0x98, 0x9A, 0x9C].into_iter().enumerate() {
            l.command((0x0300_0010 | index << 16) << 32 | (at + 16 * i as u64));
        }
        l.move_word(0x0C, 0, 0);
        l.vertices(&[([0; 3], [0; 2], [255; 4])]);
        let task = l.task();
        let mut st = GfxState::default();
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dex, &task, &mut l.bus, &mut counts));
        assert_eq!(st.vtx[0].clip, [ONE / 2, 0, 0, ONE]);
    }

    #[test]
    fn a_sliver_has_gradients_of_a_sane_size() {
        for arith in FAMILIES {
            let mut l = List::flat(arith != Arith::Gbi1);
            l.matrix(&[[103, 0, 0, 0], [0, 137, 0, 0], [0, 0, 64, 0], [0, 0, 0, ONE]], true);
            l.vertices(&[
                ([0, 0, 0], [0, 0], [0, 0, 0, 255]),
                ([2, -4, 0], [0, 0], [100, 100, 100, 255]),
                ([2, -8, 0], [0, 0], [200, 200, 200, 255]),
            ]);
            l.triangle([0, 1, 2]);
            let cmds = l.run(arith);
            assert_eq!(cmds.len(), 1, "{arith:?}");
            // Red rises by 100 on each line.
            let drdy = (cmds[0][9] >> 48) as i16;
            assert!((99..=100).contains(&drdy), "{arith:?}: {drdy}");
        }
    }

    #[test]
    fn a_texture_rectangle_takes_its_halves_from_before_or_after_it() {
        let run = |gbi2: bool, words: &[u64]| {
            let mut l = List::new(gbi2);
            words.iter().for_each(|w| l.command(*w));
            l.run(if gbi2 { Arith::Gbi2(Gbi2Rev::V208) } else { Arith::Gbi1 })
        };
        // F3DEX2: the first half stands before the rectangle.
        let out = run(
            true,
            &[
                0xE100_0000_0000_0000,
                0xE428_C078_0024_C048,
                0xF100_0000_0400_0400,
                0xFA00_0000_FFFF_FFFF,
            ],
        );
        assert_eq!(out[0], [0xE428_C078_0024_C048, 0x0000_0000_0400_0400]);
        assert_eq!(out[1], [0xFA00_0000_FFFF_FFFF]);
        // F3DEX: the same, with 0xB4 and 0xB3.
        let out = run(
            false,
            &[
                0xB400_0000_0000_0000,
                0xE487_410C_0083_4100,
                0xB300_0000_0400_0400,
                0xFA00_0000_1234_5678,
            ],
        );
        assert_eq!(out[0], [0xE487_410C_0083_4100, 0x0000_0000_0400_0400]);
        assert_eq!(out[1], [0xFA00_0000_1234_5678]);
        // F3DEX 0.95: both halves stand after it, as 0xB3 and 0xB2.
        let out = run(
            false,
            &[
                0xE450_0008_0000_0000,
                0xB300_0000_0000_0000,
                0xB200_0000_0400_0400,
                0xFA00_0000_CAFE_BABE,
            ],
        );
        assert_eq!(out[0], [0xE450_0008_0000_0000, 0x0000_0000_0400_0400]);
        assert_eq!(out[1], [0xFA00_0000_CAFE_BABE]);
    }

    #[test]
    fn a_volume_on_a_plane_is_culled_and_non_leaves_the_near_plane_out() {
        // The identity matrix leaves w at 1. Positions, and whether the list is culled.
        for (at, kind, culled) in [
            ([1i16, 0, 0], UcodeKind::GfxF3dex2(Gbi2Rev::V208), true),
            ([0, -1, 0], UcodeKind::GfxF3dex2(Gbi2Rev::V208), true),
            ([0, 0, 0], UcodeKind::GfxF3dex2(Gbi2Rev::V208), false),
            ([0, 0, -2], UcodeKind::GfxF3dex2(Gbi2Rev::V208), true),
            ([0, 0, -2], UcodeKind::GfxF3dex2NoN(Gbi2Rev::V208), false),
            ([0, 0, 1], UcodeKind::GfxF3dex2NoN(Gbi2Rev::V208), true),
        ] {
            let mut bus = MockBus::new();
            for (i, half) in at.iter().enumerate() {
                for vertex in [0x2000, 0x2010] {
                    bus.write_bytes(vertex + i as u32 * 2, &half.to_be_bytes());
                }
            }
            for i in 0..4 {
                bus.write_bytes(0x3000 + i * 10, &1u16.to_be_bytes());
            }
            bus.write_u64(0xFF0, 0xDA38_0003_0000_3000);
            bus.write_u64(0xFF8, 0xDA38_0007_0000_3000);
            bus.write_u64(0x1000, 0x0100_2004_0000_2000);
            bus.write_u64(0x1008, 0x0300_0000_0000_0002);
            bus.write_u64(0x1010, 0xFA00_0000_DEAD_BEEF);
            bus.write_u64(0x1018, 0xDF00_0000_0000_0000);
            let task = OsTask { task_type: 1, data_ptr: 0xFF0, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            assert!(run(&mut st, kind, &task, &mut bus, &mut counts));
            assert_eq!(bus.rdp_cmds.is_empty(), culled, "{at:?} {kind:?}");
        }
    }

    #[test]
    fn a_volume_behind_the_eye_is_culled_without_near_clipping() {
        let behind = |w: i32| {
            let mut st = GfxState::default();
            // Corners to the left and to the right, so that no side has them all.
            for (vertex, x) in st.vtx.iter_mut().zip([-83, 83]) {
                vertex.clip = [x, 0, -84, w];
            }
            st.cull_dl(0, 1, true)
        };
        assert!(behind(-64));
        assert!(!behind(64));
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
            bus.write_u64(0xFF8, 0xDA38_0007_0000_2000); // the projection
            bus.write_bytes(0x2100, &10i16.to_be_bytes());
            for (i, word) in list.iter().chain(&[0xDF00_0000_0000_0000]).enumerate() {
                bus.write_u64(0x1000 + i as u32 * 8, *word);
            }
            let task = OsTask { task_type: 1, data_ptr: 0xFF8, ..OsTask::default() };
            let (mut st, mut counts) = (GfxState::default(), HleCounts::default());
            run(&mut st, kind, &task, &mut bus, &mut counts).then_some(st.vtx[0].clip[0])
        };
        let (hal, plain) = (UcodeKind::GfxF3dex2V204H, UcodeKind::GfxF3dex2(Gbi2Rev::V208));
        assert_eq!(x(hal, &[MODEL, WORD, VERTEX]), Some(10 << 16));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, VERTEX]), Some(30 << 16));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, FRACTION, VERTEX]), Some(35 << 16));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, MAKE, VERTEX]), Some(10 << 16));
        assert_eq!(x(hal, &[MODEL, MAKE, WORD, MODEL, VERTEX]), Some(10 << 16));
        assert_eq!(x(plain, &[MODEL, VERTEX, WORD, VERTEX]), Some(30 << 16));
        assert_eq!(x(plain, &[MODEL, MAKE, VERTEX]), None);
    }

    #[test]
    fn a_task_starts_without_dither() {
        // Each list changes one bit of the low half, which shows the high half.
        for (kind, change, end) in [
            (UcodeKind::GfxFast3D, 0xB900_0002_0000_0001u64, 0xB800_0000_0000_0000u64),
            (UcodeKind::GfxF3dex, 0xB900_0002_0000_0001, 0xB800_0000_0000_0000),
            (UcodeKind::GfxF3dex2(Gbi2Rev::V208), 0xE200_1E01_0000_0001, 0xDF00_0000_0000_0000),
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
        assert!(run(&mut st, UcodeKind::GfxF3dex2(Gbi2Rev::V208), &task, &mut bus, &mut counts));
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
        let handled =
            run(&mut st, UcodeKind::GfxF3dex2(Gbi2Rev::V208), &task, &mut bus, &mut counts);
        if handled {
            assert_eq!(st.geometry_mode, 0);
            assert_eq!(st.other_mode_h & 0x0030_0000, 0x0010_0000);
        }
        (handled, bus)
    }

    #[test]
    fn the_perspective_scale_stays_when_a_list_loads_a_microcode() {
        let mut l = List::flat(true);
        l.bus.write_bytes(0xC000, b"RSP Gfx ucode F3DEX.NoN   fifo 2.08  ");
        l.move_word(0x0E, 0, 26);
        l.command(0xE100_0000_0000_C000);
        l.command(0xDD00_07FF_0000_D000);
        assert_eq!(l.state(Arith::Gbi2(Gbi2Rev::V208)).persp_norm, 26);
    }

    #[test]
    fn a_list_goes_on_with_the_microcodes_that_it_loads() {
        let (handled, bus) = after_load("RSP Gfx ucode F3DEX       fifo 2.08  ");
        assert!(handled);
        assert!(bus.rdp_cmds.iter().any(|c| c[0] >> 56 & 63 == 0x24), "S2DEX's rectangle");
    }

    #[test]
    fn a_list_that_loads_an_unknown_microcode_is_left_to_the_exact_rsp_as_a_whole() {
        let (handled, bus) = after_load("RSP Gfx ucode F3DAM       fifo 2.05  ");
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
    fn a_culled_list_ends_where_the_cull_command_stands() {
        let mut l = List::new(true);
        l.command(0xDE00_0000_0000_1100);
        l.command(0xFB00_0000_1122_3344);
        let task = l.task();
        // The called list: two vertices far to the right, the test, and a colour to skip.
        l.pc = 0x1100;
        l.vertices(&[([500, 0, 0], [0; 2], [0; 4]); 2]);
        l.command(0x0300_0000_0000_0002);
        l.command(0xFA00_0000_DEAD_BEEF);
        l.command(0xDF00_0000_0000_0000);
        let mut st = GfxState::default();
        let mut counts = HleCounts::default();
        assert!(run(&mut st, UcodeKind::GfxF3dex2(Gbi2Rev::V208), &task, &mut l.bus, &mut counts));
        assert_eq!(l.bus.rdp_cmds, [[0xFB00_0000_1122_3344]]);
    }
}
