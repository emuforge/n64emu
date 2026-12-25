//! Writes RDP commands.

/// `SetOtherModes`' lower half for draws that replace what is there.
pub const OPAQUE: u32 = 0x0F0A_4200;
/// For draws that are mixed with what is there by their alpha.
pub const TRANSLUCENT: u32 = 0x0050_4240;
/// Depth is compared and written.
pub const DEPTH: u32 = 0x30;
/// The upper half's bits for copy mode.
pub const COPY: u32 = 2 << 20;
const FILL: u32 = 3 << 20;
/// No dither, and filters that leave texels as they are.
const PLAIN: u32 = 0xCF0;

/// What the combiner gives: the primitive's color, the shade or a texel.
pub const PRIMITIVE: u64 = 3;
pub const SHADE: u64 = 4;
pub const TEXEL: u64 = 1;

const RGBA16: u64 = 2;
/// A format and a size: 16 bits of intensity and alpha.
pub const IA16: u64 = 3 << 2 | 2;

/// A corner of a triangle, in pixels, with what it has.
#[derive(Clone, Copy, Debug, Default)]
pub struct Corner {
    pub x: f32,
    pub y: f32,
    pub z: Option<f32>,
    pub color: Option<[f32; 4]>,
    pub texel: Option<[f32; 2]>,
}

impl Corner {
    pub fn at(x: f32, y: f32) -> Corner {
        Corner { x, y, ..Corner::default() }
    }
}

#[derive(Default)]
pub struct List {
    pub words: Vec<u64>,
}

fn fixed(v: f32) -> u64 {
    u64::from(((f64::from(v) * 65536.0) as i64) as u32)
}

/// Four numbers as whole parts in one word and fractions in another.
fn four(v: [f32; 4]) -> (u64, u64) {
    v.into_iter().map(fixed).fold((0, 0), |(w, f), v| (w << 16 | v >> 16, f << 16 | v & 0xFFFF))
}

impl List {
    pub fn new() -> List {
        List::default()
    }

    fn put(&mut self, kind: u64, rest: u64) -> &mut Self {
        self.words.push(kind << 56 | rest);
        self
    }

    pub fn color_image(&mut self, address: u32, width: u32) -> &mut Self {
        self.put(0x3F, RGBA16 << 51 | u64::from(width - 1) << 32 | u64::from(address))
    }

    pub fn depth_image(&mut self, address: u32) -> &mut Self {
        self.put(0x3E, u64::from(address))
    }

    pub fn scissor(&mut self, left: u32, top: u32, right: u32, bottom: u32) -> &mut Self {
        let [l, t, r, b] = [left, top, right, bottom].map(|v| u64::from(v) * 4);
        self.put(0x2D, l << 44 | t << 32 | r << 12 | b)
    }

    pub fn modes(&mut self, high: u32, low: u32) -> &mut Self {
        self.put(0x2F, u64::from(high | PLAIN) << 32 | u64::from(low))
    }

    /// Changes the dither of the modes that were set last: 2 is noise, and 3 is none.
    pub fn dither(&mut self, color: u64, alpha: u64) -> &mut Self {
        if let Some(modes) = self.words.last_mut() {
            *modes = *modes & !(0xF << 36) | color << 38 | alpha << 36;
        }
        self
    }

    /// Fills a rectangle in fill mode.
    pub fn fill(&mut self, color: u16, area: [u32; 4]) -> &mut Self {
        let color = u64::from(color);
        self.modes(FILL, 0).put(0x37, color << 16 | color);
        let [left, top, right, bottom] = area;
        self.rectangle([left, top, right - 1, bottom - 1])
    }

    /// A rectangle as the command has it: in one or two cycles, its end is not in it.
    pub fn rectangle(&mut self, area: [u32; 4]) -> &mut Self {
        let [left, top, right, bottom] = area.map(|v| u64::from(v) * 4);
        self.put(0x36, right << 44 | bottom << 32 | left << 12 | top)
    }

    /// Both cycles give this input as it is.
    pub fn combine(&mut self, input: u64) -> &mut Self {
        let zeros = 15 << 52 | 31 << 47 | 7 << 44 | 7 << 41 | 15 << 37 | 31 << 32;
        let more = 15 << 28 | 15 << 24 | 7 << 21 | 7 << 18 | 7 << 12 | 7 << 3;
        let adds = input << 15 | input << 9 | input << 6 | input;
        self.put(0x3C, zeros | more | adds)
    }

    pub fn primitive(&mut self, rgba: u32) -> &mut Self {
        self.put(0x3A, u64::from(rgba))
    }

    /// The blend color, of which alpha tests use the alpha.
    pub fn blend(&mut self, rgba: u32) -> &mut Self {
        self.put(0x39, u64::from(rgba))
    }

    /// Loads a texture of 16-bit colors, whose rows are one after the other, for tile 0.
    pub fn load(&mut self, address: u32, width: u32, height: u32) -> &mut Self {
        self.load_part(address, width, [0, 0, width, height])
    }

    pub fn load_part(&mut self, address: u32, width: u32, part: [u32; 4]) -> &mut Self {
        self.put(0x3D, RGBA16 << 51 | u64::from(width - 1) << 32 | u64::from(address));
        let columns = part[2] - part[0];
        self.tile(7, RGBA16, columns);
        let [left, top, right, bottom] = part.map(u64::from);
        let size = left << 46 | top << 34 | (right - 1) << 14 | (bottom - 1) << 2;
        self.put(0x34, 7 << 24 | size);
        self.tile(0, RGBA16, columns).put(0x32, size)
    }

    /// Tile 0 has these rows of 16-bit texels in another format.
    pub fn tile_format(&mut self, format: u64, columns: u32) -> &mut Self {
        self.tile(0, format, columns)
    }

    /// Tile 0 has these rows of 16-bit colors, and repeats only after more texels than TMEM has.
    pub fn endless_tile(&mut self, columns: u32) -> &mut Self {
        let line = u64::from(columns * 2).div_ceil(8);
        self.put(0x35, RGBA16 << 51 | line << 41 | 15 << 14 | 15 << 4).put(0x32, 0)
    }

    fn tile(&mut self, index: u64, format: u64, columns: u32) -> &mut Self {
        let line = u64::from(columns * 2).div_ceil(8);
        self.put(0x35, format << 51 | line << 41 | index << 24 | 2 << 18 | 2 << 8)
    }

    /// `step`: texels from one pixel to the next. In copy mode it is four times that, and the last row and column are in the command.
    pub fn texture_rectangle(&mut self, area: [u32; 4], texel: [u32; 2], step: f32) -> &mut Self {
        let last = u32::from(step == 4.0);
        let [left, top, right, bottom] =
            [area[0], area[1], area[2] - last, area[3] - last].map(|v| u64::from(v) * 4);
        self.put(0x24, right << 44 | bottom << 32 | left << 12 | top);
        let [s, t] = texel.map(|v| u64::from(v) * 32);
        let dsdx = (step * 1024.0) as u64;
        let dtdy = if last == 1 { 1024 } else { dsdx };
        self.words.push(s << 48 | t << 32 | dsdx << 16 | dtdy);
        self
    }

    pub fn full_sync(&mut self) -> &mut Self {
        self.put(0x29, 0)
    }

    /// As [`Self::triangle`], with slopes that lack the bits in `rough`, as the RSP's do.
    pub fn rounded_triangle(&mut self, corners: [Corner; 3], rough: i32) -> &mut Self {
        let at = self.words.len();
        self.triangle(corners);
        let start = (self.words[at] & 0x3FFF) % 4;
        for (i, edge) in self.words[at + 1..at + 4].iter_mut().enumerate() {
            let slope = *edge as i32;
            let rounded = slope & !rough;
            // The two that start on a whole row still go through the first corner.
            let above =
                if i == 0 { 0 } else { (i64::from(slope - rounded) * start as i64 / 4) as i32 };
            let x = (*edge >> 32) as i32 + above;
            *edge = u64::from(x as u32) << 32 | u64::from(rounded as u32);
        }
        self
    }

    /// A triangle as edges and slopes. Its corners have whole or quarter rows.
    pub fn triangle(&mut self, mut corners: [Corner; 3]) -> &mut Self {
        corners.sort_by(|a, b| a.y.total_cmp(&b.y));
        let [h, m, l] = corners;
        let slope = |a: Corner, b: Corner| if b.y > a.y { (b.x - a.x) / (b.y - a.y) } else { 0.0 };
        let (major, upper, lower) = (slope(h, l), slope(h, m), slope(m, l));
        let floor = h.y.floor();
        let kind = 8
            | u64::from(h.color.is_some()) << 2
            | u64::from(h.texel.is_some()) << 1
            | u64::from(h.z.is_some());
        let left = u64::from(m.x > h.x + major * (m.y - h.y));
        let y = |v: f32| u64::from((v * 4.0) as u32);
        self.put(kind, left << 55 | y(l.y) << 32 | y(m.y) << 16 | y(h.y));
        self.words.extend([
            fixed(m.x) << 32 | fixed(lower),
            fixed(h.x - major * (h.y - floor)) << 32 | fixed(major),
            fixed(h.x - upper * (h.y - floor)) << 32 | fixed(upper),
        ]);
        // How a value changes along a row, down a column and along the major edge, and what it is where that starts.
        let area = (m.x - h.x) * (l.y - h.y) - (l.x - h.x) * (m.y - h.y);
        let plane = |v: [f32; 3]| {
            let dx = ((v[1] - v[0]) * (l.y - h.y) - (v[2] - v[0]) * (m.y - h.y)) / area;
            let dy = ((v[2] - v[0]) * (m.x - h.x) - (v[1] - v[0]) * (l.x - h.x)) / area;
            let along = dy + dx * major;
            [v[0] - along * (h.y - floor), dx, along, dy]
        };
        let mut planes = |values: [[f32; 3]; 4]| {
            let p = values.map(plane);
            let [base, dx, along, dy] = [0, 1, 2, 3].map(|k| four(p.map(|v| v[k])));
            let words = [base.0, dx.0, base.1, dx.1, along.0, dy.0, along.1, dy.1];
            self.words.extend(words);
        };
        if let [Some(a), Some(b), Some(c)] = corners.map(|c| c.color) {
            planes([0, 1, 2, 3].map(|i| [a[i], b[i], c[i]]));
        }
        if let [Some(a), Some(b), Some(c)] = corners.map(|c| c.texel) {
            let axis = |i: usize| [a[i], b[i], c[i]].map(|v| v * 32.0);
            planes([axis(0), axis(1), [0.0; 3], [0.0; 3]]);
        }
        if let [Some(a), Some(b), Some(c)] = corners.map(|c| c.z) {
            let [base, dx, along, dy] = plane([a, b, c].map(|v| v * 32768.0));
            self.words.extend([fixed(base) << 32 | fixed(dx), fixed(along) << 32 | fixed(dy)]);
        }
        self
    }
}
