//! **The RSP's front end on `n64-jit`** ([`Front`]), and what runs it in the RSP ([`RspJit`], the [`Recompiler`] that `n64-rsp` asks).
//!
//! # The design
//! - **One unit per microcode,** grown by pieces: its [`Source`] is the words of its family of IMEM's contents ([`Family`]), compared in
//!   full when IMEM may have changed ([`Rsp::code_epoch`]). A microcode that comes back finds its unit again.
//! - **Entered by key** ([`crate::key`]: the program counter and the whole pipeline). A unit has entries only where a run started or
//!   came back from the interpreter; **a key that it does not have gets a piece of its own** ([`FrontEnd::entries_beside`]), with only the
//!   code that the other pieces do not have.
//! - **It leaves only** at the limit, before a step that is the interpreter's (a call of the bus, or what halts: [`crate::plan`]), or for a
//!   jump to a place that it does not have. The interpreter runs the steps there, with the console, and then calls this again.
//!
//! # How it runs in the RSP
//! `n64-rsp` asks [`RspJit`] to run between the steps that call the console ([`Recompiler::run`]); it runs `n64-jit`'s dispatcher
//! ([`Jit::run`]) with this front end. **The front end runs on no console** (its host is `()`): where the next step would call it, its
//! [`OnHost::interpret`] runs nothing and [`OnHost::after_step`] ends the run, and `n64-rsp` runs that step (or block) with the console.
//! Units leave with the key of where the program goes on, which [`FrontEnd::place`] puts into the program counter and the pipeline.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use n64_jit::{
    CallFn, CallStats, Check, Counts, Emit, Error, FrontEnd, HotList, Jit, OnHost, REGIONS,
    RawRegion, RunEnd, Settings, Slots, Source, Stop,
};
use n64_rsp::recompile::Recompiler;
use n64_rsp::transfer::Memory;
use n64_rsp::{Bus, Calls, Rsp};

use crate::{build, calls, key, plan};

/// Plan cached between [`FrontEnd::entries_beside`] and the immediately following [`FrontEnd::build_beside`].
struct CachedPlan {
    source: Source,
    entries: Vec<u64>,
    known: Vec<u64>,
    plan: plan::Plan,
}

/// The front end: what `n64-jit` needs to know of the RSP.
pub struct Front {
    /// Units are made for lockstep: then all nodes are entries.
    lockstep: bool,
    /// The last step of [`FrontEnd::interpret`] could not run, as it calls the console, or the RSP is halted now.
    stuck: bool,
    /// The microcodes that were seen.
    families: Vec<Family>,
    /// Families indexed by the 64-bit hash of their IMEM snapshot.
    by_hash: HashMap<u64, Vec<usize>>,
    /// The family of IMEM while [`Rsp::code_epoch`] is this.
    current: Option<(u64, usize)>,
    /// Cached IMEM hash for [`Rsp::code_epoch`].
    epoch_hash: Option<(u64, u64)>,
    /// Families whose units may currently reside in `n64-jit`'s active directory.
    active: Vec<usize>,
    /// Dedicated family owning the currently selected per-family directory, if any.
    dir_family: Option<usize>,
    /// The key whose code is not the code that `dir_family` has there, set by `find_source`: the run stops before it, and goes on in the
    /// directory of a family that fits ([`Front::family_for`]).
    misfit: Option<u64>,
    /// Reusable lazily decoded instruction table for [`Rsp::code_epoch`].
    decoded: plan::Decoded,
    decoded_epoch: Option<u64>,
    /// Cached plan from [`FrontEnd::entries_beside`] for the following [`FrontEnd::build_beside`].
    last_plan: Option<CachedPlan>,
    /// For developers: calls of [`FrontEnd::source`] and [`FrontEnd::entries`], and the host's nanoseconds in them (the host's clock,
    /// only reported).
    time: [(u64, u64); 2],
}

/// **A microcode:** IMEM's contents that agree on every word that its units were made from ([`plan::Plan::read`]), each compared in
/// full. Its [`Source`] for `n64-jit` is the words that it was first seen with. Our own: games change words of IMEM that are no code
/// between tasks (Super Mario 64 (USA) changes one at 0xEC0 in each task, 2026-12-02), so all of IMEM would be a new unit for each task.
struct Family {
    imem: Box<Memory>,
    source: Source,
    /// The words that its units were made from, one bit for each. Never all zeros.
    read: [u64; 16],
    /// The same as a mask for the bits of IMEM, for [`Family::fits`].
    mask: Box<[u32; 1024]>,
    /// Number of tracked words in `read`.
    read_words: u32,
    /// **The keys that were asked about:** a key is compiled when it is asked about the second time (the dispatcher asks again after
    /// its first 16 visits), and then with all the others, so that keys that run once are left to the interpreter, and a unit is made
    /// again for many new keys at once.
    asked: HashSet<u64>,
    /// Keys for which this family returned a [`Source`] for compilation (at least two asks, lockstep, or loaded from a hot list).
    compiled: HashSet<u64>,
    /// **Places inside the nodes of its units,** after their first step: a run that starts there (as the run before it ended there) is
    /// left to the interpreter up to the next node, unless asked repeatedly (hot `JR`/`JALR` target), so cold interior keys never bloat units.
    inside: HashMap<u64, u8>,
    /// **The families that runs went on in, as this one did not have their code** ([`Front::family_for`]): where one of them fits, it is
    /// chosen before this one. The last one is first.
    better: Vec<usize>,
}

impl Family {
    /// Whether its units are for this IMEM: it has all words that they were made from.
    fn fits(&self, imem: &Memory) -> bool {
        const LINE: usize = 16;
        let lines = self.mask.as_chunks::<LINE>().0.iter();
        let words = self.imem.as_chunks::<{ 4 * LINE }>().0.iter();
        self.read_words > 0
            && lines.zip(words.zip(imem.as_chunks::<{ 4 * LINE }>().0)).all(|(mask, (a, b))| {
                let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
                (0..LINE).fold(0, |other, n| {
                    other | (u32::from_ne_bytes(a[n]) ^ u32::from_ne_bytes(b[n])) & mask[n]
                }) == 0
            })
    }

    /// Notes that more words were read for its units.
    fn reads(&mut self, read: &[u64; 16]) {
        for (all, new) in self.read.iter_mut().zip(read) {
            *all |= new;
        }
        self.read_words = word_count(&self.read);
        self.mask = mask_of(&self.read);
    }
}

/// All bits of each word that `read` has.
fn mask_of(read: &[u64; 16]) -> Box<[u32; 1024]> {
    let mut mask = Box::new([0; 1024]);
    for (n, word) in mask.iter_mut().enumerate() {
        *word = if read[n / 64] >> (n % 64) & 1 != 0 { u32::MAX } else { 0 };
    }
    mask
}

/// Deterministic 64-bit hash over 512 big-endian 64-bit chunks of IMEM.
fn hash_imem(imem: &Memory) -> u64 {
    const K0: u64 = 0x9e37_79b9_7f4a_7c15;
    const K1: u64 = 0xbf58_476d_1ce4_e5b9;
    const K2: u64 = 0x94d0_49bb_1331_11eb;
    const K3: u64 = 0x517c_c1b7_2722_0a95;
    let (mut h0, mut h1, mut h2, mut h3) = (K0, K1, K2, K3);
    for chunk in imem.as_chunks::<32>().0 {
        let a = u64::from_be_bytes(chunk[0..8].try_into().unwrap());
        let b = u64::from_be_bytes(chunk[8..16].try_into().unwrap());
        let c = u64::from_be_bytes(chunk[16..24].try_into().unwrap());
        let d = u64::from_be_bytes(chunk[24..32].try_into().unwrap());
        h0 = (h0 ^ a).wrapping_mul(K0).rotate_left(27);
        h1 = (h1 ^ b).wrapping_mul(K1).rotate_left(31);
        h2 = (h2 ^ c).wrapping_mul(K2).rotate_left(29);
        h3 = (h3 ^ d).wrapping_mul(K3).rotate_left(23);
    }
    let mut h = h0 ^ h1.rotate_left(13) ^ h2.rotate_left(29) ^ h3.rotate_left(47);
    h ^= h >> 30;
    h = h.wrapping_mul(K1);
    h ^= h >> 27;
    h = h.wrapping_mul(K2);
    h ^ (h >> 31)
}

/// Same 64-bit hash computed directly from a 1024-word [`Source`].
fn hash_source(source: &Source) -> u64 {
    const K0: u64 = 0x9e37_79b9_7f4a_7c15;
    const K1: u64 = 0xbf58_476d_1ce4_e5b9;
    const K2: u64 = 0x94d0_49bb_1331_11eb;
    const K3: u64 = 0x517c_c1b7_2722_0a95;
    let (mut h0, mut h1, mut h2, mut h3) = (K0, K1, K2, K3);
    for chunk in source.words.as_chunks::<8>().0 {
        let a = u64::from(chunk[0]) << 32 | u64::from(chunk[1]);
        let b = u64::from(chunk[2]) << 32 | u64::from(chunk[3]);
        let c = u64::from(chunk[4]) << 32 | u64::from(chunk[5]);
        let d = u64::from(chunk[6]) << 32 | u64::from(chunk[7]);
        h0 = (h0 ^ a).wrapping_mul(K0).rotate_left(27);
        h1 = (h1 ^ b).wrapping_mul(K1).rotate_left(31);
        h2 = (h2 ^ c).wrapping_mul(K2).rotate_left(29);
        h3 = (h3 ^ d).wrapping_mul(K3).rotate_left(23);
    }
    let mut h = h0 ^ h1.rotate_left(13) ^ h2.rotate_left(29) ^ h3.rotate_left(47);
    h ^= h >> 30;
    h = h.wrapping_mul(K1);
    h ^= h >> 27;
    h = h.wrapping_mul(K2);
    h ^ (h >> 31)
}

/// Number of tracked IMEM words in `read`.
fn word_count(read: &[u64; 16]) -> u32 {
    read.iter().map(|bits| bits.count_ones()).sum()
}

/// Whether two IMEMs have the same words where `read` has a bit.
fn same(a: &Memory, b: &Memory, read: &[u64; 16]) -> bool {
    read.iter().enumerate().all(|(n, &bits)| {
        let mut bits = bits;
        while bits != 0 {
            let word = n * 64 + bits.trailing_zeros() as usize;
            if a[4 * word..4 * word + 4] != b[4 * word..4 * word + 4] {
                return false;
            }
            bits &= bits - 1;
        }
        true
    })
}

impl Front {
    fn new(lockstep: bool) -> Self {
        Self {
            lockstep,
            stuck: false,
            families: Vec::new(),
            by_hash: HashMap::new(),
            current: None,
            epoch_hash: None,
            active: Vec::new(),
            dir_family: None,
            misfit: None,
            decoded: plan::Decoded::default(),
            decoded_epoch: None,
            last_plan: None,
            time: [(0, 0); 2],
        }
    }

    /// Registers a new non-empty family from what IMEM has now.
    fn found(&mut self, imem: &Memory, hash: u64, read: [u64; 16]) -> usize {
        let read_words = word_count(&read);
        let idx = self.families.len();
        self.families.push(Family {
            imem: Box::new(*imem),
            source: source_of(imem),
            read,
            mask: mask_of(&read),
            read_words,
            asked: HashSet::new(),
            compiled: HashSet::new(),
            inside: HashMap::new(),
            better: Vec::new(),
        });
        self.by_hash.entry(hash).or_default().push(idx);
        idx
    }

    /// Records that `family` may have compiled entries in `n64-jit`'s active directory.
    fn mark_active(&mut self, family: usize) {
        if !self.active.contains(&family) {
            self.active.push(family);
        }
    }

    /// Ensures the lazily decoded instruction buffer is valid for `epoch`.
    fn prepare_decoded(&mut self, epoch: u64) {
        if self.decoded_epoch != Some(epoch) {
            self.decoded.clear();
            self.decoded_epoch = Some(epoch);
        }
    }

    /// Returns IMEM's hash, cached for `epoch`.
    fn imem_hash(&mut self, imem: &Memory, epoch: u64) -> u64 {
        if let Some((known, hash)) = self.epoch_hash
            && known == epoch
        {
            return hash;
        }
        let hash = hash_imem(imem);
        self.epoch_hash = Some((epoch, hash));
        hash
    }

    /// Finds the index of the family owning `source`, if any.
    fn family_of_source(&self, source: &Source) -> Option<usize> {
        if source.words.len() != 1024 {
            return None;
        }
        let hash = hash_source(source);
        self.by_hash.get(&hash).and_then(|indices| {
            indices.iter().copied().find(|&i| self.families[i].source == *source)
        })
    }

    /// Checks whether a `code_epoch` change invalidated any tracked IMEM words of active families.
    /// Returns `None` if the active directory remains valid, `Some(Some(idx))` to switch to family `idx`'s
    /// dedicated directory, or `Some(None)` to clear and use the scratch directory.
    fn on_epoch_change(&mut self, rsp: &Rsp) -> Option<Option<usize>> {
        self.decoded_epoch = None;
        self.epoch_hash = None;
        let epoch = rsp.code_epoch();
        let kept = if !self.active.is_empty() {
            self.active.iter().all(|&idx| {
                let family = &self.families[idx];
                family.fits(&rsp.imem)
            })
        } else if let Some((_, cur)) = self.current {
            let family = &self.families[cur];
            family.fits(&rsp.imem)
        } else {
            false
        };
        if kept && let Some(idx) = self.dir_family.and_then(|idx| self.better_than(idx, &rsp.imem))
        {
            self.current = Some((epoch, idx));
            self.active.clear();
            self.active.push(idx);
            self.dir_family = Some(idx);
            return Some(Some(idx));
        }
        if kept {
            if let Some((_, cur)) = self.current {
                let family = &self.families[cur];
                if family.fits(&rsp.imem) {
                    self.current = Some((epoch, cur));
                } else {
                    self.current = None;
                }
            }
            return None;
        }
        self.active.clear();
        self.current = None;
        self.dir_family = None;
        if !self.lockstep {
            let hash = self.imem_hash(&rsp.imem, epoch);
            if let Some(idx) = self.find_existing_family(&rsp.imem, hash) {
                let idx = self.better_than(idx, &rsp.imem).unwrap_or(idx);
                self.current = Some((epoch, idx));
                self.active.push(idx);
                self.dir_family = Some(idx);
                return Some(Some(idx));
            }
        }
        Some(None)
    }

    /// A family that is chosen before this one for this IMEM ([`Family::better`]).
    fn better_than(&self, idx: usize, imem: &Memory) -> Option<usize> {
        self.families[idx].better.iter().copied().find(|&better| self.families[better].fits(imem))
    }

    /// **The family to go on with at a key whose code is not what the present one has:** one that has it, or a new one. All words of it are
    /// IMEM's, so its directory is good for this IMEM.
    fn family_for(&mut self, rsp: &Rsp, key: u64) -> Option<usize> {
        let epoch = rsp.code_epoch();
        self.prepare_decoded(epoch);
        let read = plan::read_from_decoded(&rsp.imem, &mut self.decoded, key)?;
        let from = self.dir_family;
        let mut before = vec![];
        before.extend(from);
        let mut found = self.find_compatible_family(&rsp.imem, &read, key);
        // Two families that send runs to each other have each a part of what IMEM has now, so it gets a family of its own.
        if let (Some(from), Some(to)) = (from, found)
            && self.families[to].better.contains(&from)
        {
            before.push(to);
            found = None;
        }
        let idx = found.unwrap_or_else(|| {
            let hash = self.imem_hash(&rsp.imem, epoch);
            self.found(&rsp.imem, hash, read)
        });
        for from in before {
            let better = &mut self.families[from].better;
            better.retain(|&b| b != idx);
            better.insert(0, idx);
        }
        self.current = Some((epoch, idx));
        self.active.clear();
        self.active.push(idx);
        self.dir_family = Some(idx);
        Some(idx)
    }

    /// A family for each unit of a hot list, with its keys as asked already, so that they are compiled when they come.
    fn learn(&mut self, hot: &HotList) {
        for (source, keys) in &hot.units {
            if source.words.len() != 1024 || self.family_of_source(source).is_some() {
                continue;
            }
            let imem = imem_of(source);
            let read = plan::unit(&imem, keys).read();
            let read_words = word_count(&read);
            if read_words == 0 {
                continue;
            }
            let hash = hash_source(source);
            let idx = self.families.len();
            self.families.push(Family {
                imem,
                source: source.clone(),
                read,
                mask: mask_of(&read),
                read_words,
                asked: keys.iter().copied().collect(),
                compiled: keys.iter().copied().collect(),
                inside: HashMap::new(),
                better: Vec::new(),
            });
            self.by_hash.entry(hash).or_default().push(idx);
        }
    }

    /// Finds an existing non-empty family matching `imem`: exact IMEM match first, otherwise the matching family with the most tracked words.
    fn find_existing_family(&self, imem: &Memory, hash: u64) -> Option<usize> {
        if let Some(indices) = self.by_hash.get(&hash)
            && let Some(&idx) = indices
                .iter()
                .find(|&&i| self.families[i].read_words > 0 && *self.families[i].imem == *imem)
        {
            return Some(idx);
        }
        let mut best: Option<(usize, u32)> = None;
        for (idx, family) in self.families.iter().enumerate() {
            if family.read_words == 0 {
                continue;
            }
            if best.is_some_and(|(_, words)| family.read_words <= words) {
                continue;
            }
            if family.fits(imem) {
                best = Some((idx, family.read_words));
            }
        }
        best.map(|(idx, _)| idx)
    }

    /// Finds an existing non-empty family whose tracked words and `read` both match `imem`, preferring one that already knows `key`.
    fn find_compatible_family(&self, imem: &Memory, read: &[u64; 16], key: u64) -> Option<usize> {
        let mut best: Option<(usize, bool, u32)> = None;
        for (idx, family) in self.families.iter().enumerate() {
            if family.read_words == 0 {
                continue;
            }
            let knows = family.asked.contains(&key) || family.inside.contains_key(&key);
            if let Some((_, best_knows, best_words)) = best
                && (best_knows && !knows || best_knows == knows && family.read_words <= best_words)
            {
                continue;
            }
            if family.fits(imem) && same(&family.imem, imem, read) {
                best = Some((idx, knows, family.read_words));
            }
        }
        best.map(|(idx, _, _)| idx)
    }

    /// **The words of the microcode** ([`Family`]) that IMEM has now, if a node can start at the key (not where the first step is the
    /// interpreter's), and the key was asked about before (in lockstep at once). The code that can be reached from the key has to be the
    /// same in the family's words, or IMEM is a new family.
    fn find_source(&mut self, state: &Rsp, key: u64) -> Option<Source> {
        if key == key::NONE {
            return None;
        }
        let epoch = state.code_epoch();
        let family = match self.current {
            Some((known, idx)) if known == epoch => Some(idx),
            _ => {
                let hash = self.imem_hash(&state.imem, epoch);
                let found = self.find_existing_family(&state.imem, hash);
                if let Some(idx) = found {
                    self.current = Some((epoch, idx));
                }
                found
            }
        };
        if let Some(idx) = family {
            // Inside a node: leave to the interpreter unless asked repeatedly (>= 9 times, i.e. >= 8,176 visits: hot JR/JALR target).
            if !self.lockstep
                && let Some(hits) = self.families[idx].inside.get_mut(&key)
            {
                *hits = hits.saturating_add(1);
                if *hits < 9 {
                    return None;
                }
                self.families[idx].inside.remove(&key);
                self.families[idx].asked.insert(key);
            }
            // A key that was asked about: its code is all in the family's words, which IMEM has (`family` compared them all).
            if self.families[idx].asked.contains(&key) {
                self.families[idx].compiled.insert(key);
                self.mark_active(idx);
                return Some(self.families[idx].source.clone());
            }
        }
        // Verify that `key` can produce a compiled node before registering or updating any family.
        self.prepare_decoded(epoch);
        let read = plan::read_from_decoded(&state.imem, &mut self.decoded, key)?;
        let chosen = match family {
            Some(idx) if same(&self.families[idx].imem, &state.imem, &read) => idx,
            _ => {
                // A family's directory has only its own units.
                if self.dir_family.is_some() {
                    self.misfit = Some(key);
                    return None;
                }
                if let Some(idx) = self.find_compatible_family(&state.imem, &read, key) {
                    self.current = Some((epoch, idx));
                    if !self.lockstep
                        && let Some(hits) = self.families[idx].inside.get_mut(&key)
                    {
                        *hits = hits.saturating_add(1);
                        if *hits < 9 {
                            return None;
                        }
                        self.families[idx].inside.remove(&key);
                        self.families[idx].asked.insert(key);
                    }
                    if self.families[idx].asked.contains(&key) {
                        self.families[idx].compiled.insert(key);
                        self.mark_active(idx);
                        return Some(self.families[idx].source.clone());
                    }
                    idx
                } else {
                    let hash = self.imem_hash(&state.imem, epoch);
                    let idx = self.found(&state.imem, hash, read);
                    self.current = Some((epoch, idx));
                    idx
                }
            }
        };
        let fam = &mut self.families[chosen];
        fam.reads(&read);
        let first = fam.asked.insert(key);
        if !first || self.lockstep {
            fam.compiled.insert(key);
            let source = fam.source.clone();
            self.mark_active(chosen);
            Some(source)
        } else {
            None
        }
    }

    /// **The nodes that can be reached from the wanted key, but those at keys that other pieces have (`known`),** as each of them is a
    /// place where a run can come back to the unit; in lockstep, where every node leaves, all of them are entries. Their words are all the
    /// microcode's (`find_source` made sure of it).
    fn all_entries(&mut self, source: &Source, wanted: u64, known: &[u64]) -> Vec<u64> {
        let known_set: HashSet<u64> = known.iter().copied().collect();
        let family_idx = self.family_of_source(source);
        let plan = if let Some(idx) = family_idx {
            plan::beside(&self.families[idx].imem, &[wanted], &known_set)
        } else {
            plan::beside(&imem_of(source), &[wanted], &known_set)
        };
        if let Some(idx) = family_idx {
            let family = &mut self.families[idx];
            for node in &plan.nodes {
                for pair in node.steps.windows(2) {
                    if let Some(key) = key::encode(pair[1].pc, &pair[0].after)
                        && !family.compiled.contains(&key)
                    {
                        family.inside.entry(key).or_insert(0);
                    }
                }
            }
            // A node's own start is not inside, also where another node passes it.
            for node in &plan.nodes {
                family.inside.remove(&node.key);
            }
            for key in &known_set {
                family.inside.remove(key);
            }
        }
        let entries: Vec<u64> = plan.nodes.iter().map(|node| node.key).collect();
        self.last_plan = Some(CachedPlan {
            source: source.clone(),
            entries: entries.clone(),
            known: known.to_vec(),
            plan,
        });
        entries
    }
}

impl std::fmt::Debug for Front {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Front")
    }
}

/// IMEM as the words of a [`Source`].
fn source_of(imem: &Memory) -> Source {
    let words = imem
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&bytes| u32::from_be_bytes(bytes))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    Source { space: 0, address: 0, mode: 0, words }
}

/// The bytes of IMEM from a [`Source`]'s words.
fn imem_of(source: &Source) -> Box<Memory> {
    let mut imem = Box::new([0; 4096]);
    for (bytes, word) in imem.as_chunks_mut::<4>().0.iter_mut().zip(source.words.iter()) {
        *bytes = word.to_be_bytes();
    }
    imem
}

/// A console that only notes that it was called: compiled steps never call it, so the interpreter's steps in a lockstep check do not
/// either.
#[derive(Default)]
struct Refuse {
    called: bool,
}

impl Bus for Refuse {
    fn dma_time(&mut self, _: u64, _: u32, _: usize, _: bool) -> u32 {
        self.called = true;
        1
    }
    fn dma_read(&mut self, _: u64, _: u32, _: &mut [u8]) {
        self.called = true;
    }
    fn dma_write(&mut self, _: u64, _: u32, _: &[u8]) {
        self.called = true;
    }
    fn read_dpc(&mut self, _: u64, _: u8) -> u32 {
        self.called = true;
        0
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {
        self.called = true;
    }
    fn set_interrupt(&mut self, _: u64, _: bool) {
        self.called = true;
    }
}

/// What differs between two states, or `None`.
#[must_use]
pub fn difference(want: &Rsp, have: &Rsp) -> Option<String> {
    let mut what = String::new();
    if want.clock != have.clock {
        let _ = write!(what, " clock {} != {}", want.clock, have.clock);
    }
    if want.scalar != have.scalar {
        let _ = write!(
            what,
            " pc {:03x}/{:03x}/{} != {:03x}/{:03x}/{}",
            want.scalar.pc,
            want.scalar.next_pc,
            want.scalar.delay,
            have.scalar.pc,
            have.scalar.next_pc,
            have.scalar.delay
        );
        for (n, (a, b)) in want.scalar.r.iter().zip(&have.scalar.r).enumerate() {
            if a != b {
                let _ = write!(what, " r{n} {a:08x} != {b:08x}");
            }
        }
    }
    if want.pipeline != have.pipeline {
        let _ = write!(what, " pipeline {:?} != {:?}", want.pipeline, have.pipeline);
    }
    if want.status != have.status {
        let _ = write!(what, " status {:?} != {:?}", want.status, have.status);
    }
    if want.dma != have.dma {
        let _ = write!(what, " dma");
    }
    if want.vector != have.vector {
        let (a, b) = (&want.vector, &have.vector);
        for (n, (x, y)) in a.r.iter().zip(&b.r).enumerate() {
            if x != y {
                let _ = write!(what, " v{n} {:04x?} != {:04x?}", x.0, y.0);
            }
        }
        let fields = [
            ("high", &a.high, &b.high),
            ("mid", &a.mid, &b.mid),
            ("low", &a.low, &b.low),
            ("unequal", &a.unequal, &b.unequal),
            ("carry", &a.carry, &b.carry),
            ("greater", &a.greater, &b.greater),
            ("compare", &a.compare, &b.compare),
            ("extension", &a.extension, &b.extension),
        ];
        for (name, x, y) in fields {
            if x != y {
                let _ = write!(what, " {name} {:04x?} != {:04x?}", x.0, y.0);
            }
        }
        if (a.divide_in, a.divide_out, a.divide_double)
            != (b.divide_in, b.divide_out, b.divide_double)
        {
            let _ = write!(what, " divide");
        }
    }
    if want.dmem != have.dmem {
        let at = want.dmem.iter().zip(have.dmem.iter()).position(|(a, b)| a != b).unwrap_or(0);
        let _ = write!(what, " dmem at {at:03x}");
    }
    if want.imem != have.imem {
        let _ = write!(what, " imem");
    }
    (!what.is_empty()).then_some(what)
}

impl FrontEnd for Front {
    type State = Rsp;
    const REGIONS: usize = 1;
    const CALL_COUNT: usize = calls::COUNT;
    /// DMEM is a box of 4 KB that stays where it is.
    const FIXED: Option<&'static [u32]> = Some(&[4096]);
    const NAME: [u8; 4] = *b"RSP ";
    /// Exits give keys that [`key::encode`] made, and [`FrontEnd::place`] puts the RSP where [`key::of`] gives them again.
    const EXIT_IS_KEY: bool = true;

    fn key(state: &Rsp) -> u64 {
        key::of(state).unwrap_or(key::NONE)
    }

    fn now(state: &Rsp) -> u64 {
        state.clock
    }

    fn spend(state: &mut Rsp, cycles: u64) {
        state.clock += cycles;
    }

    /// The program counter and pipeline of the key; nothing for [`key::NONE`], where a call left the state as it is ([`calls::ARRIVE`]).
    /// If compiled code exited into a contact delay slot (`scalar.delay` already set), preserves `scalar.next_pc` and `scalar.delay`.
    fn place(state: &mut Rsp, next: u64) {
        if next != key::NONE {
            let delay = state.scalar.delay;
            let target = state.scalar.next_pc;
            key::place(state, next);
            if delay {
                state.scalar.next_pc = target;
                state.scalar.delay = true;
            }
        }
    }

    fn source(&mut self, state: &mut Rsp, key: u64) -> Option<Source> {
        let started = std::time::Instant::now();
        let source = self.find_source(state, key);
        self.time[0].0 += 1;
        self.time[0].1 += started.elapsed().as_nanos() as u64;
        source
    }

    fn entries(&mut self, source: &Source, wanted: u64) -> Vec<u64> {
        self.entries_beside(source, wanted, &[])
    }

    fn entries_beside(&mut self, source: &Source, wanted: u64, known: &[u64]) -> Vec<u64> {
        let started = std::time::Instant::now();
        let entries = self.all_entries(source, wanted, if self.lockstep { &[] } else { known });
        self.time[1].0 += 1;
        self.time[1].1 += started.elapsed().as_nanos() as u64;
        entries
    }

    fn build(
        &mut self,
        source: &Source,
        entries: &[u64],
        emit: &mut Emit<'_>,
    ) -> Result<(), Error> {
        self.build_beside(source, entries, &[], emit)
    }

    /// The piece's nodes: from its entries, and not those at keys that other pieces have, where its code leaves.
    fn build_beside(
        &mut self,
        source: &Source,
        entries: &[u64],
        known: &[u64],
        emit: &mut Emit<'_>,
    ) -> Result<(), Error> {
        let effective_known = if self.lockstep { &[] } else { known };
        if let Some(cached) = self.last_plan.take()
            && cached.source == *source
            && cached.entries == entries
            && cached.known == effective_known
        {
            return build::unit(&cached.plan, entries, emit);
        }
        let known_set: HashSet<u64> = effective_known.iter().copied().collect();
        let plan = if let Some(idx) = self.family_of_source(source) {
            plan::beside(&self.families[idx].imem, entries, &known_set)
        } else {
            plan::beside(&imem_of(source), entries, &known_set)
        };
        build::unit(&plan, entries, emit)
    }
}

impl OnHost<()> for Front {
    fn call(number: usize) -> CallFn<Self, ()> {
        let table = calls::table();
        table[number.min(table.len() - 1)]
    }

    fn regions(state: &mut Rsp, (): &mut ()) -> [RawRegion; REGIONS] {
        let mut regions = [RawRegion::none(); REGIONS];
        // DMEM is 4096 bytes, a power of two, so this is always a region.
        if let Some(dmem) = RawRegion::of(&mut state.dmem[..]) {
            regions[0] = dmem;
        }
        regions
    }

    fn before_interpret(&mut self, state: &mut Rsp) {
        state.leave_block();
    }

    fn finish_limit(&mut self, state: &mut Rsp, (): &mut (), limit: u64) -> Option<bool> {
        if self.misfit.is_some() || state.dpc_read_pending() {
            return None;
        }
        let mut refuse = Refuse::default();
        state.run_to_call(limit - 1, &mut refuse);
        Some(state.clock >= limit && !state.status.halted)
    }

    /// One step, if it calls no console: this front end has none (its host is `()`), so the interpreter's steps that call it are
    /// run by `n64-rsp` itself, after the run ([`OnHost::after_step`] ends it).
    fn interpret(&mut self, state: &mut Rsp, (): &mut ()) {
        if self.misfit.is_some() {
            self.stuck = true;
            return;
        }
        let (clock, pc) = (state.clock, state.scalar.pc);
        // A branch after reads of the RDP's registers: its check for loops that wait asks the console, so `n64-rsp` runs it.
        if state.dpc_read_pending() && !state.scalar.delay {
            let mut pipeline = state.pipeline;
            let step = n64_rsp::recompile::plan_step(&state.imem, pc, &mut pipeline);
            let branch = |i: &n64_rsp::decode::Instruction| i.has(n64_rsp::decode::BRANCH);
            if branch(&step.first) || step.second.as_ref().is_some_and(branch) {
                self.stuck = true;
                return;
            }
        }
        let mut refuse = Refuse::default();
        state.run_to_call(state.clock, &mut refuse);
        // A step that halted (BREAK, or MTC0 to SP_STATUS without the interrupt) ends the run too: nothing runs while halted.
        self.stuck = (state.clock, state.scalar.pc) == (clock, pc) || state.status.halted;
    }

    fn after_step(&mut self, _: &Rsp, (): &(), limit: u64) -> Option<u64> {
        (!self.stuck).then_some(limit)
    }

    /// **The lockstep check:** the interpreter runs the same cycles from `before` (with each round of a loop that waits run, as compiled code
    /// does in lockstep), and all of the state has to be the same, with the count for loops that wait moved on or not alike.
    fn compare(
        &mut self,
        before: &Rsp,
        after: &Rsp,
        (): &mut (),
        cycles: u64,
    ) -> Result<(), String> {
        if cycles == 0 {
            return Ok(());
        }
        let mut reference = before.clone();
        reference.set_exact_waits(true);
        let mut refuse = Refuse::default();
        // Up to just before the time, and not to a DMA row's end at it, which `run_to` would do: compiled code stops before that.
        let reached = reference.run_to_call(before.clock + cycles - 1, &mut refuse);
        let mut why = difference(&reference, after).unwrap_or_default();
        if refuse.called {
            why.push_str(" (the interpreter called the bus)");
        }
        let moved = |rsp: &Rsp| rsp.unseen_count() != before.unseen_count();
        if moved(&reference) != moved(after) {
            why.push_str(" unseen");
        }
        if why.is_empty() {
            Ok(())
        } else {
            let (pc, _) = key::decode(Self::key(before));
            let words: Vec<String> = (0..6)
                .map(|n| {
                    let at = usize::from((pc & 0xffc) + 4 * n) & 0xffc;
                    let word = u32::from_be_bytes([
                        before.imem[at],
                        before.imem[at + 1],
                        before.imem[at + 2],
                        before.imem[at + 3],
                    ]);
                    format!("{:?}:{word:08x}", n64_rsp::decode::decode(word).op)
                })
                .collect();
            Err(format!(
                "from {pc:03x} at {} (dma due {}, reached {reached}, halted {}, delay {}, pipeline {:?}) for {cycles} cycles [{}]:{why}",
                before.clock,
                before.dma.due,
                reference.status.halted,
                reference.scalar.delay,
                reference.pipeline,
                words.join(" ")
            ))
        }
    }
}

/// What can be chosen for [`RspJit`]: developers' settings, which change the speed and never what comes out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// [`Check::Lockstep`]: every node leaves at its end, and is compared with the interpreter ([`FrontEnd::compare`]). Loops that wait run
    /// each round then, in compiled code and in the interpreter. Slow.
    pub check: Check,
    /// Cranelift checks each unit's IR.
    pub verify: bool,
}

/// More counters than `n64-jit`'s [`Counts`] has, for the RSP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct More {
    /// Calls of [`Recompiler::run`] from `n64-rsp`.
    pub asked: u64,
    /// Those that ran nothing: the next step was the interpreter's.
    pub declined: u64,
    /// Units that a call stopped in a delay slot ([`calls::ARRIVE`]).
    pub stopped_in_slot: u64,
    /// Times that IMEM may have changed while a program ran, so that the directory was forgotten.
    pub code_changes: u64,
    /// Times that a key's code was not what the family that was chosen has there, so that the run went on in another one.
    pub misfits: u64,
}

/// **The RSP's recompiler,** which `n64-rsp` runs between the steps that call the console ([`Rsp::set_recompiler`]).
pub struct RspJit {
    jit: Jit<Front>,
    /// What units call.
    slots: Slots<Front, ()>,
    epoch: Option<u64>,
    more: More,
    /// Why it stopped: a difference that lockstep found, or a fault. Then it runs nothing more.
    failed: Option<String>,
}

impl std::fmt::Debug for RspJit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RspJit")
            .field("jit", &self.jit)
            .field("more", &self.more)
            .finish_non_exhaustive()
    }
}

impl RspJit {
    /// A recompiler with no units.
    ///
    /// # Errors
    /// Cranelift does not support the host, or there is no memory that can be run.
    pub fn new(options: Options) -> Result<Self, Error> {
        let mut settings = Settings { verify: options.verify, ..Settings::default() };
        // In lockstep every key is compiled at its first ask, and every node is an entry: units are made again far more often. The heap is
        // only reserved, so a larger one costs nothing until it is used.
        if options.check == Check::Lockstep {
            settings.heap_bytes = 4 << 30;
        }
        let front = Front::new(options.check == Check::Lockstep);
        let mut jit = Jit::new(front, settings, options.check)?;
        jit.set_compile_in_background(true);
        Ok(Self { jit, slots: Slots::new(), epoch: None, more: More::default(), failed: None })
    }

    /// Whether another thread compiles while the interpreter goes on ([`Jit::set_compile_in_background`]), which is the default. Without it,
    /// which units run is the same on every host, for tests of that.
    pub fn set_compile_in_background(&mut self, on: bool) {
        self.jit.set_compile_in_background(on);
    }

    /// What it did, in `n64-jit`'s counters.
    #[must_use]
    pub fn counts(&self) -> Counts {
        self.jit.counts()
    }

    /// What else it counted.
    #[must_use]
    pub const fn more(&self) -> More {
        self.more
    }

    /// Why it stopped running, if it did: a difference that the lockstep check found, or a fault of its own.
    #[must_use]
    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    /// The text of [`Recompiler::report`].
    fn text(&self, calls: &Calls) -> String {
        let counts = self.counts();
        let more = self.more;
        let mut text = calls.report();
        let histogram = |stats: &CallStats| {
            stats
                .by_length
                .iter()
                .enumerate()
                .filter(|&(_, &n)| n > 0)
                .map(|(bucket, n)| {
                    format!("{}:{n}", if bucket == 0 { 0 } else { 1u64 << (bucket - 1) })
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = writeln!(
            text,
            "rsp_jit asked {} declined {} runs {} run_cycles {} per_run {:.1} by_length [{}]",
            more.asked,
            more.declined,
            counts.runs,
            counts.run_cycles.cycles,
            counts.run_cycles.mean(),
            histogram(&counts.run_cycles)
        );
        let _ = writeln!(
            text,
            "rsp_jit entered {} followed {} compiled_cycles {} interpreted_in_runs {} interpreted_outside {} stops limit {} leave {} contact {} fallback {} not_compiled_steps {} limit_steps {} fallbacks {} stopped_in_slot {}",
            counts.entries,
            counts.followed,
            counts.compiled_cycles,
            counts.interpreted_cycles,
            calls.cycles.saturating_sub(counts.compiled_cycles + counts.interpreted_cycles),
            counts.stops[Stop::Limit as usize],
            counts.stops[Stop::Leave as usize],
            counts.stops[Stop::Contact as usize],
            counts.stops[Stop::Fallback as usize],
            counts.not_compiled,
            counts.limit_steps,
            counts.fallbacks,
            more.stopped_in_slot,
        );
        let _ = writeln!(
            text,
            "rsp_jit units_compiled_in_play {} at_start {} pieces {} found_again {} code_changes {} misfits {} compile_ms {:.1} held_ms {:.1} longest_held_ms {:.1} code_bytes {} compared {}",
            counts.compiled_in_play,
            counts.compiled_at_start,
            counts.pieces,
            counts.found_again,
            more.code_changes,
            more.misfits,
            counts.compile_nanos as f64 / 1e6,
            counts.held_nanos as f64 / 1e6,
            counts.longest_held_nanos as f64 / 1e6,
            counts.code_bytes,
            counts.compared,
        );
        let mut asked: Vec<usize> =
            self.jit.front.families.iter().map(|family| family.asked.len()).collect();
        asked.sort_unstable_by(|a, b| b.cmp(a));
        let _ =
            writeln!(text, "rsp_jit microcodes {} keys_asked_by_microcode {asked:?}", asked.len());
        let [(sources, source_nanos), (entries, entries_nanos)] = self.jit.front.time;
        let _ = writeln!(
            text,
            "rsp_jit front_end source_calls {sources} source_ms {:.1} entries_calls {entries} entries_ms {:.1}",
            source_nanos as f64 / 1e6,
            entries_nanos as f64 / 1e6,
        );
        if let Some(why) = &self.failed {
            let _ = writeln!(text, "rsp_jit FAILED {why}");
        }
        text
    }
}

impl Recompiler for RspJit {
    fn run(&mut self, rsp: &mut Rsp, limit: u64) -> bool {
        self.more.asked += 1;
        if self.failed.is_some() {
            return false;
        }
        if self.jit.check() == Check::Lockstep {
            rsp.set_exact_waits(true);
        }
        // IMEM may have changed: switch to a matching family's directory or forget the scratch directory.
        if self.epoch != Some(rsp.code_epoch()) {
            let had_epoch = self.epoch.is_some();
            self.epoch = Some(rsp.code_epoch());
            if let Some(dir) = self.jit.front.on_epoch_change(rsp) {
                if had_epoch {
                    self.more.code_changes += 1;
                }
                match dir {
                    Some(idx) => self.jit.select_directory(idx + 1),
                    None => {
                        self.jit.select_directory(0);
                        self.jit.forget();
                    }
                }
            }
        }
        let start = rsp.clock;
        loop {
            let end = self.jit.run_with(&self.slots, rsp, &mut (), limit);
            if let Some(key) = self.jit.front.misfit.take() {
                // It is not left to the interpreter in the family that it does not fit, which may be chosen again after the next change.
                self.jit.forget_key(key);
                self.more.misfits += 1;
                if let Some(idx) = self.jit.front.family_for(rsp, key) {
                    self.jit.select_directory(idx + 1);
                    continue;
                }
            }
            match end {
                RunEnd::Limit | RunEnd::Contact => {}
                RunEnd::Differs(why) => self.failed = Some(format!("lockstep: {why}")),
                RunEnd::Failed(error) => self.failed = Some(format!("{error}")),
            }
            break;
        }
        let ran = rsp.clock != start;
        if ran {
            rsp.leave_block();
        } else {
            self.more.declined += 1;
        }
        ran
    }

    fn report(&self, calls: &Calls) -> String {
        self.text(calls)
    }

    /// Its microcodes (families) from the list, and then `n64-jit` compiles each unit's keys ([`Jit::prepare`]).
    fn prepare(&mut self, list: &[u8]) -> Result<(), String> {
        let hot = HotList::from_bytes(list).ok_or("no hot list")?;
        if hot.front_end != <Front as FrontEnd>::NAME {
            return Err("a hot list of another front end".into());
        }
        self.jit.front.learn(&hot);
        self.jit.prepare(&hot).map_err(|why| why.to_string())
    }

    /// `n64-jit`'s list, with the compiled entry keys of each unit's microcode, excluding never-compiled once-asked and interior keys.
    fn hot_code(&self) -> Option<Vec<u8>> {
        let mut hot = self.jit.hot_list();
        for (source, keys) in &mut hot.units {
            if let Some(idx) = self.jit.front.family_of_source(source) {
                let family = &self.jit.front.families[idx];
                keys.retain(|key| !family.inside.contains_key(key));
                let mut compiled: Vec<u64> = family
                    .compiled
                    .iter()
                    .copied()
                    .filter(|key| !family.inside.contains_key(key) && !keys.contains(key))
                    .collect();
                compiled.sort_unstable();
                keys.extend(compiled);
            }
        }
        Some(hot.to_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_family_fits_an_imem_that_has_the_words_that_were_read() {
        let imem: Memory = core::array::from_fn(|n| ((n * 7) >> 3) as u8);
        // The first and last word of a line and of IMEM, and some between
        let words = [0, 15, 16, 63, 64, 500, 1023];
        let mut read = [0; 16];
        for n in words {
            read[n / 64] |= 1 << (n % 64);
        }
        let mut family = Family {
            imem: Box::new(imem),
            source: source_of(&imem),
            read: [0; 16],
            mask: mask_of(&[0; 16]),
            read_words: 0,
            asked: HashSet::new(),
            compiled: HashSet::new(),
            inside: HashMap::new(),
            better: Vec::new(),
        };
        assert!(!family.fits(&imem), "nothing was read yet");
        family.reads(&read);
        assert!(family.fits(&imem));
        for byte in 0..imem.len() {
            let mut other = imem;
            other[byte] ^= 0x10;
            assert_eq!(family.fits(&other), !words.contains(&(byte / 4)), "byte {byte}");
            assert_eq!(family.fits(&other), same(&imem, &other, &read), "byte {byte}");
        }
    }
}
