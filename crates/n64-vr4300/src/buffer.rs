//! The write buffer (4.9), and when the SysAD bus is free. Stores that go around the caches and lines that leave the data cache wait here,
//! while the pipeline goes on.

use forge_state::state_enum;

use crate::timing;

/// What a write is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// 8 bits.
    #[default]
    Byte,
    /// 16 bits.
    Half,
    /// 32 bits.
    Word,
    /// 64 bits.
    Double,
    /// Some of 8 bytes.
    Part,
    /// A line of 4 words.
    Line,
}

state_enum!(Kind { Byte, Half, Word, Double, Part, Line });

/// A write that waits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Write {
    /// When it could be on the bus at the earliest.
    pub ready: u64,
    /// The value, or a line's first 8 bytes and then the others.
    pub data: [u64; 2],
    /// The physical address.
    pub address: u32,
    /// What it is.
    pub kind: Kind,
    /// For [`Kind::Part`], which bytes are written.
    pub mask: u8,
}

impl Write {
    /// A line of 4 words.
    #[must_use]
    pub const fn line(ready: u64, address: u32, words: [u32; 4]) -> Self {
        let [a, b, c, d] = words;
        let data = [(a as u64) << 32 | b as u64, (c as u64) << 32 | d as u64];
        Self { ready, data, address, kind: Kind::Line, mask: 0 }
    }

    /// How many doublewords of the buffer it needs.
    #[must_use]
    pub const fn doublewords(&self) -> u8 {
        if matches!(self.kind, Kind::Line) { timing::BUFFERED_LINE } else { 1 }
    }
}

/// The buffer and the bus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    /// The writes, the oldest first. Only the first `count` are there, and the others are all zero.
    pub writes: [Write; timing::BUFFER as usize],
    /// How many there are.
    pub count: u8,
    /// How many doublewords the write that is on the bus now still needs, until `free_at`. 0 after a read.
    pub leaving: u8,
    /// When the bus is free.
    pub free_at: u64,
}

impl Buffer {
    /// When the oldest write is on the bus: later than all times if there is none.
    #[inline]
    #[must_use]
    pub const fn due(&self) -> u64 {
        if self.count == 0 {
            return u64::MAX;
        }
        let ready = self.writes[0].ready;
        if ready > self.free_at { ready } else { self.free_at }
    }

    /// How many doublewords wait.
    fn waiting(&self) -> u8 {
        self.writes.iter().take(usize::from(self.count)).map(Write::doublewords).sum()
    }

    /// Whether there is room for this many doublewords at this time.
    #[must_use]
    pub fn has_room(&self, doublewords: u8, now: u64) -> bool {
        let leaving = if now < self.free_at { self.leaving } else { 0 };
        self.waiting() + leaving + doublewords <= timing::BUFFER
    }

    /// Whether it has more than it can have.
    #[must_use]
    pub fn is_too_full(&self) -> bool {
        self.waiting() > timing::BUFFER
    }

    /// Adds a write. Nothing happens if all places are taken, which [`Buffer::has_room`] tells.
    pub fn push(&mut self, write: Write) {
        if let Some(place) = self.writes.get_mut(usize::from(self.count)) {
            *place = write;
            self.count += 1;
        }
    }

    /// Takes the oldest write out.
    pub fn pop(&mut self) -> Write {
        let first = self.writes[0];
        self.writes.rotate_left(1);
        self.writes[self.writes.len() - 1] = Write::default();
        self.count = self.count.saturating_sub(1);
        first
    }
}
