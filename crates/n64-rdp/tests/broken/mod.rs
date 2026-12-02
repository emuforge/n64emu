//! Random, broken and extreme commands, for the tests that look for what is not kept inside of its buffers or not the same each time.
//!
//! A seed's kind is `seed % 10`. Most kinds keep color and depth apart, as one primitive at a time is drawn where they overlap, and that
//! hides much of what batches do. Kind 8 makes them overlap, start at one address, and go past the end of RDRAM.
#![allow(dead_code)]

use crate::lists::{List, Random};

/// One thing that a seed does.
#[derive(Clone, Debug)]
pub enum Act {
    /// Bytes in the N64's order, written as a processor would. The console has finished before.
    Write(u32, Vec<u8>),
    /// Ninth bits, in the form of `Memory::ninth`.
    WriteNinth(u32, Vec<u8>),
    /// Whole commands, perhaps with a last one that is not whole. A `finish` follows, and the pages that it may not change are checked.
    Commands(Vec<u64>),
    /// A picture, after a `finish` of its own.
    Picture([u32; 14]),
    /// The RDP as it is at power-on.
    Reset,
}

/// What a seed does, and how much RDRAM it has.
#[derive(Clone, Debug)]
pub struct Seed {
    pub size: u32,
    pub kind: &'static str,
    pub acts: Vec<Act>,
}

const KINDS: [&str; 10] = [
    "random", "random", "random", "random", "random", "many", "large", "loads", "images",
    "pictures",
];

/// The kind of a seed.
pub fn kind(seed: u64) -> &'static str {
    KINDS[(seed % 10) as usize]
}

/// The acts of a seed. They are the same each time.
pub fn seed(seed: u64) -> Seed {
    let mut r = Random(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ 0x5EED);
    let size = if r.bit() == 0 { 0x40_0000 } else { 0x80_0000 };
    let kind = kind(seed);
    let mut acts =
        vec![Act::Write(0, r.bytes(size as usize)), Act::WriteNinth(0, r.bytes(size as usize / 8))];
    let mut g = Generator::new(&mut r, size, (seed / 10).is_multiple_of(10));
    match kind {
        "random" => g.random(&mut r, &mut acts, false),
        "many" => g.many(&mut r, &mut acts),
        "large" => g.large(&mut r, &mut acts),
        "loads" => g.loads(&mut r, &mut acts),
        "images" => g.random(&mut r, &mut acts, true),
        _ => g.pictures(&mut r, &mut acts),
    }
    Seed { size, kind, acts }
}

/// Choices that one seed keeps, as each new combination of modes is a shader to compile.
struct Generator {
    size: u32,
    modes: Vec<u64>,
    combines: Vec<u64>,
    /// Formats and sizes of tiles, as bits 51 to 55 of Set Tile.
    formats: Vec<u64>,
    /// Color images. All of them are apart from all depth images, unless the kind says otherwise.
    colors: Vec<u64>,
    depths: Vec<u64>,
}

/// Commands that set something and draw nothing.
const SETTERS: [u64; 9] = [0x2A, 0x2B, 0x2C, 0x2E, 0x37, 0x38, 0x39, 0x3A, 0x3B];
/// Numbers that are no command, and syncs.
const NOTHING: [u64; 12] = [0x00, 0x01, 0x05, 0x07, 0x10, 0x1F, 0x20, 0x23, 0x26, 0x27, 0x28, 0x31];

impl Generator {
    /// `own_shaders`: modes, combiner inputs and formats of tiles of its own. Otherwise they are from pools that all seeds share, so that most of
    /// the shaders that a seed needs are in the shader cache already: compiling them takes most of a seed's time on llvmpipe.
    fn new(r: &mut Random, size: u32, own_shaders: bool) -> Generator {
        // Entry `chosen` of the pool that the number `pool` makes, or a word of its own.
        let pick = |r: &mut Random, pool: u64, count: u64, word: &dyn Fn(&mut Random) -> u64| {
            if own_shaders {
                return word(r);
            }
            let (chosen, mut from) = (r.below(count), Random(pool));
            (0..=chosen).map(|_| word(&mut from)).last().unwrap()
        };
        let mode = |r: &mut Random| 0x2F << 56 | r.next() & 0x00FF_FFFF_FFFF_FFFF;
        let combine = |r: &mut Random| 0x3C << 56 | r.next() & 0x00FF_FFFF_FFFF_FFFF;
        let format = |r: &mut Random| r.below(32) << 51;
        let modes = (0..3).map(|_| pick(r, 0x5EED_5EED, 48, &mode)).collect();
        let combines = (0..2).map(|_| pick(r, 0xC0DE_C0DE, 32, &combine)).collect();
        let formats = (0..2).map(|_| pick(r, 0xF0F0_F0F0, 8, &format)).collect();
        let mut g =
            Generator { size, modes, combines, formats, colors: Vec::new(), depths: Vec::new() };
        for _ in 0..3 {
            let (color, depth) = g.apart(r, 320);
            g.colors.push(color);
            g.depths.push(depth);
        }
        g
    }

    /// A color image and a depth image that never share a byte with any other pair from here, for up to 1,024 lines and `widest` pixels.
    /// Colors start in the first eighth of RDRAM, and depths in the fifth.
    fn apart(&self, r: &mut Random, widest: u64) -> (u64, u64) {
        let eighth = u64::from(self.size / 8);
        // Format and size: 4, 8, 16 (two kinds) or 32 bits.
        let [format, bits] = [[0, 0], [4, 1], [0, 2], [3, 2], [0, 3]][r.below(5) as usize];
        let width = if r.chance(4) { widest } else { 1 + r.below(widest) };
        let color = 0x3F << 56 | format << 53 | bits << 51 | (width - 1) << 32 | r.below(eighth);
        let depth = 0x3E << 56 | (4 * eighth + r.below(eighth));
        (color, depth)
    }

    /// A color image and a depth image: half of the time a pair that was made together, as some pairs start at one address.
    fn image(&self, r: &mut Random, list: &mut List) {
        let i = r.below(self.colors.len() as u64) as usize;
        list.push(self.colors[i]);
        let j = if r.bit() == 0 { i } else { r.below(self.depths.len() as u64) as usize };
        list.push(self.depths[j]);
    }

    /// An address at an edge: the start or end of RDRAM, past it, or the end of what 24 bits can say.
    fn edge(&self, r: &mut Random) -> u64 {
        let edge = [
            0,
            u64::from(self.size),
            0x100_0000,
            2 * u64::from(self.size),
            u64::from(self.size) / 2,
        ];
        edge[r.below(5) as usize].wrapping_sub(r.below(64)) & 0xFF_FFFF
    }

    /// A scissor box: mostly a sensible one, at times one at the limits or at random.
    fn scissor(&self, r: &mut Random, list: &mut List) {
        let word = match r.below(6) {
            0 => r.next() & 0x00FF_FFFF_FFFF_FFFF,
            1 => 0xFFF << 12 | 0xFFF | r.below(4) << 24,
            _ => {
                let (x0, y0) = (r.below(64), r.below(64));
                let (x1, y1) = (x0 + r.below(1400), y0 + r.below(1400));
                x0 << 44
                    | y0 << 32
                    | x1.min(0xFFF) << 12
                    | y1.min(0xFFF)
                    | if r.chance(8) { r.below(4) << 24 } else { 0 }
            }
        };
        list.push(0x2D << 56 | word);
    }

    /// A word that is all zeros or ones in some of its parts, at times.
    fn shaped(r: &mut Random, word: u64) -> u64 {
        if r.chance(4) {
            let part = 0xFFFF << (r.below(4) * 16);
            if r.bit() == 0 { word & !part } else { word | part }
        } else {
            word
        }
    }

    /// The words after the first one of a command.
    fn rest(r: &mut Random, list: &mut List, first: u64) {
        for _ in 1..n64_rdp::length(first) {
            let word = r.next();
            list.push(match r.below(6) {
                0 => 0,
                1 => u64::MAX,
                2 => 0x8000_0000_7FFF_FFFF,
                3 => word & 0x00FF_FFFF_000F_FFFF,
                _ => word,
            });
        }
    }

    /// One random command of any kind. `wild_images`: color and depth images are random too.
    fn command(&self, r: &mut Random, list: &mut List, wild_images: bool) {
        let mut word = r.next();
        let command = match r.below(26) {
            0 => {
                list.push(self.modes[r.below(3) as usize]);
                return;
            }
            1 => {
                list.push(self.combines[r.below(2) as usize]);
                return;
            }
            2..=8 => 0x08 + r.below(8),
            9 | 10 => [0x24, 0x25, 0x36][r.below(3) as usize],
            11..=13 => [0x30, 0x33, 0x34][r.below(3) as usize],
            14 | 15 => {
                let format = self.formats[r.below(2) as usize];
                list.push(0x35 << 56 | format | r.next() & 0x0003_FFFF_FFFF_FFFF);
                return;
            }
            16 => 0x32,
            17 => return self.scissor(r, list),
            18 | 19 if !wild_images => return self.image(r, list),
            18 => 0x3F,
            19 => 0x3E,
            20 => {
                // Mostly an address that a load can reach, and at times one at an edge.
                let address =
                    if r.chance(3) { self.edge(r) } else { r.below(u64::from(self.size)) };
                word = word & !0xFF_FFFF | address;
                0x3D
            }
            21 => SETTERS[r.below(SETTERS.len() as u64) as usize],
            22 => 0x29,
            23 => {
                // A wild triangle whose numbers are all random.
                let kind = r.below(8);
                list.wild_triangle(kind, r);
                return;
            }
            _ => NOTHING[r.below(NOTHING.len() as u64) as usize],
        };
        if matches!(command, 0x3E | 0x3F) && r.bit() == 0 {
            word = word & !0xFF_FFFF | self.edge(r);
        }
        let first =
            Self::shaped(r, word) & 0x00FF_FFFF_FFFF_FFFF | command << 56 | r.below(4) << 62;
        list.push(first);
        Self::rest(r, list, first);
    }

    /// A list that is cut off at times in the middle of its last command.
    fn end(r: &mut Random, list: &mut List) -> Vec<u64> {
        if r.chance(3) {
            list.push(0x0F << 56 | r.next() >> 8);
            list.push(r.next());
        }
        std::mem::take(&mut list.words)
    }

    /// What the console does between lists: writes, a picture, and at times a reset.
    fn between(&self, r: &mut Random, acts: &mut Vec<Act>) {
        if r.chance(2) {
            let at = (r.below(u64::from(self.size)) as u32) & !3;
            let length = (r.below(0x4000) as u32).min(self.size - at);
            acts.push(Act::Write(at, r.bytes(length as usize)));
        }
        if r.chance(4) {
            let at = r.below(u64::from(self.size / 8)) as u32;
            let length = (r.below(0x400) as u32).min(self.size / 8 - at);
            acts.push(Act::WriteNinth(at, r.bytes(length as usize)));
        }
        if r.chance(3) {
            acts.push(Act::Picture(self.vi(r)));
        }
        if r.chance(12) {
            acts.push(Act::Reset);
        }
    }

    /// Lists of commands of every kind.
    fn random(&mut self, r: &mut Random, acts: &mut Vec<Act>, wild_images: bool) {
        if wild_images {
            // Images that overlap, at one address in each format, and at the end of RDRAM.
            self.colors.clear();
            self.depths.clear();
            for _ in 0..4 {
                let [format, bits] = [[0, 0], [4, 1], [0, 2], [3, 2], [0, 3]][r.below(5) as usize];
                let widest = if r.chance(3) { 1024 } else { 200 };
                let width = 1 + r.below(widest);
                let color = match r.below(3) {
                    0 => self.edge(r),
                    _ => r.below(u64::from(self.size)),
                };
                let depth = match r.below(3) {
                    0 => color,
                    1 => self.edge(r),
                    _ => (color + r.below(0x4000)).wrapping_sub(0x2000) & 0xFF_FFFF,
                };
                self.colors
                    .push(0x3F << 56 | format << 53 | bits << 51 | (width - 1) << 32 | color);
                self.depths.push(0x3E << 56 | depth);
            }
        }
        let mut list = List::default();
        for _ in 0..3 + r.below(3) {
            self.image(r, &mut list);
            for _ in 0..40 + r.below(80) {
                self.command(r, &mut list, wild_images);
            }
            acts.push(Act::Commands(Self::end(r, &mut list)));
            self.between(r, acts);
        }
    }

    /// Many primitives, states of blending and tiles, so that batches reach each of their limits. At times also 70 states for shaders.
    fn many(&mut self, r: &mut Random, acts: &mut Vec<Act>) {
        let mut list = List::default();
        let (width, height) = (64 + r.below(256), 32 + r.below(200));
        let (color, depth) = self.apart(r, width);
        list.push(color & !(0x3FF << 32) | (width - 1) << 32).push(depth);
        list.scissor(0, 0, width * 4, height * 4, 0, 0);
        let modes = self.modes[0] & !(3 << 52) | r.below(2) << 52;
        list.push(modes).push(self.combines[0]);
        let shaders = r.chance(4);
        for i in 0..300 + r.below(500) {
            match r.below(8) {
                // Blending changes, and the shader stays.
                0 => {
                    let blend = r.next() & (0xFFFF << 16 | 0xFF << 4 | 1 << 14);
                    list.push(modes & !(0xFFFF << 16 | 0xFF << 4 | 1 << 14) | blend);
                }
                // Two tiles change, and their formats stay.
                1 => {
                    for _ in 0..2 {
                        let tile = r.below(8);
                        list.push(
                            0x35 << 56
                                | self.formats[0]
                                | tile << 24
                                | r.next() & 0x0003_FFFF_F0FF_FFFF,
                        );
                    }
                }
                2 if shaders => {
                    // Other inputs a and c of the color combiner in its second cycle: up to 77 states that differ.
                    let i = i % 70;
                    list.push(
                        self.combines[0] & !(0xF << 37 | 0x1F << 32)
                            | (i >> 5) << 37
                            | (i & 0x1F) << 32,
                    );
                }
                3 => {
                    for command in SETTERS {
                        list.push(command << 56 | r.next() & 0x00FF_FFFF_FFFF_FFFF);
                    }
                }
                _ => {}
            }
            // A small primitive somewhere in the picture.
            let (x, y) = (r.below(width * 4), r.below(height * 4));
            let (w, h) = (r.below(64), r.below(64));
            match r.below(4) {
                0 => {
                    list.fill_rectangle(x, y, x + w, y + h);
                }
                1 => {
                    let flip = r.bit() == 1;
                    let st = [r.next() as u16, r.next() as u16];
                    let step = [r.next() as u16, r.next() as u16];
                    list.texture_rectangle(flip, r.below(8), [x, y, x + w, y + h], st, step);
                }
                _ => {
                    let kind = r.below(8);
                    let start = list.words.len();
                    list.wild_triangle(kind, r);
                    // Its lines are in the picture.
                    let mut ys = [0; 3].map(|_| r.below(height * 4));
                    ys.sort_unstable();
                    let [yh, ym, yl] = ys;
                    list.words[start] =
                        list.words[start] & !0x3FFF_3FFF_3FFF | yl << 32 | ym << 16 | yh;
                }
            }
        }
        acts.push(Act::Commands(Self::end(r, &mut list)));
        self.between(r, acts);
    }

    /// Primitives on all 1,024 lines and across 1,024 columns, edges far outside, and scissor boxes at their limits.
    fn large(&mut self, r: &mut Random, acts: &mut Vec<Act>) {
        let mut list = List::default();
        // 16-bit images of 1,024 by 1,024 pixels: half of 4 MiB each.
        let half = self.size / 2;
        let (color, depth) = if r.chance(3) { (0, half) } else { (half, 0) };
        let format = r.below(4) << 1;
        for _ in 0..2 + r.below(3) {
            // Again for each list, as a reset between them sets them to nothing.
            list.color_image(format, 2, 1024, color).depth_image(depth);
            self.textures(r, &mut list);
            list.scissor(0, 0, 0xFFF, 0xFFF, 0, 0);
            for _ in 0..10 + r.below(30) {
                match r.below(10) {
                    0 => {
                        list.scissor(0, 0, 0xFFF, 0xFFF, 0, 0);
                    }
                    1 => {
                        let (x, y) = (r.below(8), r.below(2) * r.below(8));
                        list.scissor(
                            x,
                            y,
                            0xFFF - r.below(8),
                            0xFFF - r.below(8),
                            r.below(2),
                            r.bit(),
                        );
                    }
                    2 => {
                        list.push(self.modes[r.below(3) as usize]);
                    }
                    // One cycle, whose combiner uses texel 1, which looks at the next line too.
                    3 => {
                        list.push(self.modes[0] & !(3 << 52))
                            .combine_as([2, 15, 3, 7], [2, 7, 3, 7]);
                    }
                    4 => {
                        list.push(self.combines[r.below(2) as usize]);
                    }
                    // Tall and narrow: many lines, and few squares. Most end in the middle of a pixel, which is drawn.
                    5 => {
                        let x = r.below(1020 * 4);
                        let wide = if r.chance(2) { r.below(64) * 4 + 2 } else { r.below(1024) };
                        let step = [r.next() as u16, r.next() as u16];
                        list.texture_rectangle(
                            r.bit() == 1,
                            r.below(8),
                            [x, 0, x + wide, 0xFFF],
                            [0, 0],
                            step,
                        );
                        // At times it is the last primitive of its batch.
                        if r.bit() == 0 {
                            list.sync_full();
                        }
                    }
                    6 => {
                        list.fill_rectangle(0, 0, 0xFFF, 0xFFF);
                    }
                    7 => {
                        // A triangle on all lines whose edges can be far outside, with steep or flat slopes.
                        let kind = r.below(8);
                        let start = list.words.len();
                        list.wild_triangle(kind, r);
                        let (yh, ym, yl) =
                            (0x3FFF & (0x4000 - r.below(16)), r.below(0x1000), 0x1000 - r.below(4));
                        list.words[start] =
                            list.words[start] & !0x3FFF_3FFF_3FFF | yl << 32 | ym << 16 | yh;
                        for edge in 1..4 {
                            let slope = [0, 0x3FFF_FFFF, 0x2000_0000, r.next() & 0x3FFF_FFFF]
                                [r.below(4) as usize];
                            list.words[start + edge] = r.next() & 0x0FFF_FFFF_0000_0000 | slope;
                        }
                    }
                    _ => {
                        let start = list.words.len();
                        self.command(r, &mut list, false);
                        // The images stay as they are: a command that sets one is left out. Each of those has one word.
                        if list.words[start..]
                            .iter()
                            .any(|w| matches!(*w >> 56 & 0x3F, 0x3E | 0x3F))
                            && list.words.len() - start <= 2
                        {
                            list.words.truncate(start);
                        }
                    }
                }
            }
            acts.push(Act::Commands(Self::end(r, &mut list)));
            self.between(r, acts);
        }
    }

    /// All of TMEM from somewhere in RDRAM, whose bytes are random, and all tiles with the formats of this seed and random parameters.
    fn textures(&self, r: &mut Random, list: &mut List) {
        let address = r.below(u64::from(self.size)) as u32 & !7;
        list.texture_image(0, 2, 1, address);
        list.tile(7, [0, 2], 0, 0, 0, [0; 4], [0; 4]);
        list.tile_area(0x33, 7, [0, 0, 2047, 0]).pipe_sync();
        for tile in 0..8 {
            let format = self.formats[r.below(2) as usize];
            list.push(0x35 << 56 | format | tile << 24 | r.next() & 0x0003_FFFF_F0FF_FFFF);
            list.tile_area(
                0x32,
                tile,
                [r.below(64), r.below(64), r.below(0x1000), r.below(0x1000)],
            );
        }
    }

    /// Loads of every kind: up to 1,024 lines, many of them before anything is drawn, odd steps, palettes, 32-bit and YUV, and at the end of RDRAM.
    fn loads(&mut self, r: &mut Random, acts: &mut Vec<Act>) {
        let mut list = List::default();
        for _ in 0..2 + r.below(3) {
            self.image(r, &mut list);
            list.scissor(0, 0, 320 * 4, 240 * 4, 0, 0);
            for _ in 0..20 + r.below(300) {
                let (format, bits) = (r.below(8), r.below(4));
                let address =
                    if r.chance(3) { self.edge(r) } else { r.below(u64::from(self.size)) };
                let width = if r.chance(3) { 1 + r.below(1024) } else { 1 + r.below(64) };
                list.texture_image(format, bits, width, address as u32);
                let tile = r.below(8);
                let line = r.below(512);
                list.push(
                    0x35 << 56
                        | (r.below(32) << 51)
                        | line << 41
                        | r.below(512) << 32
                        | tile << 24
                        | r.next() & 0xFF_FFFF,
                );
                let area = match r.below(3) {
                    0 => [r.below(0x1000), r.below(0x1000), r.below(0x1000), r.below(0x1000)],
                    1 => [0, 0, r.below(64) * 4, 0xFFF - r.below(16)],
                    _ => [0, 0, r.below(2048), r.below(0x1000)],
                };
                let command = [0x30, 0x33, 0x34, 0x34][r.below(4) as usize];
                list.tile_area(command, tile, area);
                if r.chance(10) {
                    self.command(r, &mut list, false);
                }
                if r.chance(15) {
                    // Something that uses the loads, and that a later load can read.
                    list.push(self.modes[r.below(3) as usize])
                        .push(self.combines[r.below(2) as usize]);
                    list.texture_rectangle(
                        false,
                        tile,
                        [0, 0, r.below(320 * 4), r.below(240 * 4)],
                        [0, 0],
                        [1 << 10, 1 << 10],
                    );
                }
            }
            list.push(self.modes[0]).texture_rectangle(
                false,
                0,
                [0, 0, 64 * 4, 64 * 4],
                [0, 0],
                [1 << 10, 1 << 10],
            );
            acts.push(Act::Commands(Self::end(r, &mut list)));
            self.between(r, acts);
        }
    }

    /// Something drawn, then many pictures.
    fn pictures(&mut self, r: &mut Random, acts: &mut Vec<Act>) {
        self.random(r, acts, false);
        for _ in 0..8 + r.below(12) {
            acts.push(Act::Picture(self.vi(r)));
        }
    }

    /// The VI's registers: mostly a picture of one of the images, and at times random.
    fn vi(&self, r: &mut Random) -> [u32; 14] {
        if r.chance(4) {
            let mut all = [0; 14].map(|_| r.next() as u32);
            all[0] = all[0] & !1 | 2;
            return all;
        }
        let image = self.colors[r.below(self.colors.len() as u64) as usize];
        let width = (image >> 32 & 0x3FF) as u32 + 1;
        let control =
            [2, 3][r.below(2) as usize] | (r.next() as u32 & (0b1101_1100 | 3 << 8 | 1 << 16));
        let pal = r.chance(3);
        let (h_video, v_video) =
            if pal { (128 << 16 | 768, 95 << 16 | 671) } else { (108 << 16 | 748, 37 << 16 | 511) };
        let jitter =
            |r: &mut Random, v: u32| (v + r.below(64) as u32).wrapping_sub(32) & 0x3FF_03FF;
        let scale = |r: &mut Random| {
            let step = [0x200, 0x400, 0x100, 0, 0xFFF, r.below(0x1000) as u32][r.below(6) as usize];
            (r.below(0x1000) as u32) << 16 & if r.chance(3) { 0xFFF_0000 } else { 0 } | step
        };
        [
            control,
            ((image & 0xFF_FFFF) as u32 + r.below(0x1000) as u32) & 0xFF_FFFF,
            if r.chance(5) { r.below(0x1000) as u32 } else { width },
            r.below(1024) as u32,
            r.below(1024) as u32,
            r.next() as u32,
            if pal { 625 } else { 525 },
            r.next() as u32,
            r.next() as u32,
            if r.chance(4) { jitter(r, h_video) } else { h_video },
            if r.chance(4) { jitter(r, v_video) } else { v_video },
            r.next() as u32,
            scale(r),
            scale(r),
        ]
    }
}
