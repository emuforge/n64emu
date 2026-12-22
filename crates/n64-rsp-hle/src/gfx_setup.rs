//! **Fixed-point vertex and triangle arithmetic of the Fast3D family.**
//!
//! The formulas give the same bits as the microcodes. They were found by running synthetic display
//! lists on the LLE RSP and fitting the RDP commands that came out; the microcodes themselves were
//! not read. What is not exact yet is listed in `docs/hw/rsp.md`.

/// Values of the RSP's reciprocal table, which is public (`VRCP`).
const RCP_ROM: [u16; 512] = {
    let mut rom = [0u16; 512];
    rom[0] = 0xFFFF;
    let mut i = 1;
    while i < 512 {
        rom[i] = ((((1u64 << 34) / (i as u64 + 512) + 1) >> 8) & 0xFFFF) as u16;
        i += 1;
    }
    rom
};

/// Values of the RSP's reciprocal square root table, which is public (`VRSQ`).
const RSQ_ROM: [u16; 512] = {
    let mut rom = [0u16; 512];
    let mut i = 0;
    while i < 512 {
        let a = (i as u64 + 512) >> (i & 1);
        let (mut low, mut high) = (1u64 << 16, 1u64 << 18);
        while high - low > 1 {
            let mid = (low + high) / 2;
            if a * mid * mid < 1 << 44 { low = mid } else { high = mid }
        }
        rom[i] = ((low >> 1) & 0xFFFF) as u16;
        i += 1;
    }
    rom
};

/// Reciprocal square root of a positive number as the RSP gives it: about `2^31 / sqrt(x)`.
fn rsq_pos(x: u32) -> u32 {
    let shift = x.leading_zeros();
    let idx = ((x << shift) >> 22) as usize & 0x1FE | (shift & 1) as usize;
    ((0x1_0000 | u32::from(RSQ_ROM[idx])) << 14) >> ((31 - shift) >> 1)
}

/// Vector `v` in model space, through the rotation of `mv`, and what makes its length `2^31`.
/// `cut` bits of the fractions are left out, and `low` bits of the squares. A length of nothing
/// counts as 1.
#[inline]
fn rotate(mv: &Mtx, v: [i32; 3], cut: u32, low: u32) -> ([i64; 3], i64) {
    let v: [i64; 3] = std::array::from_fn(|r| {
        (0..3).map(|c| i64::from(mv.0[r][c]) * i64::from(v[c])).sum::<i64>() >> cut
    });
    let len2 = v.iter().map(|x| (x * x) >> low).sum::<i64>().min(i64::from(i32::MAX)) as u32;
    (v, if len2 == 0 { i64::from(i32::MAX) } else { i64::from(rsq_pos(len2)) })
}

/// Direction `dir` in model space, through the rotation of `mv`: 128 is a length of 1.
pub(crate) fn dir_to_model(mv: &Mtx, dir: [i8; 3], arith: Arith) -> [i32; 3] {
    let dir = dir.map(i32::from);
    let v = match arith {
        Arith::Gbi1 => {
            let (v, scale) = rotate(mv, dir, 9, 14);
            v.map(|x| (x * (scale & !0x3FF)) >> 31)
        }
        Arith::Gbi2(_) => {
            let (v, scale) = rotate(mv, dir, 8, 16);
            v.map(|x| (x * scale) >> 32)
        }
    };
    v.map(|x| x.clamp(-128, 127) as i32)
}

/// Vector `v` in model space as F3DFLX has it: `0x8000` is a length of 1 (`v` 256), and a longer
/// vector is cut to that length.
pub(crate) fn vector_to_model(mv: &Mtx, v: [i16; 3]) -> [i32; 3] {
    let (v, scale) = rotate(mv, v.map(i32::from), 16, 16);
    v.map(|x| ((x * scale) >> 24).clamp(-0x8000, 0x7FFF) as i32)
}

/// Cosine between a normal and a vector of `vector_to_model`, in 1.15.
#[inline(always)]
pub(crate) fn fine_cosine(n: [i32; 3], v: [i32; 3]) -> i32 {
    (n[0] * v[0] + n[1] * v[1] + n[2] * v[2] + 0x40) >> 7
}

/// Cosine between a normal and a direction of `dir_to_model`, in 1.15.
#[inline(always)]
pub(crate) fn cosine(n: [i32; 3], dir: [i32; 3]) -> i32 {
    2 * (n[0] * dir[0] + n[1] * dir[1] + n[2] * dir[2])
}

/// Texture coordinate for a cosine in 1.15 when texture generation is linear.
///
/// The microcodes take a cubic in place of the arc cosine. The coefficients are fitted; the
/// result is at most one unit off.
#[inline(always)]
pub(crate) fn texgen_linear(cos: i32, arith: Arith) -> i32 {
    let (a, b) = if arith == Arith::Gbi1 { (22300, 11909) } else { (17619, 15149) };
    let x = i64::from(cos);
    let cube = (((x * x) >> 15) * b + 0x4000) >> 15;
    // Up to 2.04 the linear part is that of a cosine of 1, whatever the cosine is.
    let line = if arith == Arith::Gbi2(Gbi2Rev::V203) { 0x8000 * a } else { x * a };
    ((0x4000_0000 + line + x * cube) >> 16).min(0x7FFF) as i32
}

/// Reciprocal of a positive number as the RSP gives it: about `2^31 / x`.
#[inline(always)]
fn rcp_pos(x: u32) -> u32 {
    let lead = 31 - x.leading_zeros();
    let idx = ((u64::from(x) << 9) >> lead) as usize & 511;
    ((0x1_0000 | u32::from(RCP_ROM[idx])) << 14) >> lead
}

/// Reciprocal of a signed number as the RSP gives it.
#[inline(always)]
pub(crate) fn rcp(x: i32) -> i32 {
    match x {
        0 => i32::MAX,
        -0x8000 => -0x1_0000,
        1.. => rcp_pos(x as u32) as i32,
        _ => !(rcp_pos(if x > -0x8000 { x.unsigned_abs() } else { !(x as u32) }) as i32),
    }
}

#[inline(always)]
fn sat32(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Reciprocal of a 16.16 number, refined once: about `2^32 / x` in 16.16.
#[inline(always)]
fn reciprocal(x: i32, arith: Arith) -> i32 {
    let r = i64::from(rcp(x));
    let x = i64::from(x);
    sat32(match arith {
        Arith::Gbi1 => (2 * r * ((2 << 16) - ((x * 2 * r) >> 16))) >> 16,
        Arith::Gbi2(_) => (2 * r * ((2 << 15) - ((x * r) >> 16))) >> 15,
    })
}

/// How far a clip plane lies from `a` to `b` in 0.16, from the distances of both to the plane.
///
/// The microcodes give this in 86% of the cuts measured, and else one unit more or less, or two
/// where the points are close. How they round is not known. The distance of the two points has a
/// limit, over which a cut is beside the plane.
#[inline(always)]
pub(crate) fn crossing(a: i64, b: i64, arith: Arith) -> i64 {
    let up = if arith == Arith::Gbi1 { 3 } else { 0 };
    (a << 16) / (a - b).min(i32::MAX.into()) + up
}

/// A 4x4 matrix of 16.16 numbers, for row vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mtx(pub(crate) [[i32; 4]; 4]);

impl Mtx {
    pub(crate) const ZERO: Self = Self([[0; 4]; 4]);
    pub(crate) const IDENTITY: Self =
        Self([[1 << 16, 0, 0, 0], [0, 1 << 16, 0, 0], [0, 0, 1 << 16, 0], [0, 0, 0, 1 << 16]]);

    /// Reads the 64 bytes of a matrix: the integer halves, then the fractions.
    pub(crate) fn from_bytes(b: &[u8; 64]) -> Self {
        let mut m = [[0; 4]; 4];
        for (i, cell) in m.as_flattened_mut().iter_mut().enumerate() {
            let at = |o: usize| u32::from(u16::from_be_bytes([b[o], b[o + 1]]));
            *cell = ((at(i * 2) << 16) | at(32 + i * 2)) as i32;
        }
        Self(m)
    }

    /// `self * rhs`: every product is cut to 16.16 before the sum.
    #[inline]
    pub(crate) fn mul(&self, rhs: &Self) -> Self {
        let mut out = [[0; 4]; 4];
        for (row, a) in out.iter_mut().zip(&self.0) {
            for (c, cell) in row.iter_mut().enumerate() {
                let term = |k: usize| (i64::from(a[k]) * i64::from(rhs.0[k][c])) >> 16;
                *cell = sat32(term(0) + term(1) + term(2) + term(3));
            }
        }
        Self(out)
    }

    /// Transforms a model position of whole numbers to clip space.
    #[inline(always)]
    pub(crate) fn transform(&self, [x, y, z]: [i16; 3]) -> [i32; 4] {
        let m = &self.0;
        let (x, y, z) = (i64::from(x), i64::from(y), i64::from(z));
        std::array::from_fn(|c| {
            sat32(
                x * i64::from(m[0][c])
                    + y * i64::from(m[1][c])
                    + z * i64::from(m[2][c])
                    + i64::from(m[3][c]),
            )
        })
    }
}

/// The versions of F3DEX2 whose arithmetic differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Gbi2Rev {
    /// 2.03 and 2.04.
    V203,
    /// 2.05 and 2.06.
    V205,
    /// 2.07.
    V207,
    /// 2.08.
    V208,
}

/// Which of the formulas a microcode uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arith {
    /// Fast3D and F3DEX.
    Gbi1,
    /// F3DEX2.
    Gbi2(Gbi2Rev),
}

impl Arith {
    /// Largest whole part of a slope; the fraction stays as it is.
    #[inline(always)]
    fn slope_limit(self) -> i64 {
        if matches!(self, Self::Gbi2(Gbi2Rev::V207 | Gbi2Rev::V208)) { 257 } else { 461 }
    }
}

/// The viewport as the game gives it: x and y in quarters of a pixel.
/// All zeros until a list sets one.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Viewport {
    pub(crate) scale: [i16; 3],
    pub(crate) trans: [i16; 3],
}

/// A vertex after transformation, with its place on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vertex {
    /// Clip coordinates x, y, z, w in 16.16.
    pub(crate) clip: [i32; 4],
    /// Screen x and y in quarters of a pixel.
    pub(crate) x: i32,
    pub(crate) y: i32,
    /// Screen depth as the RDP takes it, in 16.16.
    pub(crate) z: i32,
    /// `w` times the perspective scale, and its reciprocal.
    pub(crate) w: i32,
    pub(crate) inv_w: i32,
    pub(crate) rgba: [u8; 4],
    /// Texture coordinates with the scale of `G_TEXTURE` applied, in 1/32 texels.
    pub(crate) st: [i16; 2],
}

/// Largest distance from the origin at which Fast3D and F3DEX place a vertex, in quarter pixels.
const GBI1_SCREEN_LIMIT: i64 = 4090;

/// The place of a vertex that a `.Rej` microcode drops: `y` in GBI 2, `x` in GBI 1.
const MARK: i32 = 0x7FFF;

/// A depth that a game gives a vertex itself, as the RDP takes it. The microcodes differ in what
/// they do with one that is too large.
pub(crate) fn modified_depth(z: i32, arith: Arith, rejects: bool) -> i32 {
    let scaled = i64::from(z) * 32;
    match (arith, rejects) {
        (Arith::Gbi1, true) => scaled as i32,
        (Arith::Gbi1, false) => sat32(scaled),
        // The fraction is cut on its own.
        (Arith::Gbi2(_), _) => {
            ((scaled >> 16).clamp(-0x8000, 0x7FFF) << 16) as i32 | (scaled & 0xFFFF) as i32
        }
    }
}

/// A clip coordinate over `w`, in 16.16.
#[inline(always)]
fn ndc(c: i32, inv_w: i32, persp: u16) -> i64 {
    (((i64::from(c) * i64::from(inv_w)) >> 16) * i64::from(persp)) >> 16
}

impl Vertex {
    /// Computes the screen position from the clip coordinates.
    #[inline(always)]
    pub(crate) fn project(&mut self, vp: &Viewport, persp: u16, arith: Arith) {
        let pn = i64::from(persp);
        let w = (i64::from(self.clip[3]) * pn) >> 16;
        self.w = w as i32;
        self.inv_w = reciprocal(w as i32, arith);
        let ndc = |c: i32| ndc(c, self.inv_w, persp);
        let place = |c: i32, scale: i64, trans: i16| {
            let v = i64::from(trans) + ((ndc(c) * scale) >> 16);
            match arith {
                Arith::Gbi1 => v.clamp(-GBI1_SCREEN_LIMIT, GBI1_SCREEN_LIMIT) as i32,
                Arith::Gbi2(_) => v.clamp(-0x8000, 0x7FFF) as i32,
            }
        };
        self.x = place(self.clip[0], i64::from(vp.scale[0]), vp.trans[0]);
        self.y = place(self.clip[1], -i64::from(vp.scale[1]), vp.trans[1]);
        self.z = sat32(self.depth(vp, persp) * 32).max(0);
    }

    /// Screen depth in 16.16, before the RDP's scale of 32.
    fn depth(&self, vp: &Viewport, persp: u16) -> i64 {
        let z = ndc(self.clip[2], self.inv_w, persp) * i64::from(vp.scale[2]);
        (i64::from(vp.trans[2]) << 16) + z
    }

    /// Marks a vertex outside the box of a `.Rej` microcode: with a place that no vertex has, and
    /// with the largest depth. A game can give it another place afterwards, and then it counts.
    ///
    /// In GBI 2 the clip ratio widens the box in depth too, on both sides.
    pub(crate) fn mark_outside(&mut self, ratio: i32, vp: &Viewport, persp: u16, arith: Arith) {
        let [x, y, z, w] = self.clip.map(i64::from);
        let wide = w * i64::from(ratio);
        let deep = if arith == Arith::Gbi1 { z > w } else { z.abs() > wide };
        if w > 0 && x.abs() <= wide && y.abs() <= wide && !deep {
            return;
        }
        if arith == Arith::Gbi1 {
            self.x = MARK;
            // The fraction stays, and the scale runs over.
            self.z = (MARK << 16 | sat32(self.depth(vp, persp)) & 0xFFFF).wrapping_mul(32);
        } else {
            self.y = MARK;
            self.z = 0x7FFF_FFE0;
        }
    }

    pub(crate) fn is_marked(&self, arith: Arith) -> bool {
        MARK == if arith == Arith::Gbi1 { self.x } else { self.y }
    }

    /// Fog alpha from the depth that `project` works with.
    ///
    /// Behind the camera the depth counts as endless, with the sign of `z`.
    #[inline(always)]
    pub(crate) fn fog(&self, persp: u16, mul: i16, off: i16) -> u8 {
        let inv_w = if self.w > 0 { self.inv_w } else { i32::MAX };
        let z = ndc(self.clip[2], inv_w, persp).clamp(-0x8000_0000, 0x7FFF_FFFF);
        (((z * i64::from(mul)) >> 16) + i64::from(off)).clamp(0, 255) as u8
    }
}

/// What a triangle command carries besides its three vertices.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TriStyle {
    pub(crate) arith: Arith,
    pub(crate) shade: bool,
    pub(crate) texture: bool,
    pub(crate) depth: bool,
    /// Bits 48..56 of the command: mipmap level and tile.
    pub(crate) tile_bits: u8,
    /// Colour for all three corners, when the shading is flat.
    pub(crate) flat: Option<[u8; 4]>,
    pub(crate) cull_front: bool,
    pub(crate) cull_back: bool,
    /// F3DLX and F3DLP: heights are whole scanlines.
    pub(crate) whole_lines: bool,
    /// `.Rej`: slopes have no limit, and equal heights are ordered in their own way.
    pub(crate) reject: bool,
    /// F3DLP: textures have no perspective, and `s` and `t` no change per line.
    pub(crate) low_precision: bool,
}

impl TriStyle {
    /// F3DLX.Rej and F3DLP.Rej 1.23, whose attributes are less exact.
    #[inline(always)]
    fn rejects_in_gbi_1(&self) -> bool {
        self.reject && self.arith == Arith::Gbi1
    }

    /// F3DLX.Rej 2.08 and the `.Rej` of 1.23 divide by the number of lines, 2.05 by its quarters.
    #[inline(always)]
    fn by_lines(&self) -> bool {
        self.reject
            && self.whole_lines
            && matches!(self.arith, Arith::Gbi1 | Arith::Gbi2(Gbi2Rev::V208))
    }
}

/// Slope of an edge in 16.16. A flat edge counts as one quarter of a pixel high.
#[inline(always)]
fn slope(dx: i32, dy: i32, style: &TriStyle) -> i32 {
    let arith = style.arith;
    let r = i64::from(rcp(dy));
    let dx = i64::from(dx);
    let v = match arith {
        _ if style.by_lines() => (dx * line_reciprocal(dy)) >> 2,
        Arith::Gbi2(Gbi2Rev::V203 | Gbi2Rev::V205) => (dx * (r >> 13)) >> 2,
        _ => (dx * (r >> 11)) >> 4,
    };
    if style.reject && arith != Arith::Gbi1 {
        return sat32(v);
    }
    let limit = arith.slope_limit();
    ((((v >> 16).clamp(-limit, limit - 1)) << 16) | (v & 0xFFFF)) as i32
}

/// One over a height of whole lines in 0.16, from the height in quarters of a line.
#[inline(always)]
fn line_reciprocal(dy: i32) -> i64 {
    i64::from(rcp(dy >> 2)) >> if dy == 0 { 13 } else { 15 }
}

/// Stops the upper half of a 16.16 number at its limit and leaves the lower half as it is.
#[inline(always)]
fn sat_upper(v: i64) -> i64 {
    ((v >> 16).clamp(-0x8000, 0x7FFF) << 16) | (v & 0xFFFF)
}

/// Reciprocal of twice the area, refined once: `2^32 / area` or `2^34 / area`.
#[inline(always)]
fn inv_area(area: i32, arith: Arith, rough: bool) -> i64 {
    let a = -i64::from(area);
    let r = i64::from(rcp(-area));
    let v = match arith {
        // The `.Rej` of 1.23 leave out the refinement.
        _ if rough => 2 * r,
        Arith::Gbi1 => (2 * r * ((2 << 16) - ((a * 2 * r) >> 16))) >> 16,
        Arith::Gbi2(_) => (r * ((2 << 15) - ((a * r) >> 16))) >> 12,
    };
    -sat_upper(v) // at its limit for the smallest areas
}

/// The edges of a triangle sorted by height, as the planes of its attributes need them.
struct Plane {
    dxm: i64,
    dym: i64,
    dxh: i64,
    dyh: i64,
    inv: i64,
    slope_h: i64,
    /// Quarters of a pixel from the scanline to the first corner.
    frac: i64,
    /// The `.Rej` of 1.23: one over the height in lines, which the change along the edge is taken from.
    line: Option<i64>,
    arith: Arith,
}

impl Plane {
    /// Value at the start of the major edge, and the change per pixel, along the edge and per line.
    #[inline(always)]
    fn solve(&self, a: [i32; 3], round: i32) -> [i32; 4] {
        self.solve_scaled(a, round, 0)
    }

    #[inline(always)]
    fn solve_scaled(&self, a: [i32; 3], round: i32, cut: u32) -> [i32; 4] {
        let d1 = (i64::from(a[1]) - i64::from(a[0])) >> cut;
        let d2 = (i64::from(a[2]) - i64::from(a[0])) >> cut;
        let grad = |cross: i64| -> i64 {
            let c = match self.arith {
                Arith::Gbi1 => -((-cross * 4) >> 16),
                Arith::Gbi2(_) => -(-cross >> 16),
            };
            (i64::from(sat32(c)) * self.inv) >> 16
        };
        let dx = sat_upper(grad(d1 * self.dyh - d2 * self.dym));
        let dy = sat_upper(grad(d2 * self.dxm - d1 * self.dxh));
        let de = match self.line {
            Some(r) => (d2 * r) >> 16,
            None => dy + ((dx * self.slope_h) >> 16),
        };
        let fit = |v: i64| sat_upper(v << cut) as i32;
        let de = fit(de);
        let back = match self.arith {
            Arith::Gbi1 => -((self.frac * i64::from(de)) >> 2),
            Arith::Gbi2(_) => (-self.frac * i64::from(de)) >> 2,
        };
        [sat32(i64::from(a[0]) + i64::from(round) + back), fit(dx), de, fit(dy)]
    }
}

/// Scales of `1/w` for the three corners, with the nearest at about `0x7FFF`.
#[inline(always)]
fn w_weights(v: &[&Vertex; 3], style: &TriStyle) -> [i32; 3] {
    match style.arith {
        Arith::Gbi1 if !style.reject => {
            let half = i64::from(v[0].w.min(v[1].w).min(v[2].w) >> 1);
            v.map(|v| sat32((i64::from(v.inv_w) * half) >> 16))
        }
        _ => {
            let r = i64::from(rcp(v[0].inv_w.max(v[1].inv_w).max(v[2].inv_w)));
            v.map(|v| sat32((i64::from(v.inv_w) * r) >> 16))
        }
    }
}

/// Orders the corners from top to bottom. Which of two equal heights comes first follows the
/// microcode: F3DEX keeps the direction in which the corners run around the triangle, F3DEX2
/// puts the later corner first at the top.
#[inline(always)]
fn sort_corners(mut v: [&Vertex; 3], arith: Arith, f3dex: bool, reject: bool) -> [&Vertex; 3] {
    if f3dex && !reject {
        let first = if v[0].y <= v[1].y && v[0].y < v[2].y {
            0
        } else if v[1].y <= v[2].y && v[1].y < v[0].y {
            1
        } else {
            2
        };
        let (a, b, c) = (v[first], v[(first + 1) % 3], v[(first + 2) % 3]);
        return if b.y <= c.y { [a, b, c] } else { [a, c, b] };
    }
    if v[1].y < v[0].y {
        v.swap(0, 1);
    }
    if v[2].y < v[1].y {
        v.swap(1, 2);
        if v[1].y < v[0].y {
            v.swap(0, 1);
        }
    }
    if (arith != Arith::Gbi1 || reject) && v[0].y == v[1].y {
        v.swap(0, 1);
    }
    if reject && v[1].y == v[2].y {
        v.swap(1, 2);
    }
    v
}

/// GBI 0 and 1 scale `s`, `t` and `w` down where `w` changes too much from pixel to pixel, which
/// is so in slivers.
#[inline(always)]
fn calm(planes: [[i32; 4]; 3]) -> [[i32; 4]; 3] {
    let [_, dx, _, dy] = planes[2].map(|v| (v >> 16).unsigned_abs());
    let over = (dx + dy).saturating_sub(0x7FFF);
    if over < 0x20 {
        return planes;
    }
    let scale = i64::from(rcp((0x4000 + over) as i32)) << 14 >> 15;
    planes.map(|plane| plane.map(|v| ((i64::from(v) * scale) >> 16) as i32))
}

/// Packs four attributes as the RDP takes them: integer halves, then fractions.
#[inline(always)]
fn pack(dst: &mut [u64], ch: [[i32; 4]; 4]) {
    let half = |k: usize, sh: u32| {
        ch.iter().fold(0u64, |acc, c| (acc << 16) | u64::from((c[k] as u32 >> sh) & 0xFFFF))
    };
    for (slot, k, sh) in
        [(0, 0, 16), (1, 1, 16), (2, 0, 0), (3, 1, 0), (4, 2, 16), (5, 3, 16), (6, 2, 0), (7, 3, 0)]
    {
        dst[slot] = half(k, sh);
    }
}

#[inline(always)]
fn pair(hi: i32, lo: i32) -> u64 {
    (u64::from(hi as u32) << 32) | u64::from(lo as u32)
}

/// Builds the RDP command of a triangle in `out` and gives its length, or 0 if it is not drawn.
pub(crate) fn triangle(
    corners: [&Vertex; 3],
    style: &TriStyle,
    f3dex: bool,
    out: &mut [u64; 22],
) -> usize {
    let arith = style.arith;
    let mut rounded = corners.map(|v| *v);
    if style.whole_lines {
        rounded.iter_mut().for_each(|v| v.y = (v.y + 2) & !3);
    }
    let corners = rounded.each_ref();
    let [a, b, c] = corners;
    let turn = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
    if turn == 0 || (turn < 0 && style.cull_front) || (turn > 0 && style.cull_back) {
        return 0;
    }
    let v = sort_corners(corners, arith, f3dex, style.reject);
    let [v0, v1, v2] = v;
    let (y0, y1, y2) = (v0.y, v1.y, v2.y);
    let (dxm, dym, dxh, dyh) = (v1.x - v0.x, y1 - y0, v2.x - v0.x, y2 - y0);
    let area = dxm * dyh - dxh * dym;
    if area == 0 {
        return 0;
    }
    let slope_h = slope(dxh, dyh, style);
    let slope_m = slope(dxm, dym, style);
    let slope_l = slope(v2.x - v1.x, y2 - y1, style);
    let frac = y0 & 3;
    let start = |s: i32| -> i32 {
        let back = match arith {
            Arith::Gbi2(Gbi2Rev::V203 | Gbi2Rev::V205) => (-i64::from(frac) * i64::from(s)) >> 2,
            _ => -i64::from(frac) * i64::from(s >> 3) * 2,
        };
        ((i64::from(v0.x) << 14) + back) as i32
    };
    let op =
        0xC8 | u64::from(style.shade) << 2 | u64::from(style.texture) << 1 | u64::from(style.depth);
    let y14 = |y: i32| u64::from(y as u32 & 0x3FFF);
    out[0] = op << 56
        | u64::from(area > 0) << 55
        | u64::from(style.tile_bits) << 48
        | y14(y2) << 32
        | y14(y1) << 16
        | y14(y0);
    out[1] = pair(v1.x << 14, slope_l);
    out[2] = pair(start(slope_h), slope_h);
    out[3] = pair(start(slope_m), slope_m);
    let mut len = 4;
    if !(style.shade || style.texture || style.depth) {
        return len;
    }
    let plane = Plane {
        dxm: i64::from(dxm),
        dym: i64::from(dym),
        dxh: i64::from(dxh),
        dyh: i64::from(dyh),
        inv: inv_area(area, arith, style.rejects_in_gbi_1()),
        line: style.rejects_in_gbi_1().then(|| line_reciprocal(dyh)),
        slope_h: i64::from(slope_h),
        frac: i64::from(frac),
        arith,
    };
    if style.shade {
        let round = if style.rejects_in_gbi_1() { 0 } else { 0x8000 };
        // With flat shading, GBI 2 keeps the alpha smooth, and F3DFLX.Rej does not.
        let smooth_alpha = match arith {
            Arith::Gbi1 => false,
            Arith::Gbi2(rev) => !(style.reject && rev == Gbi2Rev::V203),
        };
        let ch = std::array::from_fn(|k| match style.flat {
            Some(rgba) if k < 3 || !smooth_alpha => [(i32::from(rgba[k]) << 16) + round, 0, 0, 0],
            _ => {
                let [at, dx, de, dy] = plane.solve(v.map(|v| i32::from(v.rgba[k]) << 16), round);
                [at, dx, de, if style.rejects_in_gbi_1() { 0 } else { dy }]
            }
        });
        pack(&mut out[len..len + 8], ch);
        len += 8;
    }
    if style.texture {
        let ch = if style.low_precision {
            let st = |k: usize| {
                let ch = plane.solve(v.map(|v| i32::from(v.st[k]) << 16), 0);
                [ch[0], ch[1], ch[2], 0]
            };
            [st(0), st(1), [0x7FFF << 16, 0, 0, 0], [0; 4]]
        } else {
            let w = w_weights(&v, style);
            // F3DLX.Rej 1.23 starts from the whole part.
            let cut = if style.rejects_in_gbi_1() { 0xFFFF } else { 0 };
            let weighted = |a: [i32; 3]| {
                let a: [i32; 3] = std::array::from_fn(|i| a[i].wrapping_mul(w[i]));
                plane.solve(a, -(a[0] & cut))
            };
            let st = |k: usize| weighted(v.map(|v| i32::from(v.st[k])));
            let planes = [st(0), st(1), weighted([0x7FFF; 3])];
            let [s, t, w] = if arith == Arith::Gbi1 { calm(planes) } else { planes };
            [s, t, w, [0; 4]]
        };
        pack(&mut out[len..len + 8], ch);
        len += 8;
    }
    if style.depth {
        let [z, dx, de, dy] = plane.solve_scaled(v.map(|v| v.z), 0, 5);
        out[len] = pair(z, dx);
        out[len + 1] = pair(de, dy);
        len += 2;
    }
    len
}

/// A corner of a sprite: its place in quarters of a pixel and in the texture, in 1/32 texels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpriteCorner {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) st: [i32; 2],
}

/// Slope of a sprite's edge in 16.16. S2DEX refines the reciprocal of the height once, and counts a
/// flat edge as half a line high. 1.03 does neither.
fn sprite_slope(dx: i32, dy: i32, old: bool) -> i32 {
    let r = i64::from(rcp(dy));
    let dx = i64::from(dx);
    if old {
        return if dy == 0 { 0 } else { sat32((dx * r) >> 16 << 1) };
    }
    let refined = sat_upper((2 * r * ((2 << 16) - ((i64::from(dy) * 2 * r) >> 16))) >> 16);
    sat32((dx * refined) >> 16)
}

/// The RDP command of half a turned sprite, or `None` if it has no area. `old` is S2DEX 1.03,
/// and `first` the half with the highest corner.
pub(crate) fn sprite_triangle(
    tile: u8,
    mut v: [SpriteCorner; 3],
    old: bool,
    first: bool,
) -> Option<[u64; 12]> {
    v.sort_by_key(|c| c.y);
    let [v0, v1, v2] = v;
    let (dxm, dym, dxh, dyh) = (v1.x - v0.x, v1.y - v0.y, v2.x - v0.x, v2.y - v0.y);
    let area = dxm * dyh - dxh * dym;
    if area == 0 {
        return None;
    }
    let slope_h = sprite_slope(dxh, dyh, old);
    let slope_m = sprite_slope(dxm, dym, old);
    let slope_l = sprite_slope(v2.x - v1.x, v2.y - v1.y, old);
    let frac = v0.y & 3;
    let start = |slope: i32| {
        let back = if old {
            (-i64::from(frac) * i64::from(slope)) >> 2
        } else {
            -i64::from(frac) * i64::from(slope >> 2)
        };
        (v0.x << 14).wrapping_add(back as i32)
    };
    // The reciprocal of the area is not refined, and gradients are cut to steps of 8.
    // 1.03 reckons the first of the two with the signs turned round, which only the rounding shows.
    let turned = old && first;
    let inv = i64::from(rcp(if turned { area >> 1 } else { -area >> 1 }));
    let texture = |k: usize| {
        let (d1, d2) = (v1.st[k] - v0.st[k], v2.st[k] - v0.st[k]);
        let gradient = |a: i32, b: i32, c: i32, d: i32| {
            let cross = i64::from(a) * i64::from(b) - i64::from(c) * i64::from(d);
            let cross = if turned { cross } else { -cross };
            sat32((cross * inv) >> 17 << 3)
        };
        let dx = gradient(d1, dyh, d2, dym);
        // 1.03 cuts this one the other way.
        let dy = if old { -gradient(d1, dxh, d2, dxm) } else { gradient(d2, dxm, d1, dxh) };
        let de = sat32(i64::from(dy) + ((i64::from(dx) * i64::from(slope_h)) >> 16));
        let back = ((-i64::from(frac) * i64::from(de)) >> 2) as i32;
        [(v0.st[k] << 16).wrapping_add(back), dx, de, dy]
    };
    let y14 = |y: i32| u64::from(y as u32 & 0x3FFF);
    let mut out = [0; 12];
    out[0] = 0x0A << 56
        | u64::from(area > 0) << 55
        | u64::from(tile) << 48
        | y14(v2.y) << 32
        | y14(v1.y) << 16
        | y14(v0.y);
    out[1] = pair(v1.x << 14, slope_l);
    out[2] = pair(start(slope_h), slope_h);
    // The minor edge starts one unit further unless the major one goes to the left.
    let further = i32::from(!old && slope_h >= 0);
    out[3] = pair(start(slope_m) + further, slope_m);
    let w = if old { 1 << 16 } else { 0x7FFF << 16 };
    pack(&mut out[4..], [texture(0), texture(1), [w, 0, 0, 0], [0; 4]]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(arith: Arith, whole_lines: bool, reject: bool) -> TriStyle {
        TriStyle {
            arith,
            shade: true,
            texture: false,
            depth: false,
            tile_bits: 0,
            flat: None,
            cull_front: false,
            cull_back: false,
            whole_lines,
            reject,
            low_precision: false,
        }
    }

    const V203: Arith = Arith::Gbi2(Gbi2Rev::V203);
    const V207: Arith = Arith::Gbi2(Gbi2Rev::V207);
    const V208: Arith = Arith::Gbi2(Gbi2Rev::V208);

    #[test]
    fn an_edge_longer_than_a_number_holds_is_cut_as_if_it_ended_at_the_limit() {
        let far = |units: i64| units << 16;
        assert_eq!(crossing(far(100), far(-300), Arith::Gbi2(Gbi2Rev::V205)), 0x4000);
        assert_eq!(crossing(far(100), far(-300), Arith::Gbi1), 0x4003);
        let cut = crossing(far(0x4000), far(-0x6000), Arith::Gbi2(Gbi2Rev::V205));
        assert_eq!(cut, 0x8000);
    }

    #[test]
    fn a_flat_edge_stops_at_the_limit_of_its_version() {
        // 122.5 pixels to the side, as the microcodes gave it.
        let flat = |s: TriStyle| slope(490, 0, &s) >> 16;
        assert_eq!(flat(style(Arith::Gbi1, false, false)), 460);
        assert_eq!(flat(style(V203, false, false)), 460);
        assert_eq!(flat(style(V207, false, false)), 256);
        assert_eq!(flat(style(V208, false, false)), 256);
        assert_eq!(slope(490, 0, &style(V203, true, true)), 32_112_517);
        assert_eq!(slope(490, 0, &style(V208, true, true)), 32_112_517);
        assert_eq!(flat(style(V208, false, true)), 489);
    }

    #[test]
    fn f3dlx_rej_2_08_and_f3dlp_rej_divide_by_whole_lines() {
        for (arith, slopes) in [(Arith::Gbi1, [142_527, -499_682]), (V208, [142_527, -499_682])] {
            let by_lines = style(arith, true, true);
            assert_eq!([slope(87, 40, &by_lines), slope(-122, 16, &by_lines)], slopes);
        }
        assert_eq!(slope(87, 40, &style(Arith::Gbi1, true, false)), 142_538);
    }

    #[test]
    fn gbi_1_scales_a_sliver_down_as_a_whole() {
        // What F3DEX 1.21 gave beside the values before scaling.
        let before = [137_113_512, -979_550_495, 0, i32::MIN];
        let [_, _, after] = calm([[0; 4], [0; 4], before]);
        assert!((after[0] - 71_716_156).abs() < 20_000, "{after:?}");
        assert_eq!(after[1], -512_285_060);
        let steady = [0x3FFF_0000, 0x0100_0000, 0, -0x0100_0000];
        assert_eq!(calm([steady; 3]), [steady; 3]);
    }
}
