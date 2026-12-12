//! **Clean-room N64 Graphics Display List HLE (Fast3D / F3DEX / F3DEX2) feeding `RealRdp`.**
//!
//! Walks standard libultra GBI display lists in RDRAM, performs 3D matrix transformation,
//! lighting, fog, texture coordinate generation, 6-plane frustum clipping, and triangle setup
//! natively in Rust, then emits standard 64-bit RDP commands directly to `RealRdp`.

use crate::{HleBus, HleCounts, OsTask};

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

// F3DEX2 geometry mode differences: CULL_FRONT=0x0200, CULL_BACK=0x0400, SHADING_SMOOTH=0x0020_0000.
const F3DEX2_CULL_FRONT: u32 = 0x0000_0200;
const F3DEX2_CULL_BACK: u32 = 0x0000_0400;
const F3DEX2_SHADING_SMOOTH: u32 = 0x0020_0000;

/// GBI microcode variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gbi {
    Fast3D,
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

    #[inline]
    fn transform_dir(&self, x: f32, y: f32, z: f32) -> [f32; 3] {
        let m = &self.0;
        [
            x * m[0][0] + y * m[1][0] + z * m[2][0],
            x * m[0][1] + y * m[1][1] + z * m[2][1],
            x * m[0][2] + y * m[1][2] + z * m[2][2],
        ]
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
    vtx: [ClipVert; 64],
    viewport: Viewport,
    lights: [Light; 10], // 0..num_lights = directional, lights[num_lights] = ambient
    lookat_x: [f32; 3],
    lookat_y: [f32; 3],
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
    rdp_half_1: u32,
    rdp_half_2: u32,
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
            vtx: [ClipVert::default(); 64],
            viewport: Viewport::default(),
            lights: [Light::default(); 10],
            lookat_x: [1.0, 0.0, 0.0],
            lookat_y: [0.0, 1.0, 0.0],
            num_lights: 0,
            geometry_mode: 0,
            other_mode_h: 0,
            other_mode_l: 0,
            tex_on: false,
            tex_tile: 0,
            tex_level: 0,
            tex_scale_s: 1.0,
            tex_scale_t: 1.0,
            fog_mul: 0.0,
            fog_off: 0.0,
            rdp_half_1: 0,
            rdp_half_2: 0,
        }
    }
}

impl GfxState {
    fn reset_task(&mut self) {
        self.segments = [0; 16];
        self.mv_stack.clear();
        self.mv = Mat4::IDENTITY;
        self.proj = Mat4::IDENTITY;
        self.mvp = Mat4::IDENTITY;
        self.mvp_dirty = false;
        self.geometry_mode = 0;
        self.other_mode_h = 0x0008_0000; // G_TP_PERSP default
        self.other_mode_l = 0;
        self.tex_on = false;
        self.tex_tile = 0;
        self.tex_level = 0;
        self.tex_scale_s = 1.0;
        self.tex_scale_t = 1.0;
        self.num_lights = 0;
        self.lookat_x = [1.0, 0.0, 0.0];
        self.lookat_y = [0.0, 1.0, 0.0];
        self.rdp_half_1 = 0;
        self.rdp_half_2 = 0;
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

    fn emit_other_mode<B: HleBus>(&self, bus: &mut B, rdp_cmds: &mut u64) {
        let w0 = 0xEF00_0000u32 | (self.other_mode_h & 0x00FF_FFFF);
        let word = (u64::from(w0) << 32) | u64::from(self.other_mode_l);
        bus.emit_rdp(&[word]);
        *rdp_cmds += 1;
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
        if is_y {
            self.lookat_y = [x, y, z];
        } else {
            self.lookat_x = [x, y, z];
        }
    }

    fn cmd_mtx<B: HleBus>(&mut self, flags: u8, addr: u32, gbi: Gbi, bus: &mut B) {
        let mut raw = [0u8; 64];
        bus.rdram_read(addr, &mut raw);
        let m = Mat4::from_n64_bytes(&raw);

        let (is_proj, is_load, is_push) = match gbi {
            Gbi::F3dex2 => ((flags & 0x04) != 0, (flags & 0x02) != 0, (flags & 0x01) != 0),
            Gbi::Fast3D | Gbi::F3dex => {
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
        }
        self.mvp_dirty = true;
    }

    fn cmd_popmtx(&mut self, count: usize) {
        for _ in 0..count {
            if let Some(m) = self.mv_stack.pop() {
                self.mv = m;
                self.mvp_dirty = true;
            }
        }
    }

    fn cmd_vtx<B: HleBus>(&mut self, v0: usize, count: usize, addr: u32, bus: &mut B) {
        if count == 0 || v0 >= self.vtx.len() {
            return;
        }
        let n = count.min(self.vtx.len() - v0);
        self.ensure_mvp();

        let mut raw = [0u8; 64 * 16];
        bus.rdram_read(addr, &mut raw[..n * 16]);

        let gm = self.geometry_mode;
        let lighting = (gm & F3D_LIGHTING) != 0;
        let texgen = (gm & F3D_TEXTURE_GEN) != 0;
        let texgen_lin = (gm & F3D_TEXTURE_GEN_LINEAR) != 0;
        let fog = (gm & F3D_FOG) != 0;

        for i in 0..n {
            let o = i * 16;
            let x = f32::from(i16::from_be_bytes([raw[o], raw[o + 1]]));
            let y = f32::from(i16::from_be_bytes([raw[o + 2], raw[o + 3]]));
            let z = f32::from(i16::from_be_bytes([raw[o + 4], raw[o + 5]]));
            let s_raw = f32::from(i16::from_be_bytes([raw[o + 8], raw[o + 9]]));
            let t_raw = f32::from(i16::from_be_bytes([raw[o + 10], raw[o + 11]]));

            let clip = self.mvp.transform_point(x, y, z);

            let mut s = s_raw * self.tex_scale_s * (1.0 / 32.0);
            let mut t = t_raw * self.tex_scale_t * (1.0 / 32.0);

            let (r, g, b, mut a) = if lighting {
                let nx = f32::from(raw[o + 12] as i8);
                let ny = f32::from(raw[o + 13] as i8);
                let nz = f32::from(raw[o + 14] as i8);
                let n_len = (nx * nx + ny * ny + nz * nz).sqrt();
                let mut wn = self.mv.transform_dir(nx, ny, nz);
                let len = (wn[0] * wn[0] + wn[1] * wn[1] + wn[2] * wn[2]).sqrt();
                if len > 1e-6 {
                    // Real N64 RSP normalizes the transformed light vector, not the vertex normal
                    // (`i8` in `-128..=127` scaled by `1/128`), preserving sub-unit normal length.
                    let inv = (n_len * (1.0 / 128.0)).min(1.0) / len;
                    wn[0] *= inv;
                    wn[1] *= inv;
                    wn[2] *= inv;
                }

                // Ambient light is stored at `lights[num_lights]`.
                let amb = self.lights[self.num_lights.min(self.lights.len() - 1)];
                let mut cr = amb.r;
                let mut cg = amb.g;
                let mut cb = amb.b;
                for l in self.lights.iter().take(self.num_lights.min(8)) {
                    let dot = (wn[0] * l.dx + wn[1] * l.dy + wn[2] * l.dz).max(0.0);
                    cr += l.r * dot;
                    cg += l.g * dot;
                    cb += l.b * dot;
                }

                if texgen {
                    let tx = wn[0] * self.lookat_x[0]
                        + wn[1] * self.lookat_x[1]
                        + wn[2] * self.lookat_x[2];
                    let ty = wn[0] * self.lookat_y[0]
                        + wn[1] * self.lookat_y[1]
                        + wn[2] * self.lookat_y[2];
                    let (u, v) = if texgen_lin {
                        (
                            tx.clamp(-1.0, 1.0).acos() * std::f32::consts::FRAC_1_PI,
                            ty.clamp(-1.0, 1.0).acos() * std::f32::consts::FRAC_1_PI,
                        )
                    } else {
                        ((tx + 1.0) * 0.5, (ty + 1.0) * 0.5)
                    };
                    // Convert normalized [0, 1] into texels scaled by `G_TEXTURE` (`scale_s * 32768 / 32`).
                    s = u * self.tex_scale_s * 1024.0;
                    t = v * self.tex_scale_t * 1024.0;
                }

                (
                    cr.clamp(0.0, 255.0),
                    cg.clamp(0.0, 255.0),
                    cb.clamp(0.0, 255.0),
                    f32::from(raw[o + 15]),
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
                    if clip[3].abs() > 1e-6 { (clip[2] / clip[3]).clamp(-1.0, 1.0) } else { 1.0 };
                a = (ndc_z * self.fog_mul + self.fog_off).clamp(0.0, 255.0);
            }

            self.vtx[v0 + i] =
                ClipVert { x: clip[0], y: clip[1], z: clip[2], w: clip[3], r, g, b, a, s, t };
        }
    }

    fn draw_tri<B: HleBus>(
        &self,
        i0: usize,
        i1: usize,
        i2: usize,
        gbi: Gbi,
        bus: &mut B,
        rdp_cmds: &mut u64,
    ) {
        if i0 >= self.vtx.len() || i1 >= self.vtx.len() || i2 >= self.vtx.len() {
            return;
        }
        let v0 = self.vtx[i0];
        let mut v1 = self.vtx[i1];
        let mut v2 = self.vtx[i2];

        // Flat shading: copy provoking vertex color to all 3 vertices.
        let gm = self.geometry_mode;
        let smooth = match gbi {
            Gbi::F3dex2 => (gm & F3DEX2_SHADING_SMOOTH) != 0,
            Gbi::Fast3D | Gbi::F3dex => (gm & F3D_SHADING_SMOOTH) != 0,
        };
        if !smooth {
            v1.r = v0.r;
            v1.g = v0.g;
            v1.b = v0.b;
            v1.a = v0.a;
            v2.r = v0.r;
            v2.g = v0.g;
            v2.b = v0.b;
            v2.a = v0.a;
        }

        // Fast trivial rejection outside clip volume.
        let all_neg_w = v0.w <= 0.0 && v1.w <= 0.0 && v2.w <= 0.0;
        if all_neg_w {
            return;
        }

        // Clip against near plane `w >= 1e-4` and tight frustum `[-1.05w, 1.05w]` so RDP 12.16 X/Y never overflows.
        let needs_clip = v0.w <= 1e-4
            || v1.w <= 1e-4
            || v2.w <= 1e-4
            || v0.z < -v0.w
            || v1.z < -v1.w
            || v2.z < -v2.w
            || v0.z > v0.w
            || v1.z > v1.w
            || v2.z > v2.w
            || v0.x.abs() > v0.w * 1.05
            || v1.x.abs() > v1.w * 1.05
            || v2.x.abs() > v2.w * 1.05
            || v0.y.abs() > v0.w * 1.05
            || v1.y.abs() > v1.w * 1.05
            || v2.y.abs() > v2.w * 1.05;

        let (cull_front, cull_back) = match gbi {
            Gbi::F3dex2 => ((gm & F3DEX2_CULL_FRONT) != 0, (gm & F3DEX2_CULL_BACK) != 0),
            Gbi::Fast3D | Gbi::F3dex => ((gm & F3D_CULL_FRONT) != 0, (gm & F3D_CULL_BACK) != 0),
        };

        if !needs_clip {
            let s0 = self.to_screen(v0);
            let s1 = self.to_screen(v1);
            let s2 = self.to_screen(v2);
            self.emit_screen_tri([s0, s1, s2], cull_front, cull_back, bus, rdp_cmds);
            return;
        }

        // Sutherland-Hodgman clip against near, far, and +/-2w guard band planes.
        let mut poly = [ClipVert::default(); 12];
        let mut tmp = [ClipVert::default(); 12];
        poly[0] = v0;
        poly[1] = v1;
        poly[2] = v2;
        let mut count = 3usize;

        // Clip against 6 planes: z >= -w, z <= w, x >= -1.05w, x <= 1.05w, y >= -1.05w, y <= 1.05w.
        count = clip_plane(&poly[..count], &mut tmp, |v| v.z + v.w);
        if count < 3 {
            return;
        }
        count = clip_plane(&tmp[..count], &mut poly, |v| v.w - v.z);
        if count < 3 {
            return;
        }
        count = clip_plane(&poly[..count], &mut tmp, |v| v.x + v.w * 1.05);
        if count < 3 {
            return;
        }
        count = clip_plane(&tmp[..count], &mut poly, |v| v.w * 1.05 - v.x);
        if count < 3 {
            return;
        }
        count = clip_plane(&poly[..count], &mut tmp, |v| v.y + v.w * 1.05);
        if count < 3 {
            return;
        }
        count = clip_plane(&tmp[..count], &mut poly, |v| v.w * 1.05 - v.y);
        if count < 3 {
            return;
        }

        let s0 = self.to_screen(poly[0]);
        for k in 1..(count - 1) {
            let s1 = self.to_screen(poly[k]);
            let s2 = self.to_screen(poly[k + 1]);
            self.emit_screen_tri([s0, s1, s2], cull_front, cull_back, bus, rdp_cmds);
        }
    }

    #[inline(always)]
    fn to_screen(&self, v: ClipVert) -> ScreenVert {
        let inv_w = if v.w.abs() > 1e-6 { 1.0 / v.w } else { 1.0 };
        let ndc_x = v.x * inv_w;
        let ndc_y = v.y * inv_w;
        let ndc_z = v.z * inv_w;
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

    fn emit_screen_tri<B: HleBus>(
        &self,
        [a, b, c]: [ScreenVert; 3],
        cull_front: bool,
        cull_back: bool,
        bus: &mut B,
        rdp_cmds: &mut u64,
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

        // Save unquantized XY coordinates for exact plane gradients (prevents Z-fighting & UV distortion on thin tris).
        let orig_x0 = v0.x;
        let orig_x1 = v1.x;
        let orig_x2 = v2.x;
        let orig_y0 = v0.y;
        let orig_y1 = v1.y;
        let orig_y2 = v2.y;
        let orig_dy_major = orig_y2 - orig_y0;
        let orig_dy_mid = orig_y1 - orig_y0;
        let orig_area = (orig_x1 - orig_x0) * orig_dy_major - (orig_x2 - orig_x0) * orig_dy_mid;

        // Quantize X and Y endpoints to RDP 13.2 / 11.2 fixed point (matches real N64 RSP screen coords)
        // before computing edge slopes so adjacent edges share exact endpoints and near-horizontal edges never explode.
        let yh_q = (v0.y * 4.0).floor() as i32;
        let ym_q = (v1.y * 4.0).floor() as i32;
        let yl_q = (v2.y * 4.0).floor() as i32;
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
        let (p_dx1, p_dx2, p_dy_major, p_dy_mid, inv_area) = if orig_area.abs() >= 1e-4 {
            (orig_x1 - orig_x0, orig_x2 - orig_x0, orig_dy_major, orig_dy_mid, 1.0 / orig_area)
        } else {
            (v1.x - v0.x, v2.x - v0.x, dy_major, dy_mid, 1.0 / area)
        };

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
        let dx_start = xh - orig_x0;
        let dy_start = yh_floor - orig_y0;
        let plane = |f0: f32, f1: f32, f2: f32| -> (f32, f32, f32, f32) {
            let dfdx = ((f1 - f0) * p_dy_major - (f2 - f0) * p_dy_mid) * inv_area;
            let dfdy = (p_dx1 * (f2 - f0) - p_dx2 * (f1 - f0)) * inv_area;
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
            pack_4ch(
                &mut words[len..len + 8],
                [s0, t0, ww0, 0.0],
                [dsdx, dtdx, dwdx, 0.0],
                [dsde, dtde, dwde, 0.0],
                [dsdy, dtdy, dwdy, 0.0],
            );
            len += 8;
        }

        if zbuf {
            let (z0, dzdx, dzde, dzdy) = plane(v0.z, v1.z, v2.z);
            words[len] = pack_2x16_16(z0, dzdx);
            words[len + 1] = pack_2x16_16(dzde, dzdy);
            len += 2;
        }

        bus.emit_rdp(&words[..len]);
        *rdp_cmds += 1;
    }

    /// Handles common RDP pass-through commands `0xE4..=0xFF`. Returns `true` if `op` was handled.
    fn handle_rdp_common<B: HleBus>(
        &mut self,
        op: u8,
        w0: u32,
        w1: u32,
        pc: &mut u32,
        bus: &mut B,
        rdp_cmds: &mut u64,
    ) -> bool {
        match op {
            0xE4 | 0xE5 => {
                // G_TEXRECT / G_TEXRECTFLIP: consumes 2 following words (RDPHALF_1, RDPHALF_2).
                let next0 = bus.read_u64(*pc);
                let next1 = bus.read_u64(pc.wrapping_add(8));
                *pc = pc.wrapping_add(16);
                let extra_hi = (next0 & 0xFFFF_FFFF) as u32;
                let extra_lo = (next1 & 0xFFFF_FFFF) as u32;
                let word0 = (u64::from(w0) << 32) | u64::from(w1);
                let word1 = (u64::from(extra_hi) << 32) | u64::from(extra_lo);
                bus.emit_rdp(&[word0, word1]);
                *rdp_cmds += 1;
                true
            }
            0xE9 => {
                // G_RDPFULLSYNC
                let word = (u64::from(w0) << 32) | u64::from(w1);
                bus.emit_rdp(&[word]);
                *rdp_cmds += 1;
                bus.rdp_full_sync();
                true
            }
            0xEF => {
                // G_RDPSETOTHERMODE
                self.other_mode_h = w0 & 0x00FF_FFFF;
                self.other_mode_l = w1;
                let word = (u64::from(w0) << 32) | u64::from(w1);
                bus.emit_rdp(&[word]);
                *rdp_cmds += 1;
                true
            }
            0xFD..=0xFF => {
                // G_SETTIMG / G_SETZIMG / G_SETCIMG: resolve segmented RDRAM address!
                let phys = self.seg_addr(w1);
                let word = (u64::from(w0) << 32) | u64::from(phys);
                bus.emit_rdp(&[word]);
                *rdp_cmds += 1;
                true
            }
            0xE6..=0xFC => {
                // Direct 1-word RDP pass-through commands.
                let word = (u64::from(w0) << 32) | u64::from(w1);
                bus.emit_rdp(&[word]);
                *rdp_cmds += 1;
                true
            }
            _ => false,
        }
    }

    fn run_dl<B: HleBus>(
        &mut self,
        task: &OsTask,
        gbi: Gbi,
        bus: &mut B,
        counts: &mut HleCounts,
    ) -> bool {
        let rdp_cmds = &mut counts.rdp_cmds;
        self.reset_task();

        let mut pc = task.data_ptr & 0x00FF_FFFF;
        let mut stack = [0u32; 32];
        let mut sp = 0usize;
        let mut steps = 0u32;

        while steps < 250_000 {
            steps += 1;
            let raw = bus.read_u64(pc);
            pc = pc.wrapping_add(8);
            let w0 = (raw >> 32) as u32;
            let w1 = raw as u32;
            let op = (w0 >> 24) as u8;

            // Common RDP commands (`0xE4..=0xFF`) are shared across Fast3D, F3DEX, and F3DEX2!
            if op >= 0xE4 && self.handle_rdp_common(op, w0, w1, &mut pc, bus, rdp_cmds) {
                continue;
            }

            match gbi {
                Gbi::Fast3D | Gbi::F3dex => match op {
                    0x00 | 0xC0 => {} // G_SPNOOP / G_NOOP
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
                            _ => {}
                        }
                    }
                    0x04 => {
                        // G_VTX
                        let (v0, n) = if gbi == Gbi::Fast3D {
                            (((w0 >> 16) & 0x0F) as usize, (((w0 >> 20) & 0x0F) + 1) as usize)
                        } else {
                            // F3DEX (GBI 1): `v0 * 2` is in bits 23..16, `n` is in bits 15..10.
                            (((w0 >> 17) & 0x7F) as usize, ((w0 >> 10) & 0x3F) as usize)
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
                        // G_TRI2 (F3DEX) or G_QUAD
                        if gbi == Gbi::F3dex {
                            let a0 = ((w0 >> 17) & 0x7F) as usize;
                            let a1 = ((w0 >> 9) & 0x7F) as usize;
                            let a2 = ((w0 >> 1) & 0x7F) as usize;
                            let b0 = ((w1 >> 17) & 0x7F) as usize;
                            let b1 = ((w1 >> 9) & 0x7F) as usize;
                            let b2 = ((w1 >> 1) & 0x7F) as usize;
                            self.draw_tri(a0, a1, a2, gbi, bus, rdp_cmds);
                            self.draw_tri(b0, b1, b2, gbi, bus, rdp_cmds);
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
                                _ => {}
                            }
                        }
                    }
                    0xB3 => self.rdp_half_2 = w1,
                    0xB4 => self.rdp_half_1 = w1,
                    0xB5 => {
                        // G_QUAD (F3DEX)
                        let div = if gbi == Gbi::Fast3D { 10 } else { 2 };
                        let i0 = (((w1 >> 24) & 0xFF) / div) as usize;
                        let i1 = (((w1 >> 16) & 0xFF) / div) as usize;
                        let i2 = (((w1 >> 8) & 0xFF) / div) as usize;
                        let i3 = ((w1 & 0xFF) / div) as usize;
                        self.draw_tri(i0, i1, i2, gbi, bus, rdp_cmds);
                        self.draw_tri(i0, i2, i3, gbi, bus, rdp_cmds);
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
                        // G_SETOTHERMODE_L
                        let shift = (w0 >> 8) & 0xFF;
                        let len = w0 & 0xFF;
                        let mask = if len >= 32 { !0u32 } else { ((1u32 << len) - 1) << shift };
                        self.other_mode_l = (self.other_mode_l & !mask) | (w1 & mask);
                        self.emit_other_mode(bus, rdp_cmds);
                    }
                    0xBA => {
                        // G_SETOTHERMODE_H
                        let shift = (w0 >> 8) & 0xFF;
                        let len = w0 & 0xFF;
                        let mask = if len >= 32 { !0u32 } else { ((1u32 << len) - 1) << shift };
                        self.other_mode_h = (self.other_mode_h & !mask) | (w1 & mask);
                        self.emit_other_mode(bus, rdp_cmds);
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
                            _ => {}
                        }
                    }
                    0xBD => self.cmd_popmtx(1), // G_POPMTX
                    0xBE => {}                  // G_CULLDL (conservative: never cull)
                    0xBF => {
                        // G_TRI1
                        let div = if gbi == Gbi::Fast3D { 10 } else { 2 };
                        let i0 = (((w1 >> 16) & 0xFF) / div) as usize;
                        let i1 = (((w1 >> 8) & 0xFF) / div) as usize;
                        let i2 = ((w1 & 0xFF) / div) as usize;
                        self.draw_tri(i0, i1, i2, gbi, bus, rdp_cmds);
                    }
                    0xB0 => {
                        // G_BRANCH_Z (F3DEX)
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        let z_val = w1 as i32;
                        if v_idx < self.vtx.len() {
                            let s = self.to_screen(self.vtx[v_idx]);
                            if (s.z as i32) <= z_val {
                                pc = self.seg_addr(self.rdp_half_1);
                            }
                        }
                    }
                    other => {
                        counts.unknown_gfx_ops += 1;
                        counts.last_unknown_gfx_op = other;
                    }
                },
                Gbi::F3dex2 => match op {
                    0x00 => {} // G_NOOP
                    0x01 => {
                        // G_VTX
                        let n = ((w0 >> 12) & 0xFF) as usize;
                        let end = ((w0 & 0xFF) >> 1) as usize;
                        let v0 = end.saturating_sub(n);
                        let addr = self.seg_addr(w1);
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
                                _ => {}
                            }
                        }
                    }
                    0x03 => {} // G_CULLDL
                    0x04 => {
                        // G_BRANCH_Z
                        let v_idx = ((w0 >> 1) & 0x7F) as usize;
                        let z_val = w1 as i32;
                        if v_idx < self.vtx.len() {
                            let s = self.to_screen(self.vtx[v_idx]);
                            if (s.z as i32) <= z_val {
                                pc = self.seg_addr(self.rdp_half_1);
                            }
                        }
                    }
                    0x05 => {
                        // G_TRI1
                        let i0 = ((w0 >> 17) & 0x7F) as usize;
                        let i1 = ((w0 >> 9) & 0x7F) as usize;
                        let i2 = ((w0 >> 1) & 0x7F) as usize;
                        self.draw_tri(i0, i1, i2, gbi, bus, rdp_cmds);
                    }
                    0x06 | 0x07 => {
                        // G_TRI2 / G_QUAD
                        let a0 = ((w0 >> 17) & 0x7F) as usize;
                        let a1 = ((w0 >> 9) & 0x7F) as usize;
                        let a2 = ((w0 >> 1) & 0x7F) as usize;
                        let b0 = ((w1 >> 17) & 0x7F) as usize;
                        let b1 = ((w1 >> 9) & 0x7F) as usize;
                        let b2 = ((w1 >> 1) & 0x7F) as usize;
                        self.draw_tri(a0, a1, a2, gbi, bus, rdp_cmds);
                        self.draw_tri(b0, b1, b2, gbi, bus, rdp_cmds);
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
                            0x02 => {
                                // G_MW_NUMLIGHT: F3DEX2 stores `num_lights * 24`
                                self.num_lights = ((w1 / 24) as usize).min(8);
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
                            _ => {}
                        }
                    }
                    0xDE => {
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
                        let mask = if len >= 32 { !0u32 } else { ((1u32 << len) - 1) << shift };
                        self.other_mode_l = (self.other_mode_l & !mask) | (w1 & mask);
                        self.emit_other_mode(bus, rdp_cmds);
                    }
                    0xE3 => {
                        // G_SETOTHERMODE_H
                        let len = (w0 & 0xFF) + 1;
                        let sft = (w0 >> 8) & 0xFF;
                        let shift = 32u32.saturating_sub(len + sft);
                        let mask = if len >= 32 { !0u32 } else { ((1u32 << len) - 1) << shift };
                        self.other_mode_h = (self.other_mode_h & !mask) | (w1 & mask);
                        self.emit_other_mode(bus, rdp_cmds);
                    }
                    other => {
                        counts.unknown_gfx_ops += 1;
                        counts.last_unknown_gfx_op = other;
                    }
                },
            }
        }
        true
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
    (v * 65536.0).clamp(-2147483520.0, 2147483520.0) as i32
}

#[inline(always)]
fn pack_2x16_16(hi: f32, lo: f32) -> u64 {
    (u64::from(to_fixed_16_16(hi) as u32) << 32) | u64::from(to_fixed_16_16(lo) as u32)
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

/// Executes a Fast3D (GBI 0) display list. Returns `true` if handled.
pub fn run_fast3d<B: HleBus>(
    state: &mut GfxState,
    task: &OsTask,
    bus: &mut B,
    counts: &mut HleCounts,
) -> bool {
    state.run_dl(task, Gbi::Fast3D, bus, counts)
}

/// Executes an F3DEX (GBI 1) display list. Returns `true` if handled.
pub fn run_f3dex<B: HleBus>(
    state: &mut GfxState,
    task: &OsTask,
    bus: &mut B,
    counts: &mut HleCounts,
) -> bool {
    state.run_dl(task, Gbi::F3dex, bus, counts)
}

/// Executes an F3DEX2 (GBI 2) display list. Returns `true` if handled.
pub fn run_f3dex2<B: HleBus>(
    state: &mut GfxState,
    task: &OsTask,
    bus: &mut B,
    counts: &mut HleCounts,
) -> bool {
    state.run_dl(task, Gbi::F3dex2, bus, counts)
}
