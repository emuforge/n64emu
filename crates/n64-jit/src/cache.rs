//! **Units kept by their contents,** and where each key enters one.
//!
//! A unit is made from a [`Source`]: the words of guest code that it runs, where they are, and the mode they run in. It is found again by
//! the same source, compared word by word: the RSP's microcode by IMEM's words, the processor's code by the instruction cache's words. So
//! a unit is never used for other code, and code that comes back (the same microcode loaded again, a line filled again with the same
//! words) uses the unit that was made before.

use std::collections::HashMap;

use crate::engine::Unit;

/// What a unit is made from. Two sources are the same unit only if all of their fields are equal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
    /// Which memory it is in, as the front end numbers them (for the processor, say, physical memory or a TLB-mapped page).
    pub space: u8,
    /// Where its first word is, in that memory.
    pub address: u64,
    /// The mode that its code is made for (for the processor: kernel or user, 64-bit addresses, FR...; for the RSP: none). The front end's
    /// bits.
    pub mode: u32,
    /// **Its words, compared word by word** whenever it is looked up.
    pub words: Box<[u32]>,
}

impl Source {
    /// A hash of the words, which only chooses the bucket. It is FNV-1a: fixed, so that the buckets do not depend on the run.
    #[must_use]
    pub fn bucket(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64
            ^ u64::from(self.space)
            ^ self.address.rotate_left(17)
            ^ u64::from(self.mode) << 40;
        for &word in &self.words {
            hash = (hash ^ u64::from(word)).wrapping_mul(0x0100_0000_01b3);
        }
        hash
    }
}

/// A unit's number in a [`CodeCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UnitId(pub u32);

/// The units of one game (one [`Jit`](crate::Jit)), by their sources. A unit is never removed: the heap is not given back.
#[derive(Debug, Default)]
pub struct CodeCache {
    pub(crate) units: Vec<(Source, Unit, Vec<u64>)>,
    #[allow(dead_code, reason = "part-jit fills it")]
    pub(crate) by_bucket: HashMap<u64, Vec<UnitId>>,
}

impl CodeCache {
    /// The unit made from this source, if there is one: **found by the bucket and then compared word by word.**
    #[must_use]
    pub fn find(&self, source: &Source) -> Option<UnitId> {
        let _ = source;
        unimplemented!("part-jit: look in the bucket, compare each source in full")
    }

    /// Adds a unit, with the key of each of its entries in order (entry `n` is `keys[n]`).
    pub fn add(&mut self, source: Source, unit: Unit, keys: Vec<u64>) -> UnitId {
        let _ = (source, unit, keys);
        unimplemented!("part-jit")
    }

    /// A unit, its source and its entries' keys.
    #[must_use]
    pub fn get(&self, id: UnitId) -> Option<(&Source, Unit, &[u64])> {
        self.units.get(id.0 as usize).map(|(source, unit, keys)| (source, *unit, keys.as_slice()))
    }

    /// How many units there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.units.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }
}

/// **Where each key enters a unit,** for the dispatcher: a key is where a run is ([`FrontEnd::key`](crate::FrontEnd::key)), such as an
/// address with the mode's bits. It says which unit was last found good for it; the front end's own check at the entry (its words are
/// still those of the source) decides whether it still is, and a unit that finds them changed leaves with [`Stop::Changed`](crate::Stop::Changed).
///
/// It should be found in a few nanoseconds: a small table by the key's low bits in front of a map, as the processor's prototype had.
#[derive(Debug, Default)]
pub struct Directory {
    pub(crate) map: HashMap<u64, (UnitId, u32)>,
}

impl Directory {
    /// The unit and entry for this key.
    #[must_use]
    pub fn find(&self, key: u64) -> Option<(UnitId, u32)> {
        let _ = key;
        unimplemented!("part-jit: a direct-mapped table in front of the map")
    }

    /// The key enters this unit at this entry from now on.
    pub fn set(&mut self, key: u64, unit: UnitId, entry: u32) {
        let _ = (key, unit, entry);
        unimplemented!("part-jit")
    }

    /// The key enters no unit (its words changed).
    pub fn remove(&mut self, key: u64) {
        let _ = key;
        unimplemented!("part-jit")
    }

    /// Forgets every key, as after a state was loaded.
    pub fn clear(&mut self) {
        self.map.clear();
    }
}
