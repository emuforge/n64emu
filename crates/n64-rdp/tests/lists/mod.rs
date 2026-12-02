//! Command lists for the tests. All of them are made here: no game, dump or other project's list is used.
//!
//! A [`Scene`] is what a console would do with the RDP: write memory, give commands, wait, and take pictures. It is the same each time
//! for one name. `export` writes scenes as files, for a program that runs the original on them (see `docs/hw/rdp.md`).
// Each test program uses only a part of this module.
#![allow(dead_code)]

/// One thing that a scene does.
#[derive(Clone, Debug)]
pub enum Step {
    /// Bytes in the N64's order, written as a processor would.
    Write(u32, Vec<u8>),
    /// Whole commands.
    Commands(Vec<u64>),
    /// Waits for all commands.
    Finish,
    /// Takes a picture.
    Picture([u32; 14]),
}

/// A list with a name.
#[derive(Clone, Debug)]
pub struct Scene {
    pub name: String,
    pub size: u32,
    pub steps: Vec<Step>,
    /// It uses the RDP's or the VI's noise, which is no fact about the hardware.
    pub noise: bool,
}

/// Numbers that are the same each time (SplitMix64, from its published constants).
#[derive(Clone)]
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// From 0 up to `end - 1`.
    pub fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }
    pub fn range(&mut self, first: i64, end: i64) -> i64 {
        first + self.below((end - first) as u64) as i64
    }
    pub fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
    pub fn bit(&mut self) -> u64 {
        self.next() & 1
    }
    pub fn bytes(&mut self, count: usize) -> Vec<u8> {
        (0..count.div_ceil(8)).flat_map(|_| self.next().to_be_bytes()).take(count).collect()
    }
}

/// What Set Other Modes sets. The fields that are not named are 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct Modes {
    pub cycle: u64,
    pub perspective: u64,
    pub detail: u64,
    pub sharpen: u64,
    pub lod: u64,
    pub tlut: u64,
    pub tlut_ia: u64,
    pub sample: u64,
    pub mid: u64,
    pub bilerp0: u64,
    pub bilerp1: u64,
    pub convert_one: u64,
    pub dither_color: u64,
    pub dither_alpha: u64,
    pub blend: u64,
    pub force_blend: u64,
    pub alpha_coverage: u64,
    pub coverage_alpha: u64,
    pub z_mode: u64,
    pub coverage_mode: u64,
    pub color_on_coverage: u64,
    pub read: u64,
    pub z_update: u64,
    pub z_compare: u64,
    pub aa: u64,
    pub z_primitive: u64,
    pub alpha_dither_compare: u64,
    pub alpha_compare: u64,
}

impl Modes {
    /// Modes that are drawn at random, for drawing with one or two cycles.
    pub fn random(r: &mut Random, noise: bool) -> Modes {
        let dither =
            |r: &mut Random| if noise { r.below(4) } else { [0, 1, 3][r.below(3) as usize] };
        Modes {
            cycle: r.bit(),
            perspective: r.bit(),
            detail: u64::from(r.chance(4)),
            sharpen: u64::from(r.chance(4)),
            lod: r.bit(),
            tlut: 0,
            tlut_ia: r.bit(),
            sample: r.bit(),
            mid: r.bit(),
            bilerp0: u64::from(!r.chance(4)),
            bilerp1: u64::from(!r.chance(4)),
            convert_one: 0,
            dither_color: dither(r),
            dither_alpha: dither(r),
            blend: r.below(1 << 16),
            force_blend: r.bit(),
            alpha_coverage: r.bit(),
            coverage_alpha: r.bit(),
            z_mode: r.below(4),
            coverage_mode: r.below(4),
            color_on_coverage: r.bit(),
            read: r.bit(),
            z_update: r.bit(),
            z_compare: r.bit(),
            aa: r.bit(),
            z_primitive: u64::from(r.chance(5)),
            alpha_dither_compare: if noise { r.bit() } else { 0 },
            alpha_compare: u64::from(r.chance(3)),
        }
    }

    pub fn word(&self) -> u64 {
        0x2F << 56
            | self.cycle << 52
            | self.perspective << 51
            | self.detail << 50
            | self.sharpen << 49
            | self.lod << 48
            | self.tlut << 47
            | self.tlut_ia << 46
            | self.sample << 45
            | self.mid << 44
            | self.bilerp0 << 43
            | self.bilerp1 << 42
            | self.convert_one << 41
            | self.dither_color << 38
            | self.dither_alpha << 36
            | self.blend << 16
            | self.force_blend << 14
            | self.alpha_coverage << 13
            | self.coverage_alpha << 12
            | self.z_mode << 10
            | self.coverage_mode << 8
            | self.color_on_coverage << 7
            | self.read << 6
            | self.z_update << 5
            | self.z_compare << 4
            | self.aa << 3
            | self.z_primitive << 2
            | self.alpha_dither_compare << 1
            | self.alpha_compare
    }
}

/// One corner of a triangle. The position is in pixels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Corner {
    pub x: f64,
    pub y: f64,
    /// Red, green, blue and alpha (0 to 255), S, T and W (as 16-bit whole parts), and Z (0 to 32767).
    pub values: [f64; 8],
}

/// A value at the start of the long edge, and its steps along x, along that edge, and along y.
type Plane = (f64, f64, f64, f64);

/// Commands in their order.
#[derive(Clone, Debug, Default)]
pub struct List {
    pub words: Vec<u64>,
}

impl List {
    pub fn push(&mut self, word: u64) -> &mut List {
        self.words.push(word);
        self
    }
    pub fn sync_full(&mut self) -> &mut List {
        self.push(0x29 << 56)
    }
    pub fn pipe_sync(&mut self) -> &mut List {
        self.push(0x27 << 56)
    }
    /// `size`: 0 to 3, for 4, 8, 16 and 32 bits.
    pub fn color_image(&mut self, format: u64, size: u64, width: u64, address: u32) -> &mut List {
        self.push(0x3F << 56 | format << 53 | size << 51 | (width - 1) << 32 | u64::from(address))
    }
    pub fn depth_image(&mut self, address: u32) -> &mut List {
        self.push(0x3E << 56 | u64::from(address))
    }
    pub fn texture_image(&mut self, format: u64, size: u64, width: u64, address: u32) -> &mut List {
        self.push(0x3D << 56 | format << 53 | size << 51 | (width - 1) << 32 | u64::from(address))
    }
    /// In quarters of a pixel.
    pub fn scissor(
        &mut self,
        xh: u64,
        yh: u64,
        xl: u64,
        yl: u64,
        field: u64,
        odd: u64,
    ) -> &mut List {
        self.push(0x2D << 56 | xh << 44 | yh << 32 | field << 25 | odd << 24 | xl << 12 | yl)
    }
    pub fn modes(&mut self, modes: &Modes) -> &mut List {
        self.push(modes.word())
    }
    pub fn fill_color(&mut self, color: u32) -> &mut List {
        self.push(0x37 << 56 | u64::from(color))
    }
    /// 0x38 fog, 0x39 blend, 0x3B environment.
    pub fn color(&mut self, command: u64, color: u32) -> &mut List {
        self.push(command << 56 | u64::from(color))
    }
    pub fn primitive(&mut self, min_level: u64, fraction: u64, color: u32) -> &mut List {
        self.push(0x3A << 56 | min_level << 40 | fraction << 32 | u64::from(color))
    }
    pub fn primitive_depth(&mut self, z: u64, delta: u64) -> &mut List {
        self.push(0x2E << 56 | z << 16 | delta)
    }
    /// The inputs of the color combiner, drawn at random.
    pub fn combine(&mut self, r: &mut Random, noise: bool) -> &mut List {
        let mut word = 0x3C << 56 | (r.next() & 0x00FF_FFFF_FFFF_FFFF);
        if !noise {
            // Input 7 of the first factor is the noise, in each of the two cycles.
            for shift in [52, 37] {
                if word >> shift & 15 == 7 {
                    word ^= 1 << shift;
                }
            }
        }
        self.push(word)
    }
    /// A combination with given inputs, the same in both cycles: color (a - b) * c + d, and the same for alpha.
    pub fn combine_as(&mut self, color: [u64; 4], alpha: [u64; 4]) -> &mut List {
        let [a, b, c, d] = color;
        let [e, f, g, h] = alpha;
        self.push(
            0x3C << 56
                | a << 52
                | c << 47
                | e << 44
                | g << 41
                | a << 37
                | c << 32
                | b << 28
                | b << 24
                | e << 21
                | g << 18
                | d << 15
                | f << 12
                | h << 9
                | d << 6
                | f << 3
                | h,
        )
    }
    pub fn fill_rectangle(&mut self, xh: u64, yh: u64, xl: u64, yl: u64) -> &mut List {
        self.push(0x36 << 56 | xl << 44 | yl << 32 | xh << 12 | yh)
    }
    /// Positions in quarters of a pixel, S and T in 1/32, and steps in 1/1024.
    #[allow(clippy::too_many_arguments)]
    pub fn texture_rectangle(
        &mut self,
        flip: bool,
        tile: u64,
        [xh, yh, xl, yl]: [u64; 4],
        [s, t]: [u16; 2],
        [ds, dt]: [u16; 2],
    ) -> &mut List {
        let command = if flip { 0x25 } else { 0x24 };
        self.push(command << 56 | xl << 44 | yl << 32 | tile << 24 | xh << 12 | yh);
        self.push(u64::from(s) << 48 | u64::from(t) << 32 | u64::from(ds) << 16 | u64::from(dt))
    }
    /// `s` and `t`: clamp, mirror, mask, shift.
    #[allow(clippy::too_many_arguments)]
    pub fn tile(
        &mut self,
        tile: u64,
        [format, size]: [u64; 2],
        line: u64,
        tmem: u64,
        palette: u64,
        s: [u64; 4],
        t: [u64; 4],
    ) -> &mut List {
        self.push(
            0x35 << 56
                | format << 53
                | size << 51
                | line << 41
                | tmem << 32
                | tile << 24
                | palette << 20
                | t[0] << 19
                | t[1] << 18
                | t[2] << 14
                | t[3] << 10
                | s[0] << 9
                | s[1] << 8
                | s[2] << 4
                | s[3],
        )
    }
    /// 0x32 Set Tile Size, 0x34 Load Tile, 0x30 Load TLUT, 0x33 Load Block.
    pub fn tile_area(&mut self, command: u64, tile: u64, [sl, tl, sh, th]: [u64; 4]) -> &mut List {
        self.push(command << 56 | sl << 44 | tl << 32 | tile << 24 | sh << 12 | th)
    }
    pub fn convert(&mut self, r: &mut Random) -> &mut List {
        let values = r.next() & 0x003F_FFFF_FFFF_FFFF;
        self.push(0x2C << 56 | values)
    }
    pub fn keys(&mut self, r: &mut Random) -> &mut List {
        let first = r.next() & 0x00FF_FFFF_FFFF_FFFF;
        self.push(0x2A << 56 | first);
        let second = r.next() & 0x0FFF_FFFF;
        self.push(0x2B << 56 | second)
    }

    /// A triangle of the given kind (bit 0 depth, bit 1 texture, bit 2 shade) between three corners.
    /// Its slopes are worked out in floating point and rounded down.
    pub fn triangle(
        &mut self,
        kind: u64,
        tile: u64,
        levels: u64,
        mut corners: [Corner; 3],
    ) -> &mut List {
        corners.sort_by(|a, b| a.y.total_cmp(&b.y));
        let [top, mid, low] = corners;
        let slope =
            |a: &Corner, b: &Corner| if b.y - a.y > 0.01 { (b.x - a.x) / (b.y - a.y) } else { 0.0 };
        let (long, upper, lower) = (slope(&top, &low), slope(&top, &mid), slope(&mid, &low));
        let quarter = |y: f64| ((y * 4.0).floor() as i64).clamp(-8192, 8191);
        let (yh, ym, yl) = (quarter(top.y), quarter(mid.y), quarter(low.y));
        // The two edges from the top start on the line that the top is on, and the lower one at the middle corner.
        let start = (yh & !3) as f64 / 4.0;
        let fixed = |v: f64| (v * 65536.0).floor().clamp(-2147483648.0, 2147483647.0) as i64 as u32;
        let edge = |v: f64| u64::from(fixed(v) & 0x0FFF_FFFF);
        let xh = top.x + (start - top.y) * long;
        let xm = top.x + (start - top.y) * upper;
        let xl = mid.x + (ym as f64 / 4.0 - mid.y) * lower;
        let area = (mid.x - top.x) * (low.y - top.y) - (low.x - top.x) * (mid.y - top.y);
        // The long edge is on the left when the middle corner is on its right.
        let left = u64::from(area > 0.0);
        self.push(
            (0x08 | kind) << 56
                | left << 55
                | levels << 51
                | tile << 48
                | (yl as u64 & 0x3FFF) << 32
                | (ym as u64 & 0x3FFF) << 16
                | (yh as u64 & 0x3FFF),
        );
        self.push(edge(xl) << 32 | u64::from(fixed(lower) & 0x3FFF_FFFF));
        self.push(edge(xh) << 32 | u64::from(fixed(long) & 0x3FFF_FFFF));
        self.push(edge(xm) << 32 | u64::from(fixed(upper) & 0x3FFF_FFFF));

        // Each value is a plane over the triangle.
        let plane = |i: usize| {
            let (a, b, c) = (top.values[i], mid.values[i], low.values[i]);
            let (dx, dy) = if area.abs() < 0.01 {
                (0.0, 0.0)
            } else {
                (
                    ((b - a) * (low.y - top.y) - (c - a) * (mid.y - top.y)) / area,
                    ((c - a) * (mid.x - top.x) - (b - a) * (low.x - top.x)) / area,
                )
            };
            let de = dy + dx * long;
            (a + (start - top.y) * de, dx, de, dy)
        };
        let group = |list: &mut List, indices: [Option<usize>; 4]| {
            let planes = indices.map(|i| i.map(plane).unwrap_or_default());
            let part = |f: &dyn Fn(&Plane) -> f64| {
                let all = planes.map(|p| fixed(f(&p)));
                let high = all.iter().fold(0u64, |word, v| word << 16 | u64::from(v >> 16));
                let low = all.iter().fold(0u64, |word, v| word << 16 | u64::from(v & 0xFFFF));
                (high, low)
            };
            let (value, dx, de, dy) =
                (part(&|p| p.0), part(&|p| p.1), part(&|p| p.2), part(&|p| p.3));
            for word in [value.0, dx.0, value.1, dx.1, de.0, dy.0, de.1, dy.1] {
                list.push(word);
            }
        };
        if kind & 4 != 0 {
            group(self, [Some(0), Some(1), Some(2), Some(3)]);
        }
        if kind & 2 != 0 {
            group(self, [Some(4), Some(5), Some(6), None]);
        }
        if kind & 1 != 0 {
            let (z, dx, de, dy) = plane(7);
            self.push(u64::from(fixed(z)) << 32 | u64::from(fixed(dx)));
            self.push(u64::from(fixed(de)) << 32 | u64::from(fixed(dy)));
        }
        self
    }

    /// A triangle of this kind whose numbers are all random. Most are nothing that a game would draw.
    pub fn wild_triangle(&mut self, kind: u64, r: &mut Random) -> &mut List {
        let count = 4 + 8 * (kind >> 2 & 1) + 8 * (kind >> 1 & 1) + 2 * (kind & 1);
        let y = |r: &mut Random| r.range(-200, 1200) as u64 & 0x3FFF;
        let (a, b, c) = (y(r), y(r), y(r));
        let head = r.below(1 << 8) << 48;
        self.push((0x08 | kind) << 56 | head | a << 32 | b << 16 | c);
        for _ in 1..count {
            let word = r.next();
            // Small numbers are in the list too, so that some of it is inside the picture.
            self.push(if r.chance(2) { word & 0x00FF_FFFF_000F_FFFF } else { word });
        }
        self
    }
}

pub const COLOR: u32 = 0x0010_0000;
const DEPTH: u32 = 0x0020_0000;
pub const TEXTURES: u32 = 0x0030_0000;

fn random_corner(r: &mut Random, width: i64, height: i64) -> Corner {
    let (edge_x, edge_y) = (width / 3, height / 3);
    let w = r.range(0x0400, 0x7FFF) as f64;
    Corner {
        x: r.range(-edge_x * 16, (width + edge_x) * 16) as f64 / 16.0,
        y: r.range(-edge_y * 16, (height + edge_y) * 16) as f64 / 16.0,
        values: [
            r.below(256) as f64,
            r.below(256) as f64,
            r.below(256) as f64,
            r.below(256) as f64,
            r.range(-2000, 6000) as f64,
            r.range(-2000, 6000) as f64,
            w,
            r.below(0x7FFF) as f64,
        ],
    }
}

/// All constant registers with random values.
fn random_registers(list: &mut List, r: &mut Random) {
    for command in [0x38, 0x39, 0x3B] {
        list.color(command, r.next() as u32);
    }
    list.primitive(r.below(32), r.below(256), r.next() as u32);
    list.primitive_depth(r.below(0x8000), 1 << r.below(16));
    list.convert(r).keys(r);
}

/// The formats that textures can have: format, size.
const FORMATS: [[u64; 2]; 10] =
    [[0, 2], [0, 3], [2, 0], [2, 1], [3, 0], [3, 1], [3, 2], [4, 0], [4, 1], [1, 2]];

/// Sets up tile `tile` with a texture of a random format at `address`, with Load Block or Load Tile. Gives back its format.
fn random_texture(list: &mut List, r: &mut Random, tile: u64, tmem: u64) -> [u64; 2] {
    let [format, size] = FORMATS[r.below(FORMATS.len() as u64) as usize];
    let (mask_s, mask_t) = (r.range(2, 6) as u64, r.range(2, 6) as u64);
    let (width, height) = (1u64 << mask_s, 1u64 << mask_t);
    let address = TEXTURES + r.below(0x4000) as u32 * 8;
    // 32-bit texels and YUV have half of each line in each half of TMEM.
    let line_bits = if size == 3 || format == 1 { width * 16 } else { width << (size + 2) };
    let line = line_bits.div_ceil(64).max(1);
    let wrap = |r: &mut Random, mask: u64| {
        [
            r.bit(),
            r.bit(),
            if r.chance(6) { 0 } else { mask },
            if r.chance(4) { r.below(16) } else { 0 },
        ]
    };
    let (s, t) = (wrap(r, mask_s), wrap(r, mask_t));
    // 4-bit textures are loaded as 8-bit ones.
    let load = size.max(1);
    let load_width = if size == 0 { width / 2 } else { width }.max(1);
    let by_tile = r.bit() == 1 || format == 1;
    list.push(0x26 << 56);
    list.texture_image(format, load, load_width, address);
    if by_tile {
        list.tile(7, [format, load], line, tmem, 0, [0; 4], [0; 4]);
        list.tile_area(0x34, 7, [0, 0, (load_width - 1) * 4, (height - 1) * 4]);
    } else {
        let texels = (load_width * height).min(2048);
        let words = (load_width << (load + 2)).div_ceil(64).max(1);
        list.texture_image(format, load, 1, address);
        list.tile(7, [format, load], 0, tmem, 0, [0; 4], [0; 4]);
        list.tile_area(0x33, 7, [0, 0, texels - 1, 2048u64.div_ceil(words)]);
    }
    list.push(0x28 << 56);
    list.tile(tile, [format, size], line, tmem, r.below(16), s, t);
    let (low_s, low_t) =
        (if r.chance(3) { r.below(64) } else { 0 }, if r.chance(3) { r.below(64) } else { 0 });
    list.tile_area(
        0x32,
        tile,
        [low_s, low_t, (low_s + (width - 1) * 4) & 0xFFF, (low_t + (height - 1) * 4) & 0xFFF],
    );
    [format, size]
}

fn palette(list: &mut List, r: &mut Random) {
    let address = TEXTURES + r.below(0x4000) as u32 * 8;
    list.texture_image(0, 2, 1, address);
    list.tile(6, [0, 2], 0, 256, 0, [0; 4], [0; 4]);
    let first = r.below(16) * 16;
    list.tile_area(0x30, 6, [first * 4, 0, 255 * 4, 0]);
}

struct Builder {
    scene: Scene,
    list: List,
    r: Random,
    width: u64,
    height: u64,
}

impl Builder {
    fn new(kind: &str, seed: u64, noise: bool) -> Builder {
        let mut r = Random(
            seed ^ kind.bytes().fold(0xCBF2_9CE4_8422_2325, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
            }),
        );
        let size = if r.bit() == 0 { 0x40_0000 } else { 0x80_0000 };
        let steps = vec![
            Step::Write(TEXTURES, r.bytes(0x2_8000)),
            Step::Write(COLOR, r.bytes(0x2_0000)),
            Step::Write(DEPTH, r.bytes(0x2_0000)),
        ];
        let name = format!("{kind}-{seed}");
        let width = [64, 96, 160, 320][r.below(4) as usize];
        let height = r.range(32, 120) as u64;
        Builder {
            scene: Scene { name, size, steps, noise },
            list: List::default(),
            r,
            width,
            height,
        }
    }
    /// The usual start: a color image of 16 or 32 bits, a depth image and the scissor box of the whole picture.
    fn start(&mut self) -> &mut Builder {
        let size = if self.r.chance(3) { 3 } else { 2 };
        self.start_with(0, size)
    }
    fn start_with(&mut self, format: u64, size: u64) -> &mut Builder {
        self.list.color_image(format, size, self.width, COLOR).depth_image(DEPTH);
        self.list.scissor(0, 0, self.width * 4, self.height * 4, 0, 0);
        self
    }
    fn commands(&mut self) -> &mut Builder {
        let words = std::mem::take(&mut self.list.words);
        if !words.is_empty() {
            self.scene.steps.push(Step::Commands(words));
        }
        self
    }
    /// Clears the depth image, so that some of what is drawn is in front.
    fn clear_depth(&mut self) {
        let (width, height) = (self.width, self.height);
        self.list.color_image(0, 2, width, DEPTH).fill_color(0xFFFC_FFFC);
        self.list.modes(&Modes { cycle: 3, ..Modes::default() });
        self.list.fill_rectangle(0, 0, (width - 1) * 4, (height - 1) * 4);
        self.list.pipe_sync();
    }
    fn end(mut self) -> Scene {
        self.list.sync_full();
        self.commands();
        self.scene.steps.push(Step::Finish);
        self.scene
    }
    fn corners(&mut self) -> [Corner; 3] {
        let (w, h) = (self.width as i64, self.height as i64);
        let first = random_corner(&mut self.r, w, h);
        if self.r.chance(3) {
            return [first, random_corner(&mut self.r, w, h), random_corner(&mut self.r, w, h)];
        }
        // A smaller triangle, as most are in games.
        let mut near = || {
            let mut corner = random_corner(&mut self.r, w, h);
            corner.x = first.x + self.r.range(-400, 400) as f64 / 16.0;
            corner.y = first.y + self.r.range(-400, 400) as f64 / 16.0;
            corner
        };
        [first, near(), near()]
    }
    fn box_in_picture(&mut self) -> [u64; 4] {
        let (x, y) = (self.r.below(self.width * 4), self.r.below(self.height * 4));
        let (x1, y1) = (self.r.below(self.width * 4 + 64), self.r.below(self.height * 4 + 64));
        [x.min(x1), y.min(y1), x.max(x1), y.max(y1)]
    }
}

fn fill(seed: u64) -> Scene {
    let mut b = Builder::new("fill", seed, false);
    for _ in 0..4 {
        let (format, size) = [(0, 1), (4, 1), (0, 2), (3, 2), (0, 3)][b.r.below(5) as usize];
        b.list.color_image(format, size, b.width, COLOR + b.r.below(16) as u32 * 8);
        let edge = b.r.below(32);
        let (field, odd) = if b.r.chance(4) { (1, b.r.bit()) } else { (0, 0) };
        b.list.scissor(
            edge,
            b.r.below(32),
            b.width * 4 - b.r.below(16),
            b.height * 4 - b.r.below(16),
            field,
            odd,
        );
        b.list.modes(&Modes { cycle: 3, ..Modes::default() });
        for _ in 0..12 {
            let [xh, yh, xl, yl] = b.box_in_picture();
            b.list.fill_color(b.r.next() as u32).fill_rectangle(xh, yh, xl & 0xFFF, yl);
            b.list.pipe_sync();
        }
    }
    b.end()
}

fn rectangles(seed: u64) -> Scene {
    let mut b = Builder::new("rectangles", seed, false);
    b.start();
    b.clear_depth();
    b.start();
    random_registers(&mut b.list, &mut b.r);
    for _ in 0..40 {
        if b.r.chance(2) {
            random_registers(&mut b.list, &mut b.r);
        }
        let modes = Modes::random(&mut b.r, false);
        b.list.modes(&modes).combine(&mut b.r, false);
        let [xh, yh, xl, yl] = b.box_in_picture();
        b.list.fill_rectangle(xh, yh, xl, yl).pipe_sync();
    }
    b.end()
}

/// Triangles of one kind, in random modes.
fn triangles(kind: u64, seed: u64, noise: bool) -> Scene {
    let name = format!("{}{kind}", if noise { "noise" } else { "triangles" });
    let mut b = Builder::new(&name, seed, noise);
    b.start();
    b.clear_depth();
    b.start();
    random_registers(&mut b.list, &mut b.r);
    for _ in 0..24 {
        let mut modes = Modes::random(&mut b.r, noise);
        let mut levels = 0;
        let tile = b.r.below(4);
        if kind & 2 != 0 {
            let mut formats = Vec::new();
            for level in 0..3 {
                formats.push(random_texture(&mut b.list, &mut b.r, tile + level, level * 85));
            }
            levels = b.r.below(4);
            if formats[0][0] == 2 || b.r.chance(6) {
                modes.tlut = 1;
                palette(&mut b.list, &mut b.r);
            }
            if formats[0][0] == 1 {
                modes.convert_one = b.r.bit();
            }
        }
        b.list.modes(&modes).combine(&mut b.r, noise);
        if b.r.chance(3) {
            random_registers(&mut b.list, &mut b.r);
        }
        for _ in 0..4 {
            let corners = b.corners();
            b.list.triangle(kind, tile, levels, corners);
        }
        b.list.pipe_sync();
    }
    b.end()
}

/// Opaque triangles with depth and antialiasing, in the modes that most games draw most of their picture with.
fn solid(seed: u64) -> Scene {
    let mut b = Builder::new("solid", seed, false);
    b.start_with(0, 2);
    b.clear_depth();
    b.start_with(0, 2);
    for round in 0..8 {
        random_texture(&mut b.list, &mut b.r, 0, 0);
        let z_mode = [0, 0, 1, 2, 3][b.r.below(5) as usize];
        b.list.modes(&Modes {
            cycle: round & 1,
            perspective: 1,
            sample: 1,
            bilerp0: 1,
            bilerp1: 1,
            dither_color: 0,
            dither_alpha: 3,
            blend: 0x0050,
            aa: 1,
            z_compare: 1,
            z_update: u64::from(z_mode < 2),
            read: 1,
            z_mode,
            coverage_mode: if z_mode == 2 { 1 } else { 0 },
            force_blend: u64::from(z_mode == 2),
            ..Modes::default()
        });
        // Texel 0 times shade, and shade's alpha.
        b.list.combine_as([1, 8, 4, 7], [7, 7, 7, 4]);
        for _ in 0..30 {
            let corners = b.corners();
            b.list.triangle(7, 0, 0, corners);
        }
        b.list.pipe_sync();
    }
    let mut scene = b;
    scene.commands();
    let scene = scene;
    let (width, height) = (scene.width as u32, scene.height as u32);
    let mut done = scene.end();
    done.steps.push(Step::Picture(registers(2 | 1 << 4 | 1 << 16, COLOR, width, height, false, 0)));
    done.steps.push(Step::Picture(registers(2 | 1 << 8 | 1 << 3, COLOR, width, height, false, 0)));
    done
}

fn texture_rectangles(seed: u64, copy: bool) -> Scene {
    let mut b = Builder::new(if copy { "copy" } else { "texrect" }, seed, false);
    if copy {
        let size = 1 + b.r.below(2);
        b.start_with(0, size);
    } else {
        b.start();
    }
    for _ in 0..24 {
        let tile = b.r.below(6);
        let place = b.r.below(16) * 8;
        let [format, _] = random_texture(&mut b.list, &mut b.r, tile, place);
        let mut modes = Modes::random(&mut b.r, false);
        if format == 2 || b.r.chance(5) {
            modes.tlut = 1;
            palette(&mut b.list, &mut b.r);
        }
        if copy {
            modes = Modes {
                cycle: 2,
                tlut: modes.tlut,
                tlut_ia: modes.tlut_ia,
                alpha_compare: modes.alpha_compare,
                ..Modes::default()
            };
        }
        random_registers(&mut b.list, &mut b.r);
        b.list.modes(&modes).combine(&mut b.r, false);
        for _ in 0..3 {
            let area = b.box_in_picture();
            let flip = b.r.chance(3);
            let start = [b.r.next() as u16 & 0x1FFF, b.r.next() as u16 & 0x1FFF];
            let step = if copy {
                [4096, 1024]
            } else if b.r.bit() == 0 {
                [1024, 1024]
            } else {
                [b.r.range(-3000, 3000) as u16, b.r.range(-3000, 3000) as u16]
            };
            b.list.texture_rectangle(flip, tile, area, start, step);
        }
        b.list.pipe_sync();
    }
    b.end()
}

/// Loads of every kind, with sizes and positions at random, and nothing that the base does not support.
fn loads(seed: u64) -> Scene {
    let mut b = Builder::new("loads", seed, false);
    b.start();
    for _ in 0..60 {
        let [format, size] = FORMATS[b.r.below(FORMATS.len() as u64) as usize];
        let yuv = format == 1;
        let load = size.max(1);
        let tile = b.r.below(8);
        let address = TEXTURES + b.r.below(0x1_0000) as u32;
        let width = if b.r.chance(2) { 1 << b.r.below(8) } else { b.r.range(1, 200) as u64 };
        b.list.push(0x26 << 56);
        match b.r.below(if yuv { 2 } else { 4 }) {
            0 | 1 => {
                b.list.texture_image(format, load, width, address);
                let line = b.r.below(40);
                let place = b.r.below(512);
                b.list.tile(tile, [format, load], line, place, 0, [0; 4], [0; 4]);
                let (s, t) = (b.r.below(64), b.r.below(64));
                let area = [s, t, s + b.r.below(64 * 4), t + b.r.below(32 * 4)];
                b.list.tile_area(0x34, tile, area);
            }
            2 => {
                b.list.texture_image(format, load, 1, address);
                // With a step from one line to the next, its inverse is a power of two or no line is stepped over.
                let (step, line) =
                    if b.r.bit() == 0 { (2048 >> b.r.below(7), b.r.below(5)) } else { (0, 0) };
                let place = b.r.below(512);
                b.list.tile(tile, [format, load], line, place, 0, [0; 4], [0; 4]);
                let area = [b.r.below(16), 0, 16 + b.r.below(1000), step];
                b.list.tile_area(0x33, tile, area);
            }
            _ => {
                b.list.texture_image(0, 2, width, address & !1);
                let place = 256 + b.r.below(256);
                b.list.tile(tile, [0, 2], 0, place, 0, [0; 4], [0; 4]);
                let first = b.r.below(100) * 4;
                b.list.tile_area(0x30, tile, [first, 0, first + b.r.below(255) * 4, 0]);
            }
        }
        b.list.tile_area(0x32, tile, [0, 0, 31 * 4, 31 * 4]);
        if b.r.chance(3) {
            b.list.modes(&Modes {
                sample: 1,
                bilerp0: 1,
                bilerp1: 1,
                dither_color: 3,
                dither_alpha: 3,
                ..Modes::default()
            });
            b.list.combine_as([8, 8, 16, 1], [7, 7, 7, 1]);
            let area = b.box_in_picture();
            b.list.texture_rectangle(false, tile, area, [0, 0], [1024, 1024]);
        }
    }
    b.end()
}

/// Draws into one image, loads that as a texture and draws with it, with color and depth at the same address now and then.
fn reused(seed: u64) -> Scene {
    let mut b = Builder::new("reused", seed, false);
    b.width = 64;
    for round in 0..10u32 {
        let format = [0, 0, 3][b.r.below(3) as usize];
        let size = if format == 3 { 2 } else { 1 + b.r.below(3) };
        let target = COLOR + round % 3 * 0x1_0000;
        b.list.color_image(format, size, 64, target);
        let depth = if b.r.chance(3) && size == 2 { target } else { DEPTH };
        b.list.depth_image(depth).scissor(0, 0, 64 * 4, b.height * 4, 0, 0);
        random_registers(&mut b.list, &mut b.r);
        let mut modes = Modes::random(&mut b.r, false);
        modes.tlut = 0;
        // The image that was drawn last, as a texture.
        let source = COLOR + (round + 2) % 3 * 0x1_0000;
        b.list.texture_image(0, 2, 64, source + 2 * b.r.below(512) as u32);
        b.list.tile(1, [0, 2], 8, 0, 0, [0, 0, 5, 0], [0, 0, 5, 0]);
        b.list.tile_area(0x34, 1, [0, 0, 31 * 4, 31 * 4]);
        b.list.modes(&modes).combine(&mut b.r, false);
        for _ in 0..6 {
            let corners = b.corners();
            b.list.triangle(7, 1, 0, corners);
        }
        // And what was drawn just now, in the same image.
        b.list.texture_image(0, 2, 64, target + 128 * b.r.below(8) as u32);
        b.list.tile(2, [0, 2], 8, 128, 0, [0, 0, 5, 0], [0, 0, 5, 0]);
        b.list.tile_area(0x34, 2, [0, 0, 31 * 4, 15 * 4]);
        let area = b.box_in_picture();
        b.list.texture_rectangle(false, 2, area, [0, 0], [1024, 1024]);
        b.list.pipe_sync();
    }
    b.end()
}

fn wild(seed: u64) -> Scene {
    let mut b = Builder::new("wild", seed, false);
    b.start();
    random_registers(&mut b.list, &mut b.r);
    for _ in 0..6 {
        for level in 0..8 {
            random_texture(&mut b.list, &mut b.r, level, level * 30);
        }
        for _ in 0..10 {
            let mut modes = Modes::random(&mut b.r, false);
            modes.tlut = b.r.bit();
            b.list.modes(&modes).combine(&mut b.r, false);
            let kind = b.r.below(8);
            b.list.wild_triangle(kind, &mut b.r);
        }
    }
    b.end()
}

/// Enough to fill each of the base's limits, with waits and writes in between.
fn long(seed: u64) -> Scene {
    let mut b = Builder::new("long", seed, false);
    b.width = 320;
    b.height = 200;
    b.start_with(0, 2);
    b.clear_depth();
    b.start_with(0, 2);
    random_registers(&mut b.list, &mut b.r);
    for round in 0..300 {
        if b.r.chance(2) {
            random_texture(&mut b.list, &mut b.r, 0, 0);
        }
        if b.r.chance(3) {
            random_registers(&mut b.list, &mut b.r);
        }
        let mut modes = Modes::random(&mut b.r, false);
        modes.cycle = b.r.bit();
        b.list.modes(&modes).combine(&mut b.r, false);
        for _ in 0..b.r.clone().below(12) {
            let corners = b.corners();
            b.list.triangle(7, 0, 0, corners);
        }
        if round % 60 == 59 {
            b.list.sync_full();
            b.commands();
            b.scene.steps.push(Step::Finish);
            let bytes = b.r.bytes(0x8000);
            let place = b.r.below(0x1_0000) as u32;
            b.scene.steps.push(Step::Write(TEXTURES + place, bytes));
            let bytes = b.r.bytes(0x321);
            let place = b.r.below(0x1_0000) as u32;
            b.scene.steps.push(Step::Write(COLOR + place, bytes));
        }
    }
    b.end()
}

/// The VI's registers for a whole picture.
pub fn registers(
    control: u32,
    origin: u32,
    width: u32,
    height: u32,
    pal: bool,
    line: u32,
) -> [u32; 14] {
    let (h, v, sync, lines) = if pal { (128, 44, 625, 576) } else { (108, 34, 525, 480) };
    [
        control,
        origin,
        width,
        2,
        line,
        0x03E5_2239,
        sync,
        0xC15,
        0x0C15_0C15,
        h << 16 | (h + 640),
        (v + 1) << 16 | (v + lines - 2),
        0x000E_0204,
        width * 1024 / 640,
        height * 1024 * 2 / lines,
    ]
}

/// Pictures with random registers of the VI, of something that was drawn, so that its ninth bits are not all the same.
fn video(seed: u64, noise: bool) -> Scene {
    let mut b = Builder::new(if noise { "videonoise" } else { "video" }, seed, noise);
    b.width = 160;
    let wide = b.r.chance(3);
    b.start_with(0, if wide { 3 } else { 2 });
    random_registers(&mut b.list, &mut b.r);
    for _ in 0..20 {
        let modes = Modes {
            aa: 1,
            read: 1,
            coverage_mode: b.r.below(4),
            blend: 0x0050,
            ..Modes::random(&mut b.r, false)
        };
        let modes = Modes { z_compare: 0, ..modes };
        b.list.modes(&modes).combine(&mut b.r, false);
        let corners = b.corners();
        b.list.triangle(4, 0, 0, corners);
    }
    let (width, height) = (b.width as u32, b.height as u32);
    let mut r = b.r.clone();
    let mut scene = b.end();
    for picture in 0..6 {
        let mut control = if wide { 3 } else { 2 }
            | (r.below(4) as u32) << 8
            | (r.bit() as u32) << 4
            | (r.bit() as u32) << 16;
        control |= (r.bit() as u32) << 3;
        if noise {
            control |= 4;
        }
        if r.chance(3) {
            control |= 1 << 6;
        }
        let origin = COLOR + r.below(64) as u32 * 8 + width * 4;
        let mut values = registers(control, origin, width, height, r.bit() == 0, picture & 1);
        if r.chance(2) {
            let h = r.below(300) as u32;
            values[9] = h << 16 | (h + r.below(700) as u32).min(1023);
            let v = r.below(200) as u32;
            values[10] = v << 16 | (v + r.below(600) as u32).min(1023);
            values[12] = (r.below(1024) as u32) << 16 | r.below(1200) as u32;
            values[13] = (r.below(1024) as u32) << 16 | r.below(2100) as u32;
        }
        scene.steps.push(Step::Picture(values));
    }
    scene
}

/// All scenes. `many` is how many of each kind there are.
pub fn all(many: u64) -> Vec<Scene> {
    let mut scenes = Vec::new();
    for seed in 0..many {
        scenes.push(fill(seed));
        scenes.push(rectangles(seed));
        for kind in 0..8 {
            scenes.push(triangles(kind, seed, false));
        }
        scenes.push(solid(seed));
        scenes.push(texture_rectangles(seed, false));
        scenes.push(texture_rectangles(seed, true));
        scenes.push(loads(seed));
        scenes.push(reused(seed));
        scenes.push(wild(seed));
        scenes.push(long(seed));
        scenes.push(video(seed, false));
        scenes.push(triangles(7, seed, true));
        scenes.push(triangles(4, seed, true));
        scenes.push(video(seed, true));
    }
    scenes
}

/// One frame as games draw it: 320 by 240 with 16 bits, cleared color and depth, and 1,600 triangles with shade, a perspective texture,
/// depth and antialiasing, with a new texture after each 50 of them. Most are about 20 pixels wide.
pub fn typical_frame(seed: u64) -> Vec<u64> {
    let mut r = Random(seed);
    let mut list = List::default();
    let fill = Modes { cycle: 3, ..Modes::default() };
    for (address, color) in [(0x20_0000, 0xFFFC_FFFC), (0x10_0000, 0x0001_0001)] {
        list.color_image(0, 2, 320, address).scissor(0, 0, 320 * 4, 240 * 4, 0, 0);
        list.modes(&fill).fill_color(color).fill_rectangle(0, 0, 319 * 4, 239 * 4).pipe_sync();
    }
    list.depth_image(0x20_0000);
    for group in 0..32u64 {
        list.texture_image(0, 2, 32, 0x30_0000 + group as u32 * 0x800);
        list.tile(7, [0, 2], 8, 0, 0, [0; 4], [0; 4]).tile_area(0x34, 7, [0, 0, 31 * 4, 31 * 4]);
        list.tile(0, [0, 2], 8, 0, 0, [0, 0, 5, 0], [0, 0, 5, 0]).tile_area(
            0x32,
            0,
            [0, 0, 31 * 4, 31 * 4],
        );
        // Opaque, and for each fourth group blended with what is there.
        let clear = group % 4 == 3;
        list.modes(&Modes {
            cycle: group % 2,
            perspective: 1,
            sample: 1,
            bilerp0: 1,
            bilerp1: 1,
            dither_alpha: 3,
            blend: 0x0050,
            aa: 1,
            read: 1,
            z_compare: 1,
            z_update: u64::from(!clear),
            z_mode: if clear { 2 } else { 0 },
            force_blend: u64::from(clear),
            ..Modes::default()
        });
        list.combine_as([1, 8, 4, 7], [7, 7, 7, 4]);
        for _ in 0..50 {
            let (x, y) = (r.range(0, 320) as f64, r.range(0, 240) as f64);
            let mut corner = || {
                let mut values = [0.0; 8];
                for value in &mut values[..4] {
                    *value = r.below(256) as f64;
                }
                values[4] = r.below(1024) as f64;
                values[5] = r.below(1024) as f64;
                values[6] = r.range(0x2000, 0x7000) as f64;
                values[7] = r.below(0x7000) as f64;
                Corner { x: x + r.range(-10, 11) as f64, y: y + r.range(-10, 11) as f64, values }
            };
            let corners = [corner(), corner(), corner()];
            list.triangle(7, 0, 0, corners);
        }
        list.pipe_sync();
    }
    list.sync_full();
    list.words
}

/// 200 typical frames, each with a texture that the game changed and a wait at its end: only for timing.
pub fn frames() -> Scene {
    let textures = Random(5).bytes(0x1_0000);
    let mut steps = vec![Step::Write(0x30_0000, textures.clone())];
    for frame in 0..200 {
        steps.extend([
            Step::Write(0x30_0000, textures[..0x800].to_vec()),
            Step::Commands(typical_frame(frame)),
            Step::Finish,
        ]);
    }
    Scene { name: "frames".into(), size: 0x80_0000, steps, noise: false }
}

/// A scene as a file: "RDPLIST1", the memory's size, then the steps, all as little-endian 32-bit numbers.
/// Bytes of memory are in the N64's order, with zeros up to a multiple of four.
pub fn file(scene: &Scene) -> Vec<u8> {
    let mut out = b"RDPLIST1".to_vec();
    let number = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    number(&mut out, scene.size);
    for step in &scene.steps {
        match step {
            Step::Commands(words) => {
                number(&mut out, 1);
                number(&mut out, words.len() as u32);
                for word in words {
                    number(&mut out, (word >> 32) as u32);
                    number(&mut out, *word as u32);
                }
            }
            Step::Write(address, bytes) => {
                number(&mut out, 2);
                number(&mut out, *address);
                number(&mut out, bytes.len() as u32);
                out.extend_from_slice(bytes);
                out.resize(out.len().next_multiple_of(4), 0);
            }
            Step::Picture(registers) => {
                number(&mut out, 3);
                for register in registers {
                    number(&mut out, *register);
                }
            }
            Step::Finish => number(&mut out, 4),
        }
    }
    number(&mut out, 0);
    out
}

/// FNV-1a with 64 bits, over 64-bit little-endian words (what is left at the end is filled up with zeros).
pub fn checksum(bytes: &[u8]) -> u64 {
    bytes.chunks(8).fold(0xCBF2_9CE4_8422_2325, |h, chunk| {
        let mut word = [0; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        (h ^ u64::from_le_bytes(word)).wrapping_mul(0x100_0000_01B3)
    })
}
