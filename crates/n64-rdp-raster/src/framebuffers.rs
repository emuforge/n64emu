//! What is known of the framebuffers in RDRAM, which part of TMEM came from one, and the copies of them that tiles use.
//!
//! Ported from RT64 (MIT, the RT64 contributors): `hle/rt64_framebuffer_manager.cpp` and `hle/rt64_framebuffer.cpp`. The images themselves
//! are in `gpu`.

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::modes::{FMT_DEPTH, FMT_RGBA, SIZ_4, SIZ_8, SIZ_16, SIZ_32};
use crate::tmem::TMEM_WORDS;

/// A part of a framebuffer, in its pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct FramebufferTile {
    pub address: u32,
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub line_width: u32,
    pub siz: u8,
    pub fmt: u8,
    pub dither: u8,
}

impl FramebufferTile {
    fn valid(&self) -> bool {
        self.bottom > self.top && self.right > self.left
    }
}

/// A color or a depth image that commands drew into.
#[derive(Clone, Debug, Default)]
pub(crate) struct Framebuffer {
    pub start: u32,
    pub end: u32,
    pub width: u32,
    pub height: u32,
    pub siz: u8,
    pub fmt: u8,
    max_height: u32,
    timestamp: u64,
    pub width_changed: bool,
    pub siz_changed: bool,
    pub ram_changed: bool,
    dither: [u32; 4],
    /// The bytes that commands drew, from the start on.
    pub ram_bytes: u32,
    /// Bytes that something else wrote since.
    pub modified: u32,
    /// Copies of parts of it, as long as nothing drew there since.
    copies: HashMap<FramebufferTile, u32>,
    copies_of: (u64, u64),
}

impl Framebuffer {
    pub fn row_bytes(&self, width: u32) -> u32 {
        (width << self.siz) >> 1
    }

    fn overlaps(&self, start: u32, end: u32) -> bool {
        self.start < end && self.end > start
    }

    fn best_dither(&self) -> u8 {
        let mut best = 0;
        for i in 1..4 {
            if self.dither[i] > self.dither[best] {
                best = i;
            }
        }
        best as u8
    }

    pub fn take_changed(&mut self) -> bool {
        let changed = self.width_changed || self.siz_changed || self.ram_changed;
        self.width_changed = false;
        self.siz_changed = false;
        self.ram_changed = false;
        changed
    }
}

/// Words of TMEM that came from a framebuffer.
#[derive(Clone, Copy, Debug)]
struct Region {
    tile: FramebufferTile,
    copy: u32,
    start: u32,
    end: u32,
}

/// The copy of a framebuffer that a tile can use, with its size as the tile counts texels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopyMatch {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// The framebuffer's.
    pub siz: u8,
    pub fmt: u8,
    pub reinterpret: bool,
}

#[derive(Clone, Copy, Debug)]
struct CopySlot {
    texture: [u32; 2],
    used: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Framebuffers {
    list: BTreeMap<u32, Framebuffer>,
    /// The newest first.
    regions: VecDeque<Region>,
    copies: Vec<CopySlot>,
    /// Goes up when copies that were used may be used again.
    used: u64,
    timestamp: u64,
}

/// Copies come in sizes of these many pixels, so that they fit more often.
fn rounded(v: u32) -> u32 {
    v.max(1).next_multiple_of(32)
}

impl Framebuffers {
    /// The framebuffer at this address, with this shape, for a draw that goes down to `height`.
    pub fn get(&mut self, address: u32, siz: u8, width: u32, height: u32) -> &mut Framebuffer {
        let fb = self.list.entry(address).or_insert_with(|| Framebuffer {
            start: address,
            siz,
            width,
            ..Framebuffer::default()
        });
        if fb.width != width || fb.siz != siz {
            fb.width_changed |= fb.width != width;
            fb.siz_changed |= fb.siz != siz;
            fb.width = width;
            fb.siz = siz;
            fb.max_height = height;
            fb.ram_bytes = 0;
        } else {
            fb.max_height = fb.max_height.max(height);
        }
        fb.height = fb.max_height;
        fb.end = fb.start + fb.row_bytes(fb.width) * fb.height;
        fb
    }

    pub fn find_mut(&mut self, address: u32) -> Option<&mut Framebuffer> {
        self.list.get_mut(&address)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Framebuffer> {
        self.list.values_mut()
    }

    /// The newest one that has this address in it and passes `fits`.
    pub fn shown(&self, address: u32, fits: impl Fn(&Framebuffer) -> bool) -> Option<&Framebuffer> {
        self.list
            .values()
            .filter(|fb| fb.overlaps(address, address + 1) && fits(fb))
            .max_by_key(|fb| fb.timestamp)
    }

    pub fn remove(&mut self, address: u32) {
        self.list.remove(&address);
    }

    /// Everything is forgotten but the numbers of the copies.
    pub fn clear(&mut self) {
        self.list.clear();
        self.regions.clear();
        self.used += 1;
    }

    /// The one that overlaps this range and was drawn last.
    fn newest(&mut self, start: u32, end: u32) -> Option<&mut Framebuffer> {
        self.list.values_mut().filter(|fb| fb.overlaps(start, end)).max_by_key(|fb| fb.timestamp)
    }

    pub fn next_timestamp(&mut self) -> u64 {
        self.timestamp += 1;
        self.timestamp
    }

    /// Commands drew `bytes` of this framebuffer. Others that overlap them have to take them from RDRAM.
    pub fn drawn(&mut self, address: u32, bytes: u32, fmt: u8, timestamp: u64, dither: [u32; 4]) {
        if let Some(fb) = self.list.get_mut(&address) {
            fb.ram_bytes = fb.ram_bytes.max(bytes);
            fb.modified = fb.modified.saturating_sub(bytes);
            fb.fmt = fmt;
            fb.timestamp = timestamp;
            for (count, more) in fb.dither.iter_mut().zip(dither) {
                *count += more;
            }
        }
        for (_, fb) in self.list.iter_mut().filter(|(a, _)| **a != address) {
            fb.ram_changed |= fb.overlaps(address, address + bytes);
        }
    }

    /// The frame is over: heights are found out again.
    pub fn end_frame(&mut self) {
        for fb in self.list.values_mut() {
            fb.max_height = 0;
            fb.dither = [0; 4];
        }
    }

    /// Copies that the commands so far used may be made anew.
    pub fn end_workload(&mut self) {
        // Regions of TMEM can still name a copy, so only those that none names can be used again.
        for region in &self.regions {
            if let Some(slot) = self.copies.get_mut(region.copy as usize)
                && region.tile.valid()
            {
                slot.used = self.used + 1;
            }
        }
        self.used += 1;
    }

    /// A free copy of this size, by its number.
    pub fn new_copy(&mut self, width: u32, height: u32) -> u32 {
        let texture = [rounded(width), rounded(height)];
        let used = self.used;
        if let Some(i) = self.copies.iter().position(|c| c.used < used && c.texture == texture) {
            self.copies[i].used = used;
            return i as u32;
        }
        self.copies.push(CopySlot { texture, used });
        (self.copies.len() - 1) as u32
    }

    /// A load took `start..end` of RDRAM to these words of TMEM. Gives the copy that has to be made now, if there is one.
    pub fn loaded(
        &mut self,
        range: (u32, u32),
        words: (u32, u32, u32),
        shape: (u32, u32),
        rgba32: bool,
        copy: bool,
    ) -> Option<(u32, FramebufferTile)> {
        let used = self.used;
        let fb = self.newest(range.0, range.1)?;
        let tile = if copy { make_tile(fb, range, shape) } else { None };
        let mut created = None;
        let mut id = 0;
        if let Some(tile) = tile {
            let of = (used, fb.timestamp);
            if fb.copies_of != of {
                fb.copies.clear();
                fb.copies_of = of;
            }
            if let Some(&known) = fb.copies.get(&tile) {
                id = known;
            } else {
                let address = fb.start;
                id = self.new_copy(tile.right - tile.left, tile.bottom - tile.top);
                if let Some(fb) = self.list.get_mut(&address) {
                    fb.copies.insert(tile, id);
                }
                created = Some((id, tile));
            }
        }
        if let Some(tile) = tile {
            self.insert_regions(tile, id, words, rgba32);
        }
        created
    }

    fn insert_regions(
        &mut self,
        tile: FramebufferTile,
        copy: u32,
        words: (u32, u32, u32),
        rgba32: bool,
    ) {
        let (start, count, mask) = words;
        let start = start & mask;
        let count = count.min(mask + 1);
        for half in 0..=u32::from(rgba32) {
            let add = half * TMEM_WORDS / 2;
            let end = start + count;
            // The part that goes around to the start of TMEM is a region of its own.
            let inside = end.min(mask + 1);
            if inside > start {
                self.regions.push_front(Region {
                    tile,
                    copy,
                    start: start + add,
                    end: inside + add,
                });
            }
            if end > mask + 1 {
                self.regions.push_front(Region {
                    tile,
                    copy,
                    start: add,
                    end: end - (mask + 1) + add,
                });
            }
        }
    }

    /// A load writes these words of TMEM. `mask` wraps them, and with the mask of a half, both halves are written.
    pub fn discard_regions(&mut self, start: u32, count: u32, mask: u32) {
        let halves = if mask == TMEM_WORDS - 1 { 1 } else { 2 };
        let start = start & mask;
        let count = count.min(mask + 1);
        for half in 0..halves {
            let add = half * TMEM_WORDS / 2;
            let end = start + count;
            self.discard_words(start + add, end.min(mask + 1) + add);
            if end > mask + 1 {
                self.discard_words(add, end - (mask + 1) + add);
            }
        }
    }

    fn discard_words(&mut self, start: u32, end: u32) {
        let mut right = Vec::new();
        self.regions.retain_mut(|r| {
            if r.start >= end || r.end <= start {
                return true;
            }
            if r.start >= start && r.end <= end {
                return false;
            }
            // What is left of a region no longer has the shape of its copy.
            r.tile = FramebufferTile::default();
            if r.start < start && r.end > end {
                right.push(Region { start: end, ..*r });
                r.end = start;
            } else if r.start < start {
                r.end = start;
            } else {
                r.start = end;
            }
            true
        });
        self.regions.extend(right);
    }

    /// As [`Self::find_copy`], for a tile without an end, whose first row is these words. The copy has to begin where the tile does, and the
    /// caller has to see to it that it has every texel that is read.
    pub fn find_copy_at(
        &self,
        row: (u32, u32),
        line_width: u32,
        siz: u8,
        fmt: u8,
    ) -> Option<CopyMatch> {
        let r = self.regions.iter().find(|r| row.0 >= r.start && row.0 < r.end)?;
        if r.start == row.0 { self.find_copy(row, line_width, siz, fmt) } else { None }
    }

    /// The copy of a framebuffer that a tile with these words of TMEM can use.
    pub fn find_copy(
        &self,
        words: (u32, u32),
        line_width: u32,
        siz: u8,
        fmt: u8,
    ) -> Option<CopyMatch> {
        let r = self
            .regions
            .iter()
            .find(|r| r.tile.valid() && words.0 >= r.start && words.1 <= r.end)?;
        let from = r.tile;
        let mut width = from.right - from.left;
        // Depth and 16-bit color are converted without losing precision when the copy is made.
        let depth = from.siz == SIZ_16
            && siz == SIZ_16
            && ((from.fmt == FMT_RGBA && fmt == FMT_DEPTH)
                || (from.fmt == FMT_DEPTH && fmt == FMT_RGBA));
        let mut reinterpret = !depth && (from.siz == SIZ_8 || from.fmt != fmt);
        if from.line_width == line_width && from.siz == siz {
            // As it is.
        } else if from.siz > siz && from.line_width << (from.siz - siz) == line_width {
            width <<= from.siz - siz;
            reinterpret = true;
        } else if from.siz < siz && line_width << (siz - from.siz) == from.line_width {
            width >>= siz - from.siz;
            reinterpret = true;
        } else {
            return None;
        }
        if siz == SIZ_32 && fmt == FMT_RGBA {
            // The other half of TMEM has to be from the same load.
            let half = TMEM_WORDS / 2;
            self.regions
                .iter()
                .find(|o| o.copy == r.copy && o.start == r.start + half && o.end == r.end + half)?;
        }
        Some(CopyMatch {
            id: r.copy,
            width,
            height: from.bottom - from.top,
            siz: from.siz,
            fmt: from.fmt,
            reinterpret,
        })
    }
}

/// The part of a framebuffer that a load reads, if it is a rectangle of whole pixels.
fn make_tile(fb: &Framebuffer, range: (u32, u32), shape: (u32, u32)) -> Option<FramebufferTile> {
    let (mut start, end) = range;
    let (line_width, tile_height) = shape;
    let stride = fb.row_bytes(fb.width);
    if stride == 0 {
        return None;
    }
    if start < fb.start {
        start += (fb.start - start).div_ceil(stride) * stride;
    }
    if start >= fb.end || end.min(fb.end) <= start {
        return None;
    }
    let bytes = end.min(fb.end) - fb.start;
    let last_row = bytes.div_ceil(stride);
    let offset = start - fb.start;
    let pixel = (1u32 << fb.siz >> 1).max(1);
    if !offset.is_multiple_of(pixel) {
        return None;
    }
    let shift = u32::from(fb.siz == SIZ_4);
    let row_offset = offset % stride;
    let left = (row_offset / pixel) << shift;
    let top = offset / stride;
    let right =
        left + if line_width > 0 { line_width } else { ((stride - row_offset) / pixel) << shift };
    let bottom = if tile_height > 0 {
        top + tile_height
    } else {
        let rows = ((end - start) / stride).max(1);
        // A block has no rows of its own, so several of the framebuffer's have to start where it does.
        if rows > 1 && row_offset > 0 {
            return None;
        }
        top + rows
    };
    let right = right.min(fb.width);
    let bottom = bottom.min(fb.height).min(last_row);
    if bottom <= top || right <= left {
        return None;
    }
    Some(FramebufferTile {
        address: fb.start,
        left,
        top,
        right,
        bottom,
        line_width: if line_width > 0 { line_width } else { right - left },
        siz: fb.siz,
        fmt: fb.fmt,
        dither: fb.best_dither(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::FMT_CI;

    fn drawn() -> Framebuffers {
        let mut f = Framebuffers::default();
        let end = f.get(0x1000, SIZ_16, 64, 32).end;
        assert_eq!(end, 0x1000 + 64 * 2 * 32);
        let t = f.next_timestamp();
        f.drawn(0x1000, 64 * 2 * 32, FMT_RGBA, t, [0; 4]);
        f
    }

    #[test]
    fn a_load_from_a_framebuffer_makes_one_copy() {
        let mut f = drawn();
        let range = (0x1000 + 128 * 4, 0x1000 + 128 * 12);
        let (id, tile) = f.loaded(range, (0, 128, 511), (64, 8), false, true).unwrap();
        assert_eq!((tile.left, tile.top, tile.right, tile.bottom), (0, 4, 64, 12));
        assert!(f.loaded(range, (0, 128, 511), (64, 8), false, true).is_none());
        let found = f.find_copy((0, 127), 64, SIZ_16, FMT_RGBA).unwrap();
        assert_eq!((found.id, found.width, found.height, found.reinterpret), (id, 64, 8, false));
        // As an 8-bit texture it is twice as wide.
        let bytes = f.find_copy((0, 127), 128, SIZ_8, FMT_CI).unwrap();
        assert_eq!((bytes.width, bytes.reinterpret), (128, true));
        assert!(f.find_copy((0, 127), 32, SIZ_16, FMT_RGBA).is_none());
    }

    #[test]
    fn a_later_load_takes_the_words_away() {
        let mut f = drawn();
        f.loaded((0x1000, 0x1400), (0, 128, 511), (64, 8), false, true).unwrap();
        f.discard_regions(120, 4, 511);
        assert!(f.find_copy((0, 100), 64, SIZ_16, FMT_RGBA).is_none());
    }

    #[test]
    fn a_framebuffer_that_another_one_drew_over_is_changed() {
        let mut f = drawn();
        f.get(0x1100, SIZ_16, 32, 4);
        let t = f.next_timestamp();
        f.drawn(0x1100, 32 * 2 * 4, FMT_RGBA, t, [0; 4]);
        assert!(f.find_mut(0x1000).unwrap().take_changed());
        assert!(!f.find_mut(0x1100).unwrap().take_changed());
    }
}
