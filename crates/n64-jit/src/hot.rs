//! **The code that was hot in a game,** kept on the player's machine and compiled at the next start (the owner, 2026-12-02: a load of
//! about ten seconds is fine, only the speed while playing counts). The app reads and writes the bytes; this crate has no files.
//!
//! It holds sources and their entries, never machine code: what is compiled from it is made again by this build, so a list from another
//! build or machine is only less useful, never wrong. A list that cannot be read is ignored.

use crate::cache::Source;

/// The sources of the units that ran, and the keys of the entries that were used in each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotList {
    /// What kind of front end it is for (`b"VR43"`, `b"RSP "`), so that one list is never given to the other.
    pub front_end: [u8; 4],
    /// Each unit's source and the keys of its entries.
    pub units: Vec<(Source, Vec<u64>)>,
}

impl HotList {
    /// The version of [`HotList::to_bytes`]'s layout.
    pub const VERSION: u32 = 1;
    /// What its bytes begin with.
    pub const MAGIC: [u8; 8] = *b"n64jhot\0";

    /// **Its bytes, with a magic number, the version, and the front end's name first.** All numbers are little-endian:
    ///
    /// | Bytes | What |
    /// |---|---|
    /// | 8 | [`HotList::MAGIC`] |
    /// | 4 | [`HotList::VERSION`] |
    /// | 4 | [`HotList::front_end`] |
    /// | 4 | how many units there are, and then for each: |
    /// | 1 | [`Source::space`] |
    /// | 4 | [`Source::mode`] |
    /// | 8 | [`Source::address`] |
    /// | 4 | how many words, and 4 for each |
    /// | 4 | how many keys, and 8 for each |
    ///
    /// A list of more than `u32::MAX` units, or a unit of more words or keys, cannot be written: what is past that is left out.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(Self::MAGIC);
        bytes.extend(Self::VERSION.to_le_bytes());
        bytes.extend(self.front_end);
        let count = |length: usize| u32::try_from(length).unwrap_or(u32::MAX);
        let units = count(self.units.len());
        bytes.extend(units.to_le_bytes());
        for (source, keys) in self.units.iter().take(units as usize) {
            bytes.push(source.space);
            bytes.extend(source.mode.to_le_bytes());
            bytes.extend(source.address.to_le_bytes());
            let words = count(source.words.len());
            bytes.extend(words.to_le_bytes());
            source
                .words
                .iter()
                .take(words as usize)
                .for_each(|word| bytes.extend(word.to_le_bytes()));
            let keys_count = count(keys.len());
            bytes.extend(keys_count.to_le_bytes());
            keys.iter().take(keys_count as usize).for_each(|key| bytes.extend(key.to_le_bytes()));
        }
        bytes
    }

    /// **The list in these bytes.** `None` when they are not one of this version, or not whole, or have more after the list: then nothing
    /// is compiled ahead. **It never panics,** and allocates no more than the bytes can fill, whatever counts they have.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let mut read = Reader(bytes);
        if read.take(8)? != Self::MAGIC || read.u32()? != Self::VERSION {
            return None;
        }
        let front_end = read.array::<4>()?;
        let units = read.u32()?;
        let mut list = Self { front_end, units: Vec::new() };
        for _ in 0..units {
            let space = read.u8()?;
            let mode = read.u32()?;
            let address = read.u64()?;
            let words = read
                .counted(4)?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_le_bytes(*word))
                .collect();
            let keys = read
                .counted(8)?
                .as_chunks::<8>()
                .0
                .iter()
                .map(|key| u64::from_le_bytes(*key))
                .collect();
            list.units.push((Source { space, address, mode, words }, keys));
        }
        read.0.is_empty().then_some(list)
    }
}

impl HotList {
    /// What the bytes of several lists begin with ([`HotList::join`]).
    pub const MAGIC_OF_LISTS: [u8; 8] = *b"n64jhots";

    /// **The bytes of several lists in one,** one for each front end, for one file per game: [`HotList::MAGIC_OF_LISTS`], the
    /// [`HotList::VERSION`] (4 bytes), how many lists (4), and for each its length (4) and its [`HotList::to_bytes`]. Little-endian.
    #[must_use]
    pub fn join(lists: &[Self]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(Self::MAGIC_OF_LISTS);
        bytes.extend(Self::VERSION.to_le_bytes());
        let count = u32::try_from(lists.len()).unwrap_or(u32::MAX);
        bytes.extend(count.to_le_bytes());
        for list in lists.iter().take(count as usize) {
            let list = list.to_bytes();
            bytes.extend(u32::try_from(list.len()).unwrap_or(u32::MAX).to_le_bytes());
            bytes.extend(list);
        }
        bytes
    }

    /// **The lists in bytes of [`HotList::join`].** `None` when they are not of this version, or not whole, or have more after the
    /// lists. A list in them that cannot be read is left out, and the others are kept. It never panics.
    #[must_use]
    pub fn split(bytes: &[u8]) -> Option<Vec<Self>> {
        let mut read = Reader(bytes);
        if read.take(8)? != Self::MAGIC_OF_LISTS || read.u32()? != Self::VERSION {
            return None;
        }
        let mut lists = Vec::new();
        for _ in 0..read.u32()? {
            let list = read.counted(1)?;
            lists.extend(Self::from_bytes(list));
        }
        read.0.is_empty().then_some(lists)
    }
}

/// Reads numbers from the front of bytes, and gives `None` where they end.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    /// A count, and as many things of `size` bytes: only when the bytes have all of them.
    fn counted(&mut self, size: usize) -> Option<&'a [u8]> {
        let count = usize::try_from(self.u32()?).ok()?;
        self.take(count.checked_mul(size)?)
    }
}
