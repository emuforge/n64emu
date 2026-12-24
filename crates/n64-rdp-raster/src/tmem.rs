//! TMEM: loads into it, and what a tile reads from it.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `hle/rt64_rdp.cpp` (the loads) and `common/rt64_tmem_hasher.h`, with a hash of our own.

use crate::modes::{FMT_RGBA, SIZ_4, SIZ_16, SIZ_32};

pub(crate) const TMEM_BYTES: usize = 4096;
/// In 64-bit words.
pub(crate) const TMEM_WORDS: u32 = 512;

/// A tile's descriptor, with its size in quarters of a texel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tile {
    pub fmt: u8,
    pub siz: u8,
    pub palette: u8,
    pub cms: u8,
    pub cmt: u8,
    pub masks: u8,
    pub maskt: u8,
    pub shifts: u8,
    pub shiftt: u8,
    /// In 64-bit words.
    pub line: u32,
    pub tmem: u32,
    pub uls: u32,
    pub ult: u32,
    pub lrs: u32,
    pub lrt: u32,
}

impl Tile {
    /// Its texels are split between the halves of TMEM.
    pub fn rgba32(&self) -> bool {
        self.siz == SIZ_32 && self.fmt == FMT_RGBA
    }

    /// Texels in a line of TMEM.
    pub fn line_width(&self) -> u32 {
        self.line << (4 + u32::from(self.rgba32()) - u32::from(self.siz))
    }
}

/// The image that loads take texels from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextureImage {
    pub siz: u8,
    pub width: u32,
    pub address: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadKind {
    Tile,
    Block,
    Palette,
}

/// A load, as addresses and counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Load {
    pub kind: LoadKind,
    pub rgba32: bool,
    /// In RDRAM.
    pub start: u32,
    /// The bytes from one row to the next, in RDRAM.
    pub stride: u32,
    pub tmem_start: u32,
    pub tmem_stride: u32,
    /// 64-bit words in a row. A palette has a word of TMEM for each color.
    pub words: u32,
    pub rows: u32,
    pub dxt: u32,
}

impl Load {
    /// The load that a command makes, or `None` when the hardware ignores it.
    pub fn new(kind: LoadKind, tile: &Tile, image: &TextureImage) -> Option<Load> {
        let row_bytes = (image.width << image.siz) >> 1;
        let rgba32 = tile.rgba32();
        let tmem_start = tile.tmem << 3;
        if tile.uls > tile.lrs {
            return None;
        }
        if kind == LoadKind::Block {
            if tile.lrs >= 0x800 {
                return None;
            }
            return Some(Load {
                kind,
                rgba32,
                start: image.address + ((tile.uls << image.siz) >> 1) + row_bytes * tile.ult,
                stride: row_bytes,
                tmem_start,
                tmem_stride: tile.line << 3,
                words: ((tile.lrs - tile.uls) >> (4 - tile.siz)) + 1,
                rows: 1,
                dxt: tile.lrt,
            });
        }
        let rows = (tile.lrt >> 2).checked_sub(tile.ult >> 2)? + 1;
        let texels = (tile.lrs >> 2) - (tile.uls >> 2);
        let palette = kind == LoadKind::Palette;
        Some(Load {
            kind,
            rgba32,
            start: image.address
                + (((tile.uls >> 2) << image.siz) >> 1)
                + row_bytes * (tile.ult >> 2),
            stride: row_bytes,
            tmem_start,
            tmem_stride: tile.line << if palette { 5 } else { 3 },
            words: if palette { texels + 1 } else { (texels >> (4 - tile.siz)) + 1 },
            rows,
            dxt: 0,
        })
    }

    /// Where it stops reading in RDRAM.
    pub fn end(&self) -> u32 {
        let word = if self.kind == LoadKind::Palette { 2 } else { 8 };
        self.start + (self.rows - 1) * self.stride + self.words * word
    }

    /// The 64-bit words of TMEM that it fills, as a start, a count, and the mask that they wrap with.
    pub fn tmem_range(&self) -> (u32, u32, u32) {
        let shift = if self.rgba32 { 2 } else { 3 };
        let bytes = (self.rows - 1) * self.tmem_stride + (self.words << shift);
        let mask = if self.rgba32 { TMEM_WORDS / 2 - 1 } else { TMEM_WORDS - 1 };
        (self.tmem_start >> 3, bytes >> 3, mask)
    }

    /// Runs the load with RDRAM's bytes from [`Load::start`] on, and gives each byte's place in TMEM. What is missing in `bytes` is 0.
    fn run(&self, bytes: &[u8], mut put: impl FnMut(usize, u8)) {
        let (mask, advance) = if self.rgba32 { (0x7FF, 4) } else { (0xFFF, 8) };
        let mut row = self.tmem_start & mask;
        let mut from_row = 0usize;
        let mut swap = 0u32;
        let mut rows = self.rows;
        // Rows without gaps between them, which later ones overwrite when a load goes around TMEM more than once.
        if self.tmem_stride > 0 && self.words * advance == self.tmem_stride {
            let skip = rows.saturating_sub(mask.div_ceil(self.tmem_stride) + 1);
            row = row.wrapping_add(self.tmem_stride.wrapping_mul(skip)) & mask;
            from_row = (self.stride as usize) * (skip as usize);
            swap = (skip & 1) << 2;
            rows -= skip;
        }
        let byte = |at: usize| bytes.get(at).copied().unwrap_or(0);
        for _ in 0..rows {
            let mut from = from_row;
            let mut to = row;
            let mut counter = 0;
            for _ in 0..self.words {
                let at = |i: u32| (to + i) ^ swap;
                match (self.kind, self.rgba32) {
                    (LoadKind::Palette, false) => {
                        for i in 0..8 {
                            put(at(i) as usize, byte(from + (i & 1) as usize));
                        }
                    }
                    (LoadKind::Palette, true) => {
                        for i in 0..4 {
                            put(at(i) as usize, byte(from + (i & 1) as usize));
                            put(at(i) as usize | 0x800, byte(from + (i & 1) as usize));
                        }
                    }
                    (_, false) => {
                        for i in 0..8 {
                            put(at(i) as usize, byte(from + i as usize));
                        }
                    }
                    (_, true) => {
                        for (i, b) in [0, 1, 4, 5].into_iter().enumerate() {
                            put(at(i as u32) as usize, byte(from + b));
                            put(at(i as u32) as usize | 0x800, byte(from + b + 2));
                        }
                    }
                }
                if self.kind == LoadKind::Block {
                    counter += self.dxt;
                    while counter >= 0x800 {
                        to = (to + self.tmem_stride) & mask;
                        counter -= 0x800;
                        swap ^= 4;
                    }
                }
                from += if self.kind == LoadKind::Palette { 2 } else { 8 };
                to = (to + advance) & mask;
            }
            row = (row + self.tmem_stride) & mask;
            from_row += self.stride as usize;
            swap ^= 4;
        }
    }
}

/// TMEM's bytes, and which loads took bytes of RDRAM that commands had drawn, so that only the exact RDP has them.
#[derive(Clone, Debug)]
pub(crate) struct Tmem {
    pub bytes: Box<[u8; TMEM_BYTES]>,
    /// For each 32-bit word, the pending load that it is from, or 0.
    owners: Box<[u32; TMEM_BYTES / 4]>,
    pending: Vec<(u32, Load)>,
    last: u32,
}

impl Default for Tmem {
    fn default() -> Self {
        Tmem {
            bytes: Box::new([0; TMEM_BYTES]),
            owners: Box::new([0; TMEM_BYTES / 4]),
            pending: Vec::new(),
            last: 0,
        }
    }
}

impl Tmem {
    pub fn set(&mut self, bytes: &[u8]) {
        *self = Tmem { last: self.last, ..Tmem::default() };
        let n = bytes.len().min(TMEM_BYTES);
        self.bytes[..n].copy_from_slice(&bytes[..n]);
    }

    /// Runs a load with these bytes. `stale`: commands drew there, so [`Tmem::settle`] has to run it again when a draw needs it.
    pub fn load(&mut self, load: &Load, bytes: &[u8], stale: bool) {
        let owner = if stale {
            self.last = self.last.wrapping_add(1).max(1);
            self.last
        } else {
            0
        };
        let (tmem, owners) = (&mut self.bytes, &mut self.owners);
        load.run(bytes, |at, value| {
            tmem[at] = value;
            owners[at / 4] = owner;
        });
        if stale {
            self.pending.push((owner, *load));
        }
        if !self.pending.is_empty() {
            let owners = &self.owners;
            self.pending.retain(|p| owners.contains(&p.0));
        }
    }

    /// The pending loads that these 64-bit words are from.
    pub fn stale(&self, words: std::ops::Range<u32>) -> Vec<(u32, Load)> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let owners = &self.owners
            [words.start.min(TMEM_WORDS) as usize * 2..words.end.min(TMEM_WORDS) as usize * 2];
        self.pending.iter().filter(|p| owners.contains(&p.0)).copied().collect()
    }

    /// Puts the bytes of a pending load in, where no later load wrote.
    pub fn settle(&mut self, id: u32, load: &Load, bytes: &[u8]) {
        let (tmem, owners) = (&mut self.bytes, &self.owners);
        load.run(bytes, |at, value| {
            if owners[at / 4] == id {
                tmem[at] = value;
            }
        });
        for owner in self.owners.iter_mut().filter(|o| **o == id) {
            *owner = 0;
        }
        self.pending.retain(|p| p.0 != id);
    }
}

/// A 64-bit hash of our own: each 8 bytes are multiplied into it, and the halves of the product are folded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hash(u64);

impl Hash {
    pub fn new() -> Self {
        Hash(0x9E37_79B9_7F4A_7C15)
    }

    pub fn word(&mut self, v: u64) {
        let product = u128::from(self.0 ^ v ^ 0xD6E8_FEB8_6659_FD93)
            * u128::from(0xA076_1D64_78BD_642F ^ self.0.rotate_left(23) | 1);
        self.0 = (product as u64) ^ ((product >> 64) as u64);
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.word(u64::from_le_bytes(*w));
        }
        let mut last = [0; 8];
        last[..rest.len()].copy_from_slice(rest);
        self.word(u64::from_le_bytes(last) ^ ((bytes.len() as u64) << 56));
    }

    pub fn value(self) -> u64 {
        self.0
    }
}

/// Bytes of TMEM in one row of a tile that is this wide.
fn row_bytes(tile: &Tile, width: u32) -> u32 {
    let siz = if tile.rgba32() { SIZ_16 } else { tile.siz };
    ((width << siz) >> 1).max(1)
}

/// The tile can read more than TMEM has, so that no image of it can be made.
pub(crate) fn needs_raw(tile: &Tile, width: u32, height: u32, tlut: u32) -> bool {
    let size = if tile.rgba32() || tlut != 0 { TMEM_BYTES as u32 / 2 } else { TMEM_BYTES as u32 };
    let last = (width << tile.siz.min(SIZ_16)) >> 1;
    (tile.line << 3).saturating_mul(height.saturating_sub(1)).saturating_add(last) > size
}

/// A hash of all that an image of this tile depends on.
pub(crate) fn hash_tile(
    tmem: &[u8; TMEM_BYTES],
    tile: &Tile,
    width: u32,
    height: u32,
    tlut: u32,
) -> u64 {
    let half = tile.rgba32() || tlut != 0;
    let size = if half { TMEM_BYTES / 2 } else { TMEM_BYTES };
    let mask = size - 1;
    let drawn = row_bytes(tile, width) as usize;
    let line = (tile.line as usize) << 3;
    let start = ((tile.tmem as usize) << 3) & mask;
    let mut hash = Hash::new();
    let mut used = [0u64; 4];
    let mut update = |bytes: &[u8]| {
        hash.bytes(bytes);
        if tlut != 0 {
            for &b in bytes {
                if tile.siz == SIZ_4 {
                    used[0] |= 1 << (b & 15) | 1 << (b >> 4);
                } else {
                    used[usize::from(b >> 6)] |= 1 << (b & 63);
                }
            }
        }
    };
    let mut part = |mut at: usize, upper: usize, mut count: usize, odd: bool| {
        if at + count > size {
            let first = size - at;
            update(&tmem[at | upper..(at | upper) + first]);
            count = (count - first).min(at);
            at = 0;
        }
        if odd {
            // The two halves of each word are swapped, so the last word is not read in full from its start.
            let words = count & !7;
            update(&tmem[at | upper..(at | upper) + words]);
            at += words;
            count -= words;
            if count > 4 {
                update(&tmem[at | upper..(at | upper) + 8]);
            } else if count > 0 {
                update(&tmem[(at + 4) | upper..((at + 4) | upper) + count]);
            }
        } else {
            update(&tmem[at | upper..(at | upper) + count]);
        }
    };
    let halves = if tile.rgba32() { 2 } else { 1 };
    for h in 0..halves {
        if line > drawn {
            for y in 0..height as usize {
                part((start + y * line) & mask, h * size, drawn, y & 1 != 0);
            }
        } else {
            let all = line * (height.max(1) as usize - 1) + drawn;
            part(start, h * size, all.min(size), false);
        }
    }
    if tlut != 0 {
        let palette =
            TMEM_BYTES / 2 + if tile.siz == SIZ_4 { usize::from(tile.palette) << 7 } else { 0 };
        for (i, &bits) in used.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let entry = palette + (i * 64 + bits.trailing_zeros() as usize) * 8;
                hash.bytes(&tmem[entry..entry + 8]);
                bits &= bits - 1;
            }
        }
    }
    hash.word(u64::from(width) << 32 | u64::from(height));
    hash.word(
        u64::from(tlut) << 32
            | u64::from(tile.line) << 16
            | u64::from(tile.siz) << 8
            | u64::from(tile.fmt),
    );
    hash.value()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::{FMT_CI, SIZ_8};

    fn ram() -> Vec<u8> {
        (0..0x4000u32).map(|i| (i * 7 + (i >> 8)) as u8).collect()
    }

    fn run(tmem: &mut Tmem, load: &Load, ram: &[u8]) {
        tmem.load(load, &ram[load.start as usize..load.end() as usize], false);
    }

    #[test]
    fn a_tile_goes_in_row_by_row_with_the_words_of_odd_rows_swapped() {
        let ram = ram();
        let tile = Tile { siz: SIZ_16, line: 2, lrs: 7 << 2, lrt: 1 << 2, ..Tile::default() };
        let image = TextureImage { siz: SIZ_16, width: 32, address: 0x100 };
        let load = Load::new(LoadKind::Tile, &tile, &image).unwrap();
        assert_eq!((load.words, load.rows, load.tmem_range()), (2, 2, (0, 4, 511)));
        let mut tmem = Tmem::default();
        run(&mut tmem, &load, &ram);
        assert_eq!(tmem.bytes[..16], ram[0x100..0x110]);
        assert_eq!(tmem.bytes[16..20], ram[0x144..0x148]);
        assert_eq!(tmem.bytes[20..24], ram[0x140..0x144]);
    }

    #[test]
    fn a_block_swaps_when_its_counter_overflows() {
        let ram = ram();
        // Two words in a row, so the counter overflows after each second word.
        let tile = Tile { siz: SIZ_16, lrs: 15, lrt: 0x400, ..Tile::default() };
        let image = TextureImage { siz: SIZ_16, width: 1, address: 0x200 };
        let load = Load::new(LoadKind::Block, &tile, &image).unwrap();
        let mut tmem = Tmem::default();
        run(&mut tmem, &load, &ram);
        assert_eq!(tmem.bytes[..16], ram[0x200..0x210]);
        assert_eq!(tmem.bytes[16..20], ram[0x214..0x218]);
        assert_eq!(tmem.bytes[20..24], ram[0x210..0x214]);
    }

    #[test]
    fn a_palette_has_each_color_four_times() {
        let ram = ram();
        let tile = Tile { tmem: 256, lrs: 15 << 2, ..Tile::default() };
        let image = TextureImage { siz: SIZ_16, width: 1, address: 0x300 };
        let load = Load::new(LoadKind::Palette, &tile, &image).unwrap();
        assert_eq!(load.tmem_range(), (256, 16, 511));
        let mut tmem = Tmem::default();
        run(&mut tmem, &load, &ram);
        for c in 0..16 {
            for i in 0..4 {
                assert_eq!(tmem.bytes[0x800 + c * 8 + i * 2..][..2], ram[0x300 + c * 2..][..2]);
            }
        }
    }

    #[test]
    fn a_load_that_goes_around_tmem_ends_as_if_every_row_was_loaded() {
        let ram = ram();
        for (rows, words) in [(60, 5), (129, 5), (74, 7), (130, 7), (201, 7)] {
            let load = Load {
                kind: LoadKind::Tile,
                rgba32: false,
                start: 0,
                stride: 56,
                tmem_start: 72,
                tmem_stride: 56,
                words,
                rows,
                dxt: 0,
            };
            let mut tmem = Tmem::default();
            run(&mut tmem, &load, &ram);
            let mut expected = [0; TMEM_BYTES];
            for y in 0..rows as usize {
                for x in 0..words as usize * 8 {
                    let to = (72 + y * 56 + x) & 0xFFF;
                    expected[to ^ if y & 1 != 0 { 4 } else { 0 }] = ram[y * 56 + x];
                }
            }
            assert_eq!(*tmem.bytes, expected, "{rows} rows");
        }
    }

    #[test]
    fn only_words_that_a_pending_load_still_has_are_settled() {
        let ram = ram();
        let image = TextureImage { siz: SIZ_16, width: 32, address: 0 };
        let tile = Tile { siz: SIZ_16, line: 4, lrs: 15 << 2, ..Tile::default() };
        let first = Load::new(LoadKind::Tile, &tile, &image).unwrap();
        let mut tmem = Tmem::default();
        tmem.load(&first, &[1; 32], true);
        let second = Load::new(LoadKind::Tile, &Tile { lrs: 3 << 2, ..tile }, &image).unwrap();
        tmem.load(&second, &[2; 8], false);
        assert!(tmem.stale(0..1).is_empty());
        let stale = tmem.stale(0..4);
        assert_eq!(stale.len(), 1);
        tmem.settle(stale[0].0, &stale[0].1, &ram[..32]);
        assert_eq!(tmem.bytes[..8], [2; 8]);
        assert_eq!(tmem.bytes[8..32], ram[8..32]);
        assert!(tmem.stale(0..512).is_empty());
    }

    #[test]
    fn a_hash_depends_on_used_colors_only() {
        let mut tmem = [0u8; TMEM_BYTES];
        tmem[0] = 3;
        let tile = Tile { fmt: FMT_CI, siz: SIZ_8, line: 1, ..Tile::default() };
        let before = hash_tile(&tmem, &tile, 8, 1, 2 << 14);
        tmem[0x800 + 4 * 8] = 9;
        assert_eq!(before, hash_tile(&tmem, &tile, 8, 1, 2 << 14));
        tmem[0x800 + 3 * 8] = 9;
        assert_ne!(before, hash_tile(&tmem, &tile, 8, 1, 2 << 14));
    }

    #[test]
    fn a_tile_larger_than_tmem_is_read_raw() {
        let tile = Tile { siz: SIZ_16, line: 16, ..Tile::default() };
        assert!(!needs_raw(&tile, 64, 32, 0));
        assert!(needs_raw(&tile, 64, 33, 0));
        assert!(needs_raw(&tile, 64, 32, 2 << 14));
    }
}
