//! Triangles, from the RDP's edges and slopes to three corners.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `decodeTriangles` in `gbi/rt64_gbi_rdp.cpp`.

use crate::workload::Vertex;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Triangle {
    pub tile: u32,
    /// How many tiles its levels of detail go through.
    pub levels: u32,
    pub vertices: [Vertex; 3],
}

/// The upper and the lower half of a word as 32-bit numbers.
fn halves(w: u64) -> (u32, u32) {
    ((w >> 32) as u32, w as u32)
}

/// A 14-bit number of quarters of a pixel.
fn row(v: u32) -> f32 {
    f32::from(((v as u16) << 2) as i16 >> 2) / 4.0
}

/// A 16.16 fixed-point number.
fn fixed(v: u32) -> f32 {
    v as i32 as f32 / 65536.0
}

/// Four 16.16 numbers, with the whole parts in one word and the fractions in another.
fn four(whole: u64, fraction: u64) -> [f32; 4] {
    [48, 32, 16, 0]
        .map(|s| fixed((((whole >> s) & 0xFFFF) as u32) << 16 | ((fraction >> s) & 0xFFFF) as u32))
}

/// A value at each corner: at the start of the major edge, along that edge, and along a row.
struct Slopes {
    /// The distance of the corners from the start, in rows.
    down: [f32; 3],
    /// How far the third corner is from the major edge.
    across: f32,
}

impl Slopes {
    fn corners(&self, base: f32, along: f32, dx: f32) -> [f32; 3] {
        let at = |i: usize| base + along * self.down[i];
        [at(0), at(1), at(2) + dx * self.across]
    }
}

/// A triangle command, or `None` if words are missing.
pub(crate) fn decode(words: &[u64], perspective: bool) -> Option<Triangle> {
    let kind = (words.first()? >> 56) as u32;
    let (depth, textured, shaded) = (kind & 1 != 0, kind & 2 != 0, kind & 4 != 0);
    let (edges, mut rest) = words.split_at_checked(4)?;
    let (w0, w1) = halves(edges[0]);
    let (yl, ym, yh) = (row(w0 & 0xFFFF), row(w1 >> 16), row(w1 & 0xFFFF));
    let xl = fixed(halves(edges[1]).0);
    let (xh, dxhdy) = (fixed(halves(edges[2]).0), fixed(halves(edges[2]).1));

    // The major edge starts on the whole row above the first corner.
    let floor = yh.floor();
    let intercept = xh - dxhdy * floor;
    let on_edge = |y: f32| dxhdy * y + intercept;
    let slopes = Slopes { down: [yh - floor, yl - floor, ym - floor], across: xl - on_edge(ym) };
    let mut vertices = [(on_edge(yh), yh), (on_edge(yl), yl), (xl, ym)]
        .map(|(x, y)| Vertex { position: [x, y, 0.0, 1.0], ..Vertex::default() });

    if shaded {
        let (c, after) = rest.split_at_checked(8)?;
        rest = after;
        let (base, dx, along) = (four(c[0], c[2]), four(c[1], c[3]), four(c[4], c[6]));
        for i in 0..4 {
            for (v, value) in vertices.iter_mut().zip(slopes.corners(base[i], along[i], dx[i])) {
                v.color[i] = value / 255.0;
            }
        }
    }
    if textured {
        let (c, after) = rest.split_at_checked(8)?;
        rest = after;
        let (base, dx, along) = (four(c[0], c[2]), four(c[1], c[3]), four(c[4], c[6]));
        let [s, t, w] = [0, 1, 2].map(|i| slopes.corners(base[i], along[i], dx[i]));
        for (i, v) in vertices.iter_mut().enumerate() {
            if perspective {
                // One over the depth. It is above 0 in every triangle that can be seen.
                let w = w[i].max(1.0 / 65536.0);
                v.position[3] = 65_536_000.0 / w;
                v.texel = [s[i] / w * 1024.0, t[i] / w * 1024.0];
            } else {
                v.texel = [s[i] / 16.0, t[i] / 16.0];
            }
        }
    }
    if depth {
        let c = rest.get(..2)?;
        let scale = |v: u32| fixed(v) / 32768.0;
        let (base, dx) = halves(c[0]);
        let along = halves(c[1]).0;
        let z = slopes.corners(scale(base), scale(along), scale(dx));
        for (v, z) in vertices.iter_mut().zip(z) {
            v.position[2] = z;
        }
    }
    Some(Triangle { tile: (w0 >> 16) & 7, levels: ((w0 >> 19) & 7) + 1, vertices })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_become_corners() {
        // (10, 5), (10, 25) on the major edge and (30, 15).
        let y = |v: u64| v * 4;
        let words = [
            0x08 << 56 | y(25) << 32 | y(15) << 16 | y(5),
            30 << 48 | 0xFFFE_0000,
            10 << 48,
            10 << 48 | 2 << 16,
        ];
        let t = decode(&words, false).unwrap();
        let corners = t.vertices.map(|v| (v.position[0], v.position[1]));
        assert_eq!(corners, [(10.0, 5.0), (10.0, 25.0), (30.0, 15.0)]);
        assert_eq!((t.tile, t.levels), (0, 1));
        assert!(decode(&words[..3], false).is_none());
    }
}
