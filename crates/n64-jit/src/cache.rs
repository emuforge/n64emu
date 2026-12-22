//! **Units kept by their contents,** and where each key enters one.
//!
//! A unit is made from a [`Source`]: the words of guest code that it runs, where they are, and the mode they run in. It is found again by
//! the same source, compared word by word: the RSP's microcode by IMEM's words (and the processor's code would be by the instruction
//! cache's words). So a unit is never used for other code, and code that comes back (the same microcode loaded again, a line filled again
//! with the same words) uses the unit that was made before.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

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
///
/// **The same source can have more than one unit:** a unit grows by pieces. When a key is wanted that no unit of its source has an entry
/// for, a new piece is made with its entries ([`FrontEnd::entries_beside`](crate::FrontEnd::entries_beside)), beside the others, which
/// stay good for the keys that enter them. [`CodeCache::find`] gives the latest, and [`CodeCache::all`] all of them.
#[derive(Debug, Default)]
pub struct CodeCache {
    pub(crate) units: Vec<(Source, Unit, Vec<u64>)>,
    /// Each unit's code again, densely, for the dispatcher, which needs only that at each entry.
    pub(crate) codes: Vec<Unit>,
    pub(crate) by_bucket: HashMap<u64, Vec<UnitId>, BuildKeyHasher>,
    /// **For each unit, the earliest unit with an equal source** (itself if there is none). The pieces of one unit share a source, so
    /// [`CodeCache::all`] and [`CodeCache::find`] compare the words once for each different source of a bucket, and not once for each
    /// piece. Equal sources are equal to the same ones, so what is found is the same.
    same: Vec<u32>,
}

impl CodeCache {
    /// The unit made from this source, if there is one: **found by the bucket and then compared word by word.** The latest, if there are
    /// several.
    #[must_use]
    pub fn find(&self, source: &Source) -> Option<UnitId> {
        let ids = self.by_bucket.get(&source.bucket())?;
        let mut is_same = self.is_same(source);
        ids.iter().rev().copied().find(|&id| is_same(id))
    }

    /// Whether a unit's source is this one, compared word by word once for each earliest unit of an equal source ([`CodeCache::same`]).
    fn is_same<'a>(&'a self, source: &'a Source) -> impl FnMut(UnitId) -> bool + 'a {
        let mut compared: Option<(u32, bool)> = None;
        move |id| {
            let Some(&same) = self.same.get(id.0 as usize) else { return false };
            match compared {
                Some((earlier, equal)) if earlier == same => equal,
                _ => {
                    let equal = self.units.get(same as usize).is_some_and(|unit| unit.0 == *source);
                    compared = Some((same, equal));
                    equal
                }
            }
        }
    }

    /// **All units made from this source,** the earliest first: a unit can be made of pieces, each with entries of its own.
    pub fn all<'a>(&'a self, source: &'a Source) -> impl Iterator<Item = UnitId> + 'a {
        self.by_bucket.get(&source.bucket()).into_iter().flatten().copied().filter({
            let mut is_same = self.is_same(source);
            move |&id| is_same(id)
        })
    }

    /// Adds a unit, with the key of each of its entries in order (entry `n` is `keys[n]`).
    ///
    /// # Panics
    /// When there are already `u32::MAX` units, which a heap of any size that a host has cannot hold.
    pub fn add(&mut self, source: Source, unit: Unit, keys: Vec<u64>) -> UnitId {
        let id = UnitId(u32::try_from(self.units.len()).expect("too many units"));
        let same = self.all(&source).next().map_or(id.0, |earliest| self.same[earliest.0 as usize]);
        self.same.push(same);
        self.by_bucket.entry(source.bucket()).or_default().push(id);
        self.units.push((source, unit, keys));
        self.codes.push(unit);
        id
    }

    /// Gives a unit that was added as [`Unit::PENDING`] its code.
    pub(crate) fn finish(&mut self, id: UnitId, unit: Unit) {
        self.units[id.0 as usize].1 = unit;
        self.codes[id.0 as usize] = unit;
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

/// **A hasher for keys and buckets,** which are numbers already: one multiplication (Fibonacci hashing). It is fixed, so nothing depends
/// on the run, and much cheaper than the standard library's, which guards against chosen keys that cannot come from a game here.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// [`KeyHasher`] for a map.
pub(crate) type BuildKeyHasher = BuildHasherDefault<KeyHasher>;

/// How many places the direct table has: a power of two. Each has 16 bytes, so it is 64 KiB.
const DIRECT: usize = 1 << 12;
/// A place of the direct table that has no key.
const VACANT: u32 = u32::MAX;
/// **A key that enters no unit, for now:** the interpreter runs it. Its `entry` counts down the visits until the dispatcher looks again
/// whether its words can be found or compiled ([`Looked::Interpret`]).
const NONE: u32 = u32::MAX - 1;

/// One place of the direct table, or a value of the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct Place {
    key: u64,
    unit: u32,
    entry: u32,
}

const EMPTY: Place = Place { key: 0, unit: VACANT, entry: 0 };

/// What [`Directory::look`] found for a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Looked {
    /// It enters this unit at this entry.
    Unit(UnitId, u32),
    /// The interpreter runs it, and it is not time to look again.
    Interpret,
    /// Nothing is known of it, or it is time to look again: the dispatcher asks the front end for its source.
    Unknown,
}

/// **Where each key enters a unit,** for the dispatcher: a key is where a run is ([`FrontEnd::key`](crate::FrontEnd::key)), such as an
/// address with the mode's bits. It says which unit was last found good for it; the front end's own check at the entry (its words are
/// still those of the source) decides whether it still is, and a unit that finds them changed leaves with [`Stop::Changed`](crate::Stop::Changed).
///
/// **It is found in a few nanoseconds:** a direct-mapped table of 4096 places in front of a map. A key's place is chosen by one
/// multiplication of the key (Fibonacci hashing), which spreads both the processor's addresses, whose low two bits are always 0, and keys
/// with the mode in their high or low bits; the map has every key, and the table those that were found last. It also keeps the keys that
/// the interpreter runs, so that a key without a unit costs no more than one with a unit.
#[derive(Debug)]
pub struct Directory {
    table: Box<[Place; DIRECT]>,
    pub(crate) map: HashMap<u64, (UnitId, u32), BuildKeyHasher>,
}

impl Default for Directory {
    fn default() -> Self {
        Self {
            table: vec![EMPTY; DIRECT].into_boxed_slice().try_into().unwrap(),
            map: HashMap::default(),
        }
    }
}

impl Directory {
    /// The place of a key in the direct table.
    #[inline]
    fn place(key: u64) -> usize {
        (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - DIRECT.trailing_zeros())) as usize
    }

    /// The unit and entry for this key.
    #[must_use]
    pub fn find(&self, key: u64) -> Option<(UnitId, u32)> {
        let place = &self.table[Self::place(key)];
        let (unit, entry) = if place.key == key && place.unit != VACANT {
            (UnitId(place.unit), place.entry)
        } else {
            *self.map.get(&key)?
        };
        (unit.0 != NONE).then_some((unit, entry))
    }

    /// The number of the unit and the entry for this key, if the direct table has them: for going from one unit to the next, where anything
    /// else is [`Directory::look`]'s. It counts no visit.
    #[inline(always)]
    pub(crate) fn peek(&self, key: u64) -> Option<(u32, u32)> {
        let place = &self.table[Self::place(key)];
        (place.key == key && place.unit < NONE).then_some((place.unit, place.entry))
    }

    /// **What the dispatcher does at this key,** and the visit counted for a key that the interpreter runs. A key that was found in the map
    /// takes its place in the direct table.
    #[inline]
    pub(crate) fn look(&mut self, key: u64) -> Looked {
        let at = Self::place(key);
        let place = &mut self.table[at];
        if place.key != key || place.unit == VACANT {
            let Some(&(unit, entry)) = self.map.get(&key) else { return Looked::Unknown };
            *place = Place { key, unit: unit.0, entry };
        }
        if place.unit != NONE {
            return Looked::Unit(UnitId(place.unit), place.entry);
        }
        // The visits left are in the low bits, and how many there were since the last look, as a power of two, in the high ones
        let (left, shift) = (place.entry & 0x00FF_FFFF, place.entry >> 24);
        if left > 1 {
            place.entry -= 1;
            return Looked::Interpret;
        }
        let shift = (shift + 1).min(MOST_VISITS);
        place.entry = shift << 24 | 1 << shift;
        self.map.insert(key, (UnitId(NONE), place.entry));
        Looked::Unknown
    }

    /// The key enters this unit at this entry from now on.
    pub fn set(&mut self, key: u64, unit: UnitId, entry: u32) {
        self.put(key, unit.0, entry);
    }

    /// **The interpreter runs this key,** as it has no unit, and it is looked at again only after a number of visits that doubles each
    /// time, from 16 up to 4096: then its source is asked for again, in case its words can be found or compiled now.
    pub(crate) fn interpret(&mut self, key: u64) {
        let shift = match self.map.get(&key) {
            Some(&(UnitId(NONE), entry)) => entry >> 24,
            _ => FEWEST_VISITS,
        };
        self.put(key, NONE, shift << 24 | 1 << shift);
    }

    fn put(&mut self, key: u64, unit: u32, entry: u32) {
        self.map.insert(key, (UnitId(unit), entry));
        self.table[Self::place(key)] = Place { key, unit, entry };
    }

    /// The key enters no unit (its words changed).
    pub fn remove(&mut self, key: u64) {
        self.map.remove(&key);
        let place = &mut self.table[Self::place(key)];
        if place.key == key {
            *place = EMPTY;
        }
    }

    /// Forgets every key, as after a state was loaded.
    pub fn clear(&mut self) {
        self.map.clear();
        self.table.fill(EMPTY);
    }

    /// How many keys it has, with those that the interpreter runs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// The fewest visits of a key without a unit before it is looked at again, as a power of two: 16.
const FEWEST_VISITS: u32 = 4;
/// The most: 4096.
const MOST_VISITS: u32 = 12;

#[cfg(test)]
mod tests {
    use super::*;

    fn unit() -> Unit {
        Unit { code: std::ptr::null(), entries: 1, bytes: 0, engine: 0, made_for: (0, 0, 0) }
    }

    fn source(words: &[u32]) -> Source {
        Source { space: 0, address: 0x80, mode: 0, words: words.into() }
    }

    #[test]
    fn a_unit_is_found_by_its_words_and_by_no_others() {
        let mut cache = CodeCache::default();
        let one = cache.add(source(&[1, 2, 3]), unit(), vec![0x80]);
        let two = cache.add(source(&[1, 2, 4]), unit(), vec![0x80]);
        assert_eq!(cache.find(&source(&[1, 2, 3])), Some(one));
        assert_eq!(cache.find(&source(&[1, 2, 4])), Some(two));
        assert_eq!(cache.find(&source(&[1, 2])), None);
        assert_eq!(cache.find(&Source { mode: 1, ..source(&[1, 2, 3]) }), None);
        assert_eq!(cache.find(&Source { space: 1, ..source(&[1, 2, 3]) }), None);
    }

    #[test]
    fn sources_in_one_bucket_are_told_apart_by_their_words() {
        let mut cache = CodeCache::default();
        let ids: Vec<UnitId> =
            (0..10).map(|word| cache.add(source(&[word]), unit(), vec![])).collect();
        // Every bucket has every unit, as a hash that always collides would make it
        for bucket in cache.by_bucket.values_mut() {
            *bucket = ids.clone();
        }
        for (word, id) in (0..10).zip(ids) {
            assert_eq!(cache.find(&source(&[word])), Some(id));
        }
    }

    #[test]
    fn the_latest_unit_of_a_source_is_found() {
        let mut cache = CodeCache::default();
        cache.add(source(&[7]), unit(), vec![1]);
        let later = cache.add(source(&[7]), unit(), vec![1, 2]);
        assert_eq!(cache.find(&source(&[7])), Some(later));
    }

    #[test]
    fn the_directory_gives_what_was_set_for_keys_that_share_a_place_of_its_table() {
        let mut directory = Directory::default();
        let keys: Vec<u64> = (0..20_000u64).map(|n| n * 4 + 0x8000_0000).collect();
        for (n, &key) in keys.iter().enumerate() {
            directory.set(key, UnitId(n as u32), n as u32 % 7);
        }
        for _ in 0..2 {
            for (n, &key) in keys.iter().enumerate() {
                assert_eq!(directory.find(key), Some((UnitId(n as u32), n as u32 % 7)));
                assert_eq!(directory.look(key), Looked::Unit(UnitId(n as u32), n as u32 % 7));
            }
        }
        directory.remove(keys[5]);
        assert_eq!(directory.find(keys[5]), None);
        assert_eq!(directory.look(keys[5]), Looked::Unknown);
        directory.clear();
        assert!(keys.iter().all(|&key| directory.find(key).is_none() && directory.look(key) == Looked::Unknown));
    }

    #[test]
    fn a_key_that_the_interpreter_runs_is_looked_at_again_after_visits_that_double_up_to_4096() {
        let mut directory = Directory::default();
        directory.interpret(12);
        assert_eq!(directory.find(12), None);
        let mut gaps = Vec::new();
        let mut visits = 0;
        while gaps.len() < 12 {
            visits += 1;
            if directory.look(12) == Looked::Unknown {
                gaps.push(visits);
                visits = 0;
                directory.interpret(12);
            }
        }
        assert_eq!(gaps, [16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 4096, 4096, 4096]);
        // After a unit, it starts from 16 again
        directory.set(12, UnitId(0), 0);
        directory.remove(12);
        directory.interpret(12);
        assert!((0..15).all(|_| directory.look(12) == Looked::Interpret));
        assert_eq!(directory.look(12), Looked::Unknown);
    }
}
