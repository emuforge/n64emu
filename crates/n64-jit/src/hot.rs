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

    /// Its bytes, with a magic number, the version, and the front end's name first.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        unimplemented!("part-jit: a small fixed layout, little-endian, with a version")
    }

    /// The list in these bytes. `None` when they are not one of this version, or not whole: then nothing is compiled ahead.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let _ = bytes;
        unimplemented!("part-jit: never panic on any bytes")
    }
}
