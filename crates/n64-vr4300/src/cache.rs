//! The two caches with their contents, tags and states (chapter 11). Both are found by the virtual address and checked
//! with the physical one, so the same memory can be in two lines of one, and neither sees what the other or memory has.

use crate::Size;

/// A line is valid. It is in the tag, whose other bits are the physical address from bit 12 on.
pub const VALID: u32 = 1;
/// A data line was written to, and is not in memory.
pub const DIRTY: u32 = 2;
/// The part of a tag that is an address.
const ADDRESS: u32 = !0xFFF;

/// The instruction cache: 512 lines of 8 words (11.2.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionCache {
    /// Its words, line by line.
    pub words: [u32; 4096],
    /// For each line, its physical address from bit 12 on, and [`VALID`].
    pub tags: [u32; 512],
}

/// The data cache: 512 lines of 4 words (11.2.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataCache {
    /// Its words, line by line. The first byte of a word is in its highest bits.
    pub words: [u32; 2048],
    /// For each line, its physical address from bit 12 on, [`VALID`] and [`DIRTY`].
    pub tags: [u32; 512],
}

impl InstructionCache {
    /// Nothing in it.
    pub const EMPTY: Self = Self { words: [0; 4096], tags: [0; 512] };

    /// The line for a virtual address (11.2.3).
    #[inline]
    #[must_use]
    pub const fn line(address: u64) -> usize {
        (address >> 5 & 511) as usize
    }

    /// The word at a virtual address, whatever its line has.
    #[inline]
    #[must_use]
    pub const fn word(&self, address: u64) -> u32 {
        self.words[(address >> 2 & 4095) as usize]
    }

    /// Whether the line has this physical address.
    #[inline]
    #[must_use]
    pub const fn has(&self, line: usize, physical: u32) -> bool {
        self.tags[line & 511] == physical & ADDRESS | VALID
    }

    /// The line's words.
    #[must_use]
    pub fn line_mut(&mut self, line: usize) -> &mut [u32; 8] {
        &mut self.words.as_chunks_mut().0[line & 511]
    }

    /// The physical address that the line is from, by its tag.
    #[must_use]
    pub const fn physical(&self, line: usize) -> u32 {
        self.tags[line & 511] & ADDRESS | (line as u32) << 5 & !ADDRESS
    }
}

impl DataCache {
    /// Nothing in it.
    pub const EMPTY: Self = Self { words: [0; 2048], tags: [0; 512] };

    /// The line for a virtual address (11.2.3).
    #[inline]
    #[must_use]
    pub const fn line(address: u64) -> usize {
        (address >> 4 & 511) as usize
    }

    /// Whether the line has this physical address.
    #[inline]
    #[must_use]
    pub const fn has(&self, line: usize, physical: u32) -> bool {
        self.tags[line & 511] & !DIRTY == physical & ADDRESS | VALID
    }

    /// Whether the line has something that is not in memory.
    #[must_use]
    pub const fn is_dirty(&self, line: usize) -> bool {
        self.tags[line & 511] & (VALID | DIRTY) == VALID | DIRTY
    }

    /// The line's words.
    #[must_use]
    pub fn line_mut(&mut self, line: usize) -> &mut [u32; 4] {
        &mut self.words.as_chunks_mut().0[line & 511]
    }

    /// The physical address that the line is from, by its tag (16.6, CACHE).
    #[must_use]
    pub const fn physical(&self, line: usize) -> u32 {
        self.tags[line & 511] & ADDRESS | (line as u32) << 4 & !ADDRESS
    }

    /// What is at a virtual address, whatever its line has. The address is a multiple of the size.
    #[inline(always)]
    #[must_use]
    pub const fn read(&self, address: u64, size: Size) -> u64 {
        let word = self.words[(address >> 2 & 2047) as usize];
        match size {
            Size::Byte => (word >> (24 - 8 * (address & 3)) & 0xFF) as u64,
            Size::Half => (word >> (16 - 8 * (address & 2)) & 0xFFFF) as u64,
            Size::Word => word as u64,
            Size::Double => {
                let next = self.words[(address >> 2 & 2046 | 1) as usize];
                (word as u64) << 32 | next as u64
            }
        }
    }

    /// Writes the low bits of `value` at a virtual address. Its line becomes dirty.
    #[inline(always)]
    pub const fn write(&mut self, address: u64, size: Size, value: u64) {
        self.tags[Self::line(address)] |= DIRTY;
        let at = (address >> 2 & 2047) as usize;
        match size {
            Size::Byte => {
                let by = 24 - 8 * (address & 3) as u32;
                self.words[at] = self.words[at] & !(0xFF << by) | (value as u32 & 0xFF) << by;
            }
            Size::Half => {
                let by = 16 - 8 * (address & 2) as u32;
                self.words[at] = self.words[at] & !(0xFFFF << by) | (value as u32 & 0xFFFF) << by;
            }
            Size::Word => self.words[at] = value as u32,
            Size::Double => {
                self.words[at & !1] = (value >> 32) as u32;
                self.words[at | 1] = value as u32;
            }
        }
    }

    /// Writes those of the 8 bytes around a virtual address whose bits are set in `mask`. Bit 7 is for the first
    /// one. Its line becomes dirty.
    pub const fn write_part(&mut self, address: u64, value: u64, mask: u8) {
        let mut written = 0u64;
        let mut byte = 0;
        while byte < 8 {
            if mask >> byte & 1 != 0 {
                written |= 0xFF << (8 * byte);
            }
            byte += 1;
        }
        let old = self.read(address & !7, Size::Double);
        self.write(address & !7, Size::Double, old & !written | value & written);
    }

    /// The four words of a line, by line number.
    #[inline]
    #[must_use]
    pub fn line_words(&self, line: usize) -> [u32; 4] {
        let at = line * 4;
        [self.words[at], self.words[at + 1], self.words[at + 2], self.words[at + 3]]
    }
}
