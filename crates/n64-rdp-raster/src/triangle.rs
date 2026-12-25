//! Triangles, from the RDP's edges and slopes to three corners.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `decodeTriangles` in `gbi/rt64_gbi_rdp.cpp`.

use crate::workload::Vertex;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Triangle {
    pub tile: u32,
    /// How many tiles its levels of detail go through.
    pub levels: u32,
    vertices: [Vertex; MOST],
    count: usize,
}

impl Triangle {
    /// Three for each piece.
    pub fn vertices(&self) -> &[Vertex] {
        &self.vertices[..self.count]
    }
}

/// The corners of three pieces.
const MOST: usize = 9;

/// Ends of edges that are not further apart than this many pixels are one corner.
const SAME: f64 = 1.0 / 4096.0;

/// An end of an edge that is not further than this from a quarter of a pixel is there. It is an eighth of an output pixel at 4x.
const NEAR: f64 = 1.0 / 32.0;

/// The upper and the lower half of a word as 32-bit numbers.
fn halves(w: u64) -> (u32, u32) {
    ((w >> 32) as u32, w as u32)
}

/// A 14-bit number of quarters of a pixel.
fn row(v: u32) -> f64 {
    f64::from(((v as u16) << 2) as i16 >> 2) / 4.0
}

/// A 16.16 fixed-point number.
fn fixed(v: u32) -> f64 {
    f64::from(v as i32) / 65536.0
}

/// Four 16.16 numbers, with the whole parts in one word and the fractions in another.
fn four(whole: u64, fraction: u64) -> [f64; 4] {
    [48, 32, 16, 0]
        .map(|s| fixed((((whole >> s) & 0xFFFF) as u32) << 16 | ((fraction >> s) & 0xFFFF) as u32))
}

type Point = [f64; 2];

/// A place that an edge starts at or ends at. The RSP has corners in quarters of a pixel, and an edge ends beside them because its slope is
/// rounded. What an end becomes depends only on its own edge, so it is the same in both triangles that share the edge.
fn corner(x: f64, y: f64) -> Point {
    let quarter = (x * 4.0).round() / 4.0;
    [if (x - quarter).abs() <= NEAR { quarter } else { x }, y]
}

/// The three edges, each a line with a place and a slope of its own. Triangles that share an edge have the same line for it. But slopes are
/// rounded, so the lines of one triangle do not meet in its corners: at the lower end of a high one, they can be a tenth of a pixel apart.
struct Edges {
    /// The first row, that of the corner between the other two, and the last one.
    rows: [f64; 3],
    /// Where the edge from the first to the last row starts, and its slope. It starts on the whole row above the first corner.
    major: Point,
    /// The edge from the first corner, which starts on the same row.
    upper: Point,
    /// The edge to the last corner, which starts at the one in between.
    lower: Point,
    /// 1 if the other two are to the right of the major edge, and otherwise -1.
    side: f64,
}

impl Edges {
    fn floor(&self) -> f64 {
        self.rows[0].floor()
    }

    fn on_major(&self, y: f64) -> f64 {
        self.major[0] + self.major[1] * (y - self.floor())
    }

    /// Triangles that have every edge on its own line. One is the triangle, and the others are what is between ends that do not meet. All of
    /// them go around in the same direction.
    fn pieces(&self) -> ([Point; MOST], usize) {
        let [top, middle, bottom] = self.rows;
        let first = corner(self.on_major(top), top);
        let upper = corner(self.upper[0] + self.upper[1] * (middle - self.floor()), middle);
        let lower = corner(self.lower[0], middle);
        let mut last = corner(self.lower[0] + self.lower[1] * (bottom - middle), bottom);
        let mut end = corner(self.on_major(bottom), bottom);
        let slope = if top < bottom { (end[0] - first[0]) / (bottom - top) } else { 0.0 };
        let major = |y: f64| [first[0] + slope * (y - top), y];
        let gap = |a: Point, b: Point| (a[0] - b[0]) * self.side;
        // Below the row where the lines cross there is nothing.
        let (open, crossed) = (gap(lower, major(middle)), gap(last, end));
        if crossed < 0.0 {
            let y = middle + (bottom - middle) * (open / (open - crossed)).clamp(0.0, 1.0);
            end = major(y);
            last = end;
        }

        let mut points = [Point::default(); MOST];
        let mut count = 0;
        let mut add = |corners: [Point; 3]| {
            points[count..count + 3].copy_from_slice(&corners);
            count += 3;
        };
        // Without rows below the middle one there is no such piece. One without an area can make llvmpipe leave out the triangle before it.
        let apart = middle < bottom && gap(last, end) > SAME;
        if top < middle && gap(upper, lower) >= -SAME {
            add([first, end, lower]);
            if gap(upper, lower) > SAME {
                add([first, lower, upper]);
            }
            if apart {
                add([lower, end, last]);
            }
        } else {
            if top < middle {
                add([first, end, upper]);
            }
            // The lower part starts with a row that is wider than where the upper one ends.
            let from = if top < middle { upper } else { first };
            add([from, last, lower]);
            if apart {
                add([from, end, last]);
            }
        }
        (points, count)
    }
}

/// A value of the triangle's plane: on the major edge's start, along that edge, and along a row.
struct Plane {
    base: f64,
    along: f64,
    dx: f64,
}

/// A triangle command, or `None` if words are missing.
pub(crate) fn decode(words: &[u64], perspective: bool) -> Option<Triangle> {
    let kind = (words.first()? >> 56) as u32;
    let (depth, textured, shaded) = (kind & 1 != 0, kind & 2 != 0, kind & 4 != 0);
    let (commands, mut rest) = words.split_at_checked(4)?;
    let (w0, w1) = halves(commands[0]);
    let line = |i: usize| {
        let (start, slope) = halves(commands[i]);
        [fixed(start), fixed(slope)]
    };
    let edges = Edges {
        rows: [row(w1 & 0xFFFF), row(w1 >> 16), row(w0 & 0xFFFF)],
        lower: line(1),
        major: line(2),
        upper: line(3),
        side: if w0 & (1 << 23) != 0 { 1.0 } else { -1.0 },
    };
    let (points, count) = edges.pieces();
    let at = |p: &Plane, [x, y]: Point| {
        p.base + p.along * (y - edges.floor()) + p.dx * (x - edges.on_major(y))
    };
    let mut vertices = points
        .map(|[x, y]| Vertex { position: [x as f32, y as f32, 0.0, 1.0], ..Vertex::default() });
    let corners = || points.into_iter().take(count);
    let planes = |c: &[u64]| {
        let (base, dx, along) = (four(c[0], c[2]), four(c[1], c[3]), four(c[4], c[6]));
        [0, 1, 2, 3].map(|i| Plane { base: base[i], along: along[i], dx: dx[i] })
    };

    if shaded {
        let (c, after) = rest.split_at_checked(8)?;
        rest = after;
        let planes = planes(c);
        for (v, point) in vertices.iter_mut().zip(corners()) {
            v.color = [0, 1, 2, 3].map(|i| (at(&planes[i], point) / 255.0) as f32);
        }
    }
    if textured {
        let (c, after) = rest.split_at_checked(8)?;
        rest = after;
        let [s, t, w, _] = planes(c);
        for (v, point) in vertices.iter_mut().zip(corners()) {
            let (s, t) = (at(&s, point), at(&t, point));
            if perspective {
                // One over the depth. It is above 0 in every triangle that can be seen.
                let w = at(&w, point).max(1.0 / 65536.0);
                v.position[3] = (65_536_000.0 / w) as f32;
                v.texel = [s / w * 1024.0, t / w * 1024.0].map(|v| v as f32);
            } else {
                v.texel = [s / 16.0, t / 16.0].map(|v| v as f32);
            }
        }
    }
    if depth {
        let c = rest.get(..2)?;
        let (base, dx) = halves(c[0]);
        let z = Plane { base: fixed(base), along: fixed(halves(c[1]).0), dx: fixed(dx) };
        for (v, point) in vertices.iter_mut().zip(corners()) {
            v.position[2] = (at(&z, point) / 32768.0) as f32;
        }
    }
    Some(Triangle { tile: (w0 >> 16) & 7, levels: ((w0 >> 19) & 7) + 1, vertices, count })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn y(v: f64) -> u64 {
        (v * 4.0) as u64
    }

    fn x(v: f64) -> u64 {
        u64::from((v * 65536.0) as i32 as u32)
    }

    fn corners(words: &[u64]) -> Vec<(f32, f32)> {
        let t = decode(words, false).unwrap();
        t.vertices().iter().map(|v| (v.position[0], v.position[1])).collect()
    }

    #[test]
    fn edges_become_corners() {
        // (10, 5), (10, 25) on the major edge and (30, 15).
        let words = [
            0x08 << 56 | 1 << 55 | y(25.0) << 32 | y(15.0) << 16 | y(5.0),
            x(30.0) << 32 | x(-2.0),
            x(10.0) << 32,
            x(10.0) << 32 | x(2.0),
        ];
        let t = decode(&words, false).unwrap();
        assert_eq!(corners(&words), [(10.0, 5.0), (10.0, 25.0), (30.0, 15.0)]);
        assert_eq!((t.tile, t.levels), (0, 1));
        assert!(decode(&words[..3], false).is_none());
    }

    #[test]
    fn an_edge_stays_on_its_line_when_the_major_one_ends_elsewhere() {
        // The upper left half of a square from (10, 0) to (30, 20). Its left edge is upright, and the slope of the long one is not exact.
        let words =
            [0x08 << 56 | y(20.0) << 32, x(10.0) << 32, x(30.0) << 32 | x(-0.99), x(30.0) << 32];
        let end = (30.0 - 20.0 * f64::from((-0.99 * 65536.0) as i32) / -65536.0) as f32;
        assert_eq!(
            corners(&words),
            [(30.0, 0.0), (10.0, 20.0), (10.0, 0.0), (30.0, 0.0), (end, 20.0), (10.0, 20.0)]
        );
        // And with the long edge past the corner, the two end where they cross.
        let words = [words[0], words[1], x(30.0) << 32 | x(-1.25), words[3]];
        assert_eq!(corners(&words), [(30.0, 0.0), (10.0, 16.0), (10.0, 0.0)]);
    }

    #[test]
    fn an_edge_that_ends_close_to_a_quarter_of_a_pixel_ends_there() {
        for slope in [-0.9999, -1.0, -1.0001] {
            let words = [
                0x08 << 56 | y(20.0) << 32,
                x(10.0) << 32,
                x(30.0) << 32 | x(slope),
                x(30.0) << 32,
            ];
            assert_eq!(corners(&words), [(30.0, 0.0), (10.0, 20.0), (10.0, 0.0)]);
        }
    }
}
