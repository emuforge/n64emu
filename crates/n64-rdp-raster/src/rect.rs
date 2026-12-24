//! Rectangles in quarters of a pixel. The names of the base's `FixedRect` are kept where they say the same.

/// A rectangle with its corners in quarters of a pixel. It holds nothing until something is merged into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub ulx: i32,
    pub uly: i32,
    pub lrx: i32,
    pub lry: i32,
}

impl Default for Rect {
    fn default() -> Self {
        Rect { ulx: i32::MAX, uly: i32::MAX, lrx: i32::MIN, lry: i32::MIN }
    }
}

/// Up to the next whole pixel, or down to it.
fn whole(v: i32, up: bool) -> i32 {
    (if up { v.saturating_add(3) } else { v }) >> 2
}

impl Rect {
    pub fn new(ulx: i32, uly: i32, lrx: i32, lry: i32) -> Self {
        Rect { ulx, uly, lrx, lry }
    }

    pub fn is_empty(&self) -> bool {
        self.ulx >= self.lrx || self.uly >= self.lry
    }

    /// Nothing was merged yet.
    pub fn is_null(&self) -> bool {
        self.ulx > self.lrx || self.uly > self.lry
    }

    pub fn merge(&mut self, other: Rect) {
        self.ulx = self.ulx.min(other.ulx);
        self.uly = self.uly.min(other.uly);
        self.lrx = self.lrx.max(other.lrx);
        self.lry = self.lry.max(other.lry);
    }

    pub fn intersection(&self, other: Rect) -> Rect {
        Rect {
            ulx: self.ulx.max(other.ulx),
            uly: self.uly.max(other.uly),
            lrx: self.lrx.min(other.lrx),
            lry: self.lry.min(other.lry),
        }
    }

    pub fn left(&self, up: bool) -> i32 {
        whole(self.ulx, up)
    }

    pub fn top(&self, up: bool) -> i32 {
        whole(self.uly, up)
    }

    pub fn right(&self, up: bool) -> i32 {
        whole(self.lrx, up)
    }

    pub fn bottom(&self, up: bool) -> i32 {
        whole(self.lry, up)
    }

    /// Pixels in a row, with both edges rounded up.
    pub fn width(&self) -> i32 {
        self.right(true) - self.left(true)
    }

    /// Rows, with both edges rounded up.
    pub fn height(&self) -> i32 {
        self.bottom(true) - self.top(true)
    }
}

/// Whole pixels of an image: left, top, right and bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Area {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Area {
    pub fn new(left: u32, top: u32, right: u32, bottom: u32) -> Self {
        Area { left, top, right, bottom }
    }

    pub fn is_empty(&self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    pub fn width(&self) -> u32 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(&self) -> u32 {
        self.bottom.saturating_sub(self.top)
    }

    pub fn merge(&mut self, other: Area) {
        if self.is_empty() {
            *self = other;
        } else if !other.is_empty() {
            self.left = self.left.min(other.left);
            self.top = self.top.min(other.top);
            self.right = self.right.max(other.right);
            self.bottom = self.bottom.max(other.bottom);
        }
    }

    pub fn clamped(&self, width: u32, height: u32) -> Area {
        Area {
            left: self.left.min(width),
            top: self.top.min(height),
            right: self.right.min(width),
            bottom: self.bottom.min(height),
        }
    }
}

/// Byte ranges, merged and in order.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ranges(Vec<(u32, u32)>);

impl Ranges {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.0.iter().copied()
    }

    pub fn add(&mut self, start: u32, end: u32) {
        if start >= end {
            return;
        }
        // The first range that ends at or after the new one's start.
        let first = self.0.partition_point(|r| r.1 < start);
        let mut merged = (start, end);
        let mut last = first;
        while last < self.0.len() && self.0[last].0 <= end {
            merged.0 = merged.0.min(self.0[last].0);
            merged.1 = merged.1.max(self.0[last].1);
            last += 1;
        }
        self.0.splice(first..last, [merged]);
    }

    pub fn remove(&mut self, start: u32, end: u32) {
        if start >= end || !self.overlaps(start, end) {
            return;
        }
        let mut kept = Vec::with_capacity(self.0.len() + 1);
        for &(s, e) in &self.0 {
            if e <= start || s >= end {
                kept.push((s, e));
                continue;
            }
            if s < start {
                kept.push((s, start));
            }
            if e > end {
                kept.push((end, e));
            }
        }
        self.0 = kept;
    }

    pub fn overlaps(&self, start: u32, end: u32) -> bool {
        let first = self.0.partition_point(|r| r.1 <= start);
        first < self.0.len() && self.0[first].0 < end
    }

    pub fn append(&mut self, other: &mut Ranges) {
        for (s, e) in std::mem::take(&mut other.0) {
            self.add(s, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_split_and_overlap() {
        let mut r = Ranges::default();
        r.add(10, 20);
        r.add(30, 40);
        r.add(20, 30);
        assert_eq!(r.iter().collect::<Vec<_>>(), [(10, 40)]);
        r.remove(15, 18);
        assert_eq!(r.iter().collect::<Vec<_>>(), [(10, 15), (18, 40)]);
        assert!(r.overlaps(14, 16));
        assert!(!r.overlaps(15, 18));
        r.add(0, 100);
        assert_eq!(r.iter().collect::<Vec<_>>(), [(0, 100)]);
    }

    #[test]
    fn a_rectangle_rounds_its_edges_up() {
        let r = Rect::new(1, 4, 9, 12);
        assert_eq!((r.left(false), r.left(true), r.right(true), r.width()), (0, 1, 3, 2));
        assert!(Rect::default().is_null());
    }
}
