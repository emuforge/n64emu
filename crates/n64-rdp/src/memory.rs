//! RDRAM with its ninth bits, as the console and this crate share it. No Vulkan is in here.

use std::ops::Range;
use std::sync::Arc;

/// How many bytes of RDRAM are copied together. [`crate::Rdp::pending`] is in whole pages of this size.
pub const PAGE: u32 = 1024;

/// The main memory as the console sees it.
///
/// **A range that goes past the end is cut short, and one that starts there or ends before it starts is empty.** Nothing panics, so whoever
/// calls has to look at the length of what comes back.
///
/// The console calls [`crate::Rdp::finish`] first: before it reads where [`crate::Rdp::pending_writes`] says, and before it writes anywhere in
/// [`crate::Rdp::pending`]. That is so for the ninth bits of these bytes too.
pub trait Memory {
    /// Its bytes, in the N64's order.
    fn bytes(&self) -> &[u8];

    /// Lends these bytes to be written, and marks them as changed. It leaves the ninth bits alone: what a processor's write or a DMA does
    /// to them is a rule of the console, which uses [`Memory::write_ninth`].
    fn write(&mut self, range: Range<u32>) -> &mut [u8];

    /// The ninth bits, one for each byte of RDRAM. Bit 7 of the first byte here is the ninth bit of byte 0 of RDRAM, bit 6 that of byte 1, and so on.
    ///
    /// The RDP keeps two of them for each 16-bit unit of RDRAM, as one number from 0 to 3. Nothing is lost between the two forms. **That the
    /// higher bit of that number is the ninth bit of the first byte is a guess.** paraLLEl-RDP does not need to know, and no source that was used says.
    fn ninth(&self) -> &[u8];

    /// Lends ninth bits to be written, and marks them as changed. The range is in bytes of what [`Memory::ninth`] gives, so
    /// each of them is for 8 bytes of RDRAM.
    fn write_ninth(&mut self, range: Range<u32>) -> &mut [u8];
}

/// The GPU has two ninth bits in one byte for each 16 bits of RDRAM, as a number from 0 to 3. **This is the one place that says which byte of RDRAM
/// each bit belongs to.** With `true`, the higher bit is the first byte's. That is a guess: see [`Memory::ninth`].
const HIGH_BIT_IS_FIRST: bool = true;

/// Four pairs as the GPU has them, as one byte of [`Memory::ninth`].
pub(crate) fn pack_ninth(pairs: [u8; 4]) -> u8 {
    // Two pairs at a time and then all four, so that a compiler can do many of them side by side.
    let v = u32::from_le_bytes(pairs);
    let v = if HIGH_BIT_IS_FIRST {
        v & 0x0303_0303
    } else {
        (v & 0x0101_0101) << 1 | v >> 1 & 0x0101_0101
    };
    let v = (v << 2 | v >> 8) & 0x000F_000F;
    (v << 4 | v >> 16) as u8
}

/// The other way round.
pub(crate) fn unpack_ninth(byte: u8) -> [u8; 4] {
    let v = u32::from(byte);
    let v = v >> 4 | (v & 0xF) << 16;
    let v = v >> 2 & 0x0003_0003 | (v & 0x0003_0003) << 8;
    let v = if HIGH_BIT_IS_FIRST { v } else { (v & 0x0101_0101) << 1 | v >> 1 & 0x0101_0101 };
    v.to_le_bytes()
}

/// Which pages were changed: one bit for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pages(Vec<u64>);

impl Pages {
    fn new(count: usize, all: bool) -> Pages {
        Pages(vec![if all { u64::MAX } else { 0 }; count.div_ceil(64)])
    }

    /// Marks the pages from `first` up to and with `last`.
    #[inline]
    fn mark(&mut self, first: usize, last: usize) {
        // Nearly every write is inside one page.
        if let Some(word) = self.0.get_mut(first / 64) {
            *word |= 1 << (first % 64);
        }
        for page in first + 1..=last {
            if let Some(word) = self.0.get_mut(page / 64) {
                *word |= 1 << (page % 64);
            }
        }
    }

    /// Adds the marked pages of `set` to `out`, in order. They are not marked any more.
    pub(crate) fn take_all(&mut self, set: &PageSet, out: &mut Vec<usize>) {
        for (i, (marked, wanted)) in self.0.iter_mut().zip(&set.0).enumerate() {
            let mut bits = *marked & wanted;
            *marked &= !wanted;
            while bits != 0 {
                out.push(i * 64 + bits.trailing_zeros() as usize);
                bits &= bits - 1;
            }
        }
    }

    /// Whether this page was marked since the last time that this was asked for it. It is not marked any more.
    #[cfg(test)]
    pub(crate) fn take(&mut self, page: usize) -> bool {
        let Some(word) = self.0.get_mut(page / 64) else { return false };
        let bit = 1 << (page % 64);
        let marked = *word & bit != 0;
        *word &= !bit;
        marked
    }
}

/// A set of pages of RDRAM, one bit for each. Adding to it and listing it need no sorting, and it is never made larger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageSet(Vec<u64>);

impl PageSet {
    /// No pages, for `size` bytes of RDRAM.
    pub(crate) fn new(size: u32) -> PageSet {
        PageSet(vec![0; ((size / PAGE) as usize).div_ceil(64)])
    }

    pub(crate) fn clear(&mut self) {
        self.0.fill(0);
    }

    /// Marks every page of `size` bytes of RDRAM as present.
    pub(crate) fn fill_all(&mut self, size: u32) {
        let count = (size / PAGE) as usize;
        if count > 0 {
            self.add_pages(0, count - 1);
        }
    }

    /// Removes all pages overlapping `ranges` from `self` and returns the removed pages as
    /// coalesced whole-page byte ranges in ascending order.
    pub(crate) fn take_overlapping(&mut self, ranges: &[Range<u32>], size: u32) -> Vec<Range<u32>> {
        let mut taken: Option<Vec<u64>> = None;
        for range in ranges {
            for part in crate::batch::wrapped(range, size) {
                let (first, last) =
                    ((part.start / PAGE) as usize, ((part.end - 1) / PAGE) as usize);
                for word in first / 64..=last / 64 {
                    let low = if word == first / 64 { first % 64 } else { 0 };
                    let high = if word == last / 64 { last % 64 } else { 63 };
                    let mask = (u64::MAX >> (63 - high)) & (u64::MAX << low);
                    if let Some(bits) = self.0.get_mut(word) {
                        let hit = *bits & mask;
                        if hit != 0 {
                            *bits &= !hit;
                            taken.get_or_insert_with(|| vec![0u64; self.0.len()])[word] |= hit;
                        }
                    }
                }
            }
        }
        let Some(taken) = taken else { return Vec::new() };
        let taken = PageSet(taken);
        let mut out = Vec::new();
        taken.ranges(&taken, &mut out);
        out
    }

    /// Adds the pages from `first` up to and with `last`.
    fn add_pages(&mut self, first: usize, last: usize) {
        for word in first / 64..=last / 64 {
            let low = if word == first / 64 { first % 64 } else { 0 };
            let high = if word == last / 64 { last % 64 } else { 63 };
            if let Some(bits) = self.0.get_mut(word) {
                *bits |= (u64::MAX >> (63 - high)) & (u64::MAX << low);
            }
        }
    }

    /// Adds the pages of a range of bytes. It can go past the end of RDRAM (`size`, a power of two), and then goes on at its start.
    pub(crate) fn add(&mut self, range: &Range<u32>, size: u32) {
        for part in crate::batch::wrapped(range, size) {
            self.add_pages((part.start / PAGE) as usize, ((part.end - 1) / PAGE) as usize);
        }
    }

    /// Adds all pages of another set of the same size.
    pub(crate) fn add_all(&mut self, other: &PageSet) {
        for (bits, more) in self.0.iter_mut().zip(&other.0) {
            *bits |= more;
        }
    }

    /// The pages of this set and of `also`, as ranges of bytes in order, in `out`, which keeps its room.
    pub(crate) fn ranges(&self, also: &PageSet, out: &mut Vec<Range<u32>>) {
        out.clear();
        let mut start = None;
        for (i, (a, b)) in self.0.iter().zip(&also.0).enumerate() {
            let bits = a | b;
            if bits == 0 && start.is_none() || bits == u64::MAX && start.is_some() {
                continue;
            }
            // From one change between set and clear bits to the next.
            let mut bit = 0;
            while bit < 64 {
                let rest = if start.is_none() { bits } else { !bits } >> bit;
                if rest == 0 {
                    break;
                }
                bit += rest.trailing_zeros();
                let page = (i * 64) as u32 + bit;
                match start {
                    None => start = Some(page),
                    Some(first) => {
                        out.push(first * PAGE..page * PAGE);
                        start = None;
                    }
                }
            }
        }
        if let Some(first) = start {
            out.push(first * PAGE..(self.0.len() * 64) as u32 * PAGE);
        }
    }

    /// The numbers of its pages, in order, in `out`, which keeps its room.
    pub(crate) fn pages(&self, out: &mut Vec<usize>) {
        out.clear();
        for (i, bits) in self.0.iter().enumerate() {
            let mut bits = *bits;
            while bits != 0 {
                out.push(i * 64 + bits.trailing_zeros() as usize);
                bits &= bits - 1;
            }
        }
    }
}

/// RDRAM and its ninth bits, as ordinary memory of this process. [`crate::Rdp::new`] makes it, and only that [`crate::Rdp`] takes it.
#[derive(Debug)]
pub struct Rdram {
    pub(crate) bytes: Vec<u8>,
    pub(crate) ninth: Vec<u8>,
    /// Changed by the console, and not copied to the GPU since.
    pub(crate) changed: Pages,
    pub(crate) changed_ninth: Pages,
    /// The [`crate::Rdp`] that it belongs to.
    pub(crate) owner: Arc<()>,
}

impl Rdram {
    /// Zeros, with ninth bits that are all 1 (one for each byte). **That is paraLLEl-RDP's choice for power-on,** and not a fact about the console.
    pub(crate) fn new(size: u32, owner: Arc<()>) -> Rdram {
        let (size, pages) = (size as usize, (size / PAGE) as usize);
        Rdram {
            bytes: vec![0; size],
            ninth: vec![0xFF; size / 8],
            changed: Pages::new(pages, true),
            changed_ninth: Pages::new(pages, true),
            owner,
        }
    }
}

impl Rdram {
    /// Marks everything as changed.
    pub(crate) fn change_all(&mut self) {
        let pages = self.bytes.len() / PAGE as usize;
        self.changed = Pages::new(pages, true);
        self.changed_ninth = Pages::new(pages, true);
    }
}

/// `range` inside of `length`, or nothing.
#[inline]
fn inside(range: Range<u32>, length: usize) -> Range<usize> {
    let end = (range.end as usize).min(length);
    (range.start as usize).min(end)..end
}

impl Memory for Rdram {
    #[inline]
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[inline]
    fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        let range = inside(range, self.bytes.len());
        if !range.is_empty() {
            self.changed.mark(range.start / PAGE as usize, (range.end - 1) / PAGE as usize);
        }
        &mut self.bytes[range]
    }

    #[inline]
    fn ninth(&self) -> &[u8] {
        &self.ninth
    }

    #[inline]
    fn write_ninth(&mut self, range: Range<u32>) -> &mut [u8] {
        let range = inside(range, self.ninth.len());
        if !range.is_empty() {
            let page = PAGE as usize / 8;
            self.changed_ninth.mark(range.start / page, (range.end - 1) / page);
        }
        &mut self.ninth[range]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: u32 = 0x40_0000;

    /// Memory with nothing marked.
    fn clean() -> Rdram {
        let mut memory = Rdram::new(SIZE, Arc::new(()));
        for page in 0..(SIZE / PAGE) as usize {
            assert!(
                memory.changed.take(page) && memory.changed_ninth.take(page),
                "new memory is copied as a whole"
            );
        }
        memory
    }

    fn marked(pages: &mut Pages) -> Vec<usize> {
        (0..(SIZE / PAGE) as usize).filter(|page| pages.take(*page)).collect()
    }

    #[test]
    fn ninth_bits_go_to_the_gpu_s_form_and_back_without_loss() {
        for byte in 0..=255 {
            let pairs = unpack_ninth(byte);
            assert!(pairs.iter().all(|pair| *pair < 4));
            assert_eq!(pack_ninth(pairs), byte);
        }
    }

    #[test]
    fn four_pairs_at_once_are_packed_as_one_after_another() {
        let pair = |v: u8| if HIGH_BIT_IS_FIRST { v & 3 } else { (v & 1) << 1 | v >> 1 & 1 };
        for byte in 0..=255u8 {
            assert_eq!(unpack_ninth(byte), [6, 4, 2, 0].map(|shift| pair(byte >> shift)));
            for at in 0..4 {
                for others in [0, 0x55, 0xAA, 0xFF] {
                    let mut pairs = [others; 4];
                    pairs[at] = byte;
                    let plain = pairs.iter().fold(0, |byte, v| byte << 2 | pair(*v));
                    assert_eq!(pack_ninth(pairs), plain, "{pairs:x?}");
                }
            }
        }
    }

    #[test]
    fn a_write_marks_each_page_that_it_touches_and_no_other() {
        let mut memory = clean();
        for (range, pages) in [
            (0..1, vec![0]),
            (1023..1025, vec![0, 1]),
            (1024..2048, vec![1]),
            (PAGE * 62 + 5..PAGE * 66, vec![62, 63, 64, 65]),
            (SIZE - 1..SIZE, vec![4095]),
            (SIZE - 1..u32::MAX, vec![4095]),
        ] {
            memory.write(range.clone()).fill(1);
            assert_eq!(marked(&mut memory.changed), pages, "{range:?}");
            assert_eq!(marked(&mut memory.changed_ninth), [], "the ninth bits are left alone");
        }
    }

    #[test]
    fn a_write_of_ninth_bits_marks_the_pages_whose_bytes_they_belong_to() {
        let mut memory = clean();
        for (range, pages) in
            [(0..1, vec![0]), (127..129, vec![0, 1]), (SIZE / 8 - 1..SIZE, vec![4095])]
        {
            memory.write_ninth(range.clone()).fill(0);
            assert_eq!(marked(&mut memory.changed_ninth), pages, "{range:?}");
            assert_eq!(marked(&mut memory.changed), [], "the bytes are left alone");
        }
    }

    #[test]
    fn a_set_of_pages_lists_the_same_pages_and_ranges_as_sorting_them() {
        let mut seed = 3u64;
        let mut next = |end: u32| {
            seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
            ((seed >> 33) % u64::from(end)) as u32
        };
        for size in [0x40_0000, 0x80_0000] {
            for _ in 0..2000 {
                let mut lists = [Vec::new(), Vec::new()];
                for list in &mut lists {
                    for _ in 0..next(6) {
                        // Near the start and the end, past the end, and as long as all of RDRAM or longer.
                        let start = [0, size - next(4000), next(size), 0xFF_FFFF - next(3000)]
                            [next(4) as usize];
                        let length =
                            [next(3000), next(0x10_0000), size + next(10), 0][next(4) as usize];
                        list.push(start..start + length);
                    }
                }
                let mut sets = [PageSet::new(size), PageSet::new(size)];
                for (set, list) in sets.iter_mut().zip(&lists) {
                    for range in list {
                        set.add(range, size);
                    }
                }
                let all: Vec<Range<u32>> = lists.concat();
                let expected = crate::renderer::pages(&all, size);
                let (mut ranges, mut pages) = (Vec::new(), Vec::new());
                sets[0].ranges(&sets[1], &mut ranges);
                assert_eq!(ranges, crate::renderer::ranges(&expected), "{all:x?}");
                let [mut first, second] = sets;
                first.add_all(&second);
                first.pages(&mut pages);
                assert_eq!(pages, expected, "{all:x?}");
            }
        }
    }

    #[test]
    fn taking_the_changed_pages_of_a_set_takes_those_and_leaves_the_rest_marked() {
        let mut memory = clean();
        for page in [0, 5, 63, 64, 200, 4095] {
            memory.write(page * PAGE..page * PAGE + 1).fill(1);
        }
        let mut set = PageSet::new(SIZE);
        set.add(&(5 * PAGE..65 * PAGE), SIZE);
        set.add(&(SIZE - 1..SIZE), SIZE);
        let mut taken = vec![7];
        memory.changed.take_all(&set, &mut taken);
        assert_eq!(taken, [7, 5, 63, 64, 4095]);
        assert_eq!(marked(&mut memory.changed), [0, 200]);
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)]
    fn a_range_past_the_end_is_cut_short_or_empty_and_never_panics() {
        let mut memory = clean();
        assert_eq!(memory.write(SIZE - 3..SIZE + 9).len(), 3);
        assert_eq!(memory.write_ninth(SIZE / 8 - 2..u32::MAX).len(), 2);
        marked(&mut memory.changed);
        marked(&mut memory.changed_ninth);
        for range in [SIZE..SIZE + 1, u32::MAX..u32::MAX, 5..5, 9..4, u32::MAX..0, 0..0] {
            assert_eq!(memory.write(range.clone()).len(), 0, "{range:?}");
            assert_eq!(memory.write_ninth(range).len(), 0);
        }
        assert_eq!(marked(&mut memory.changed), [], "an empty range changes nothing");
        assert_eq!(marked(&mut memory.changed_ninth), []);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn take_overlapping_clears_and_coalesces_dirty_pages_including_wraps() {
        let mut set = PageSet::new(SIZE);
        set.fill_all(SIZE);
        // Taking a wrapped range clears both tail and head pages, and leaves middle pages dirty.
        let taken = set.take_overlapping(&[SIZE - 100..SIZE + 500], SIZE);
        assert_eq!(taken, [0..PAGE, SIZE - PAGE..SIZE]);
        // Repeating the same query finds nothing dirty now.
        assert_eq!(set.take_overlapping(&[SIZE - 100..SIZE + 500], SIZE), []);
        // Adjacent middle pages are still dirty and coalesce cleanly.
        let mid = set.take_overlapping(&[PAGE + 10..PAGE * 3 + 5], SIZE);
        assert_eq!(mid, [PAGE..PAGE * 4]);
        // Re-adding one page makes only that page appear again.
        set.add(&(PAGE * 2 + 17..PAGE * 2 + 18), SIZE);
        assert_eq!(set.take_overlapping(&[PAGE..PAGE * 4], SIZE), [PAGE * 2..PAGE * 3]);
    }
}
