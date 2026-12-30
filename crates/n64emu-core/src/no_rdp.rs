//! **The memory without an RDP.** Commands take their emulated time and draw nothing, and there is no picture. It needs no GPU.
//!
//! The trials that find a cartridge's security chip use it ([`crate::trial`]), and so do the core's own tests that are not about
//! the RDP. **A game that looks at what the RDP would have drawn sees something else,** so
//! [`NoRdp::drew`] says when that could be.

use std::ops::Range;

use forge_state::{StateIo, Stateful};

use crate::{
    Picture,
    parts::{Kept, Rdp},
};

/// The memory's bytes, and a ninth bit for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoRdp {
    bytes: Vec<u8>,
    /// Four bits for each word.
    ninth: Vec<u8>,
    drew: bool,
}

impl NoRdp {
    /// All ninth bits are 1, as in the real one's crate.
    pub(crate) fn new(size: u32) -> Self {
        let size = size as usize;
        Self { bytes: vec![0; size], ninth: vec![0xF; size / 4], drew: false }
    }

    /// A command came that could have changed the memory.
    pub(crate) fn drew(&self) -> bool {
        self.drew
    }
}

/// Its bytes are the console's to save.
struct Rest {
    ninth: Vec<u8>,
    drew: bool,
}

impl Stateful for Rest {
    fn state(&mut self, io: &mut StateIo) {
        let Self { ninth, drew } = self;
        io.section(*b"NRDP", 1, |io, _| {
            io.bytes(ninth);
            drew.state(io);
        });
    }
}

impl Kept for NoRdp {
    type Read = (Vec<u8>, bool);

    fn save(&mut self, io: &mut StateIo) {
        Rest { ninth: self.ninth.clone(), drew: self.drew }.state(io);
    }

    fn read_state(&self, io: &mut StateIo) -> Self::Read {
        match io.peek_section() {
            Some(tag) if tag == *b"RDP " || tag == *b"PRDP" => {
                io.skip_section();
                return (vec![0xF; self.ninth.len()], false);
            }
            Some(tag) if tag == *b"NR9B" => {
                io.skip_section();
                if io.peek_section() == Some(*b"PRDP") {
                    io.skip_section();
                }
                return (vec![0xF; self.ninth.len()], false);
            }
            _ => {}
        }
        let mut rest = Rest { ninth: vec![0; self.ninth.len()], drew: false };
        rest.state(io);
        (rest.ninth, rest.drew)
    }

    fn replace(&mut self, (ninth, drew): Self::Read) -> Result<(), String> {
        (self.ninth, self.drew) = (ninth, drew);
        Ok(())
    }
}

impl Rdp for NoRdp {
    /// From the command formats in Appendix A of US patent 6,331,856: a triangle has 4 words for its edges, 8 more with
    /// shade, 8 with texture and 2 with depth. A texture rectangle has 2. All others are taken for 1.
    fn length(first: u64) -> usize {
        let command = (first >> 56 & 0x3F) as usize;
        match command {
            0x08..=0x0F => 4 + (command >> 2 & 1) * 8 + (command >> 1 & 1) * 8 + (command & 1) * 2,
            0x24 | 0x25 => 2,
            _ => 1,
        }
    }

    fn bytes(&mut self) -> &[u8] {
        &self.bytes
    }

    fn write(&mut self, range: Range<u32>) -> &mut [u8] {
        self.bytes.get_mut(range.start as usize..range.end as usize).unwrap_or_default()
    }

    fn ninth(&mut self, address: u32) -> u8 {
        self.ninth.get(address as usize / 4).copied().unwrap_or(0)
    }

    fn set_ninth(&mut self, address: u32, bits: u8) {
        if let Some(ninth) = self.ninth.get_mut(address as usize / 4) {
            *ninth = bits;
        }
    }

    fn commands(&mut self, words: &[u64]) -> Result<(), String> {
        let mut at = 0;
        while let Some(&first) = words.get(at) {
            self.drew |= matches!(first >> 56 & 0x3F, 0x08..=0x0F | 0x24 | 0x25 | 0x36);
            at += Self::length(first);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn pending(&self) -> &[Range<u32>] {
        &[]
    }

    fn pending_writes(&self) -> &[Range<u32>] {
        &[]
    }

    fn picture(&mut self, _: &[u32; 14], _: u64, _: &mut Vec<u8>) -> Result<Picture, String> {
        Ok(Picture::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_draws_counts_and_not_the_words_after_it() {
        let mut rdp = NoRdp::new(64);
        // A full sync, and a load
        rdp.commands(&[0x29 << 56, 0x33 << 56]).unwrap();
        assert!(!rdp.drew());
        rdp.commands(&[0x36 << 56]).unwrap();
        assert!(rdp.drew());
        let lengths: Vec<usize> = (8..16).map(|id: u64| NoRdp::length(id << 56)).collect();
        assert_eq!(lengths, [4, 6, 12, 14, 12, 14, 20, 22]);
    }
}
