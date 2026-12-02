//! **The VR4300 as `n64-jit`'s front end** ([`FrontEnd`]): where a run is, what a unit is made of, its code, the interpreter's step, and
//! the lockstep check.
//!
//! - **Keys** are physical addresses in kseg0 with the address mode ([`crate::plan::key`]). Where compiled code may not start (a delay
//!   slot, another segment, another mode, an access that waits: [`Vr4300::block_entry`]), the key is [`NOWHERE`], which the dispatcher
//!   leaves to the interpreter.
//! - **A unit's source** is the window of 4 KB that the key is in, with the words of the lines that its blocks use, and [`NOT_CACHED`]
//!   for all others. A key where a block of a unit that was made before starts gets that unit's source again while the cache has that
//!   block's lines with the same words, so that `n64-jit` finds the unit by its words and enters it there, instead of making another one
//!   that overlaps it. The unit's other blocks check their own lines when they run.
//! - **Lines are checked by their words:** each line's words get a number of this recompiler's own ([`Owners`]). When a unit is looked for, and
//!   when one of its blocks found a line with another owner ([`FrontEnd::recheck`]), the lines of its source are compared with the cache,
//!   and those with the same words get their numbers in the processor ([`Vr4300::set_line_owner`]). A line that is written loses it, and its blocks leave with [`Stop::Changed`] until it has
//!   the same words again.
//! - **The time:** compiled code writes the processor's time and count of instructions itself, as it needs them when it leaves in the
//!   middle of a block, so [`FrontEnd::spend`] adds nothing.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use n64_jit::{Call, CallFn, Emit, Error, FrontEnd, OnHost, REGIONS, RawRegion, Source};
use n64_vr4300::{Bus, NO_ANSWER, Size, Vr4300};

use crate::build::{self, CALL_BRANCHED_BACK, Reason};
use crate::plan::{
    Kind, NOT_CACHED, Op, Unit, WINDOW, WINDOW_WORDS, classify, from_key, key, kseg0,
};

/// The front end's name in a list of hot code ([`n64_jit::HotList`]).
pub const NAME: [u8; 4] = *b"VR43";

/// The key of a place where compiled code may not start.
pub const NOWHERE: u64 = u64::MAX;

/// **The numbers of lines' words.** Each line of a window, by its physical address and its 8 words, gets a number once; a recompiler has
/// numbers of its own (in the high 32 bits), so that a processor that another one used never has one of its numbers.
#[derive(Debug)]
pub struct Owners {
    instance: u64,
    ids: HashMap<(u32, [u32; 8]), u64, BuildHasherDefault<Mix>>,
}

/// A cheap hasher for the maps that are looked in at run time: it multiplies and rotates each word in. They are only the front end's
/// own maps, whose keys come from the console's words, and never decide what comes out.
#[derive(Default)]
pub struct Mix(u64);

impl Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517C_C1B7_2722_0A95);
    }
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

impl Default for Owners {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { instance: NEXT.fetch_add(1, Ordering::Relaxed) << 32, ids: HashMap::default() }
    }
}

impl Owners {
    /// The number of a line's words, at its physical address.
    pub fn of(&mut self, physical: u32, words: [u32; 8]) -> u64 {
        let next = self.ids.len() as u64 + 1;
        self.instance | *self.ids.entry((physical, words)).or_insert(next)
    }
}

/// **For developers:** what the front end counted, besides `n64-jit`'s counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrontCounts {
    /// Exits for the interpreter, by [`Reason`] (by its number less 1).
    pub reasons: [u64; 6],
    /// Instructions that are not compiled, by [`Kind`], where a unit exited for one (also in a delay slot).
    pub kinds: [u64; 9],
    /// Compiled instructions that took the interpreter's slow way: arithmetic (an overflow), loads, stores and branches (a fetch that the
    /// cache did not have there).
    pub slow: [u64; 4],
    /// **For the cost of an instruction:** instructions that ended in runs of `n64-jit`...
    pub run_instructions: u64,
    /// ... guest instructions that compiled code was made of (each block's, once for each unit)...
    pub compiled_instructions: u64,
    /// ... instructions that ended in steps of the interpreter from the dispatcher, and those steps ...
    pub interpreted_instructions: u64,
    /// ... see `interpreted_instructions`.
    pub interpreted_steps: u64,
    /// ... instructions that ended in calls from compiled code (steps of the interpreter, rounds of loops that wait that were passed), and
    /// the steps among them.
    pub called_instructions: u64,
    /// See `called_instructions`.
    pub called_steps: u64,
    /// Steps of the interpreter in runs, by [`INTERPRETED`].
    pub interpreted: [u64; 6],
    /// Lines that got an owner after they were compared.
    pub owned: u64,
    /// Lines that were to get one, but the cache had other words by then.
    pub not_owned: u64,
}

/// Why the interpreter ran a step in a run ([`FrontCounts::interpreted`]): no unit (or none that starts) at a place where one could; the time
/// at the processor's limit; a delay slot; an access or fetch that waits; outside kseg0's cached code in Kernel mode; right after a unit
/// left for the interpreter there.
pub const INTERPRETED: [&str; 6] =
    ["no_unit", "at_limit", "delay_slot", "waits", "outside", "after_exit"];

/// Sources that have a block at a key: each by its number, with the lines of the window that the block needs.
type Known = Vec<(usize, Vec<usize>)>;

/// The front end, for buses of any type ([`OnHost`]).
#[derive(Default)]
pub struct Front {
    owners: Owners,
    /// The sources that were made, and for each key where one of their blocks starts, those that have it.
    sources: Vec<Source>,
    /// The number of each of them.
    known: HashMap<Source, usize>,
    starts: HashMap<u64, Known, BuildHasherDefault<Mix>>,
    /// The keys inside blocks of those units, but for their starts.
    inside: std::collections::HashSet<u64>,
    /// The `until` of the console's run of the processor.
    pub until: u64,
    /// The processor reached the end of its run in the last step.
    ended: bool,
    /// What it counted.
    pub counts: FrontCounts,
}

impl std::fmt::Debug for Front {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Front").field("counts", &self.counts).finish_non_exhaustive()
    }
}

/// **After a compiled branch back that was taken:** the interpreter's search for loops that wait, which can pass whole rounds of the loop.
/// Their time is spent; the rest of the block (its delay slot) goes on only if it starts before the limit, which it always does as only
/// rounds that end before it are passed.
fn branched_back<B: Bus>(call: &mut Call<'_, Front, B>, _: u64, _: u64) -> u64 {
    debug_assert_eq!(CALL_BRANCHED_BACK, 0);
    let (before, count) = (call.state.now(), call.state.instructions());
    call.state.block_branched_back();
    let ended = call.state.instructions() - count;
    call.state.note_called(ended, 0);
    let passed = call.state.now() - before;
    call.spend(passed);
    if call.state.now() >= call.state.limit() {
        call.stop_now();
    }
    0
}

/// **The interpreter's step from compiled code,** for an instruction that is not compiled ([`build::CALL_STEP`]): `steps` steps, the
/// second (a branch's delay slot) only if the first left the processor at the start of the slot at `slot`, before its limit, as the
/// interpreter's run would only go on then. Their time is spent. It gives where the processor is at the start of an instruction outside a
/// delay slot, or [`build::NOT_AT_START`].
fn step<B: Bus>(call: &mut Call<'_, Front, B>, steps: u64, slot: u64) -> u64 {
    let (before, count) = (call.state.now(), call.state.instructions());
    call.state.block_step(call.host);
    let ok = steps < 2
        || call.state.at_start() == Some(true)
            && call.state.pc() == slot
            && call.state.now() < call.state.limit();
    if steps >= 2 && ok {
        call.state.block_step(call.host);
    }
    let ended = call.state.instructions() - count;
    call.state.note_called(ended, if steps >= 2 && ok { 2 } else { 1 });
    let passed = call.state.now() - before;
    call.spend(passed);
    match call.state.at_start() {
        Some(false) if ok => call.state.pc(),
        _ => build::NOT_AT_START,
    }
}

/// The window's words that the cache has, with [`NOT_CACHED`] for the others.
fn window_words(state: &Vr4300, window: u32) -> Vec<u32> {
    let mut words = vec![NOT_CACHED; WINDOW_WORDS];
    for (line, chunk) in words.chunks_mut(8).enumerate() {
        let physical = window + 32 * line as u32;
        if let Some(found) = state.cached_line(kseg0(physical), physical) {
            chunk.copy_from_slice(found);
        }
    }
    words
}

/// Whether the cache has these lines of a source (by their numbers in its window) with its words.
fn lines_are_cached(state: &Vr4300, source: &Source, lines: &[usize]) -> bool {
    let (window, _) = window_of(source);
    lines.iter().all(|&line| {
        let physical = window + 32 * line as u32;
        let chunk = source.words.get(8 * line..8 * line + 8).unwrap_or(&[]);
        state.cached_line(kseg0(physical), physical).is_some_and(|found| found[..] == *chunk)
    })
}

/// The window and the address mode of a source.
const fn window_of(source: &Source) -> (u32, bool) {
    (source.address as u32 & !(WINDOW - 1), source.mode & 1 != 0)
}

impl Front {
    /// **The lines of a source that the cache has with its words get their owners** in the processor, compared word by word.
    fn own_lines(&mut self, state: &mut Vr4300, source: &Source) {
        let (window, _) = window_of(source);
        for (line, chunk) in source.words.chunks(8).enumerate() {
            if chunk.iter().all(|&word| word == NOT_CACHED) {
                continue;
            }
            let physical = window + 32 * line as u32;
            let words: [u32; 8] = chunk.try_into().unwrap_or([0; 8]);
            if state.cached_line(kseg0(physical), physical) == Some(&words) {
                let owner = self.owners.of(physical, words);
                state.set_line_owner((physical >> 5 & 511) as usize, owner);
                self.counts.owned += 1;
            } else {
                self.counts.not_owned += 1;
            }
        }
    }

    /// Keeps a source, once, for the keys where its blocks start, with the lines that each block needs, and the keys inside its blocks.
    fn remember(&mut self, plan: &Unit, source: &Source) {
        if self.known.contains_key(source) {
            return;
        }
        let (window, wide) = window_of(source);
        let at = self.sources.len();
        for block in &plan.blocks {
            let mut lines = block.lines.clone();
            lines.extend([block.start / 8, (block.start + 1) / 8]);
            lines.sort_unstable();
            lines.dedup();
            let place = key(window + 4 * block.start as u32, wide);
            self.starts.entry(place).or_default().push((at, lines));
            for inside in block.start + 1..block.start + block.length {
                self.inside.insert(key(window + 4 * inside as u32, wide));
            }
        }
        self.known.insert(source.clone(), at);
        self.sources.push(source.clone());
    }
}

impl FrontEnd for Front {
    type State = Vr4300;
    const REGIONS: usize = 4;
    const CALL_COUNT: usize = 2;
    const NAME: [u8; 4] = NAME;

    fn key(state: &Vr4300) -> u64 {
        state.block_entry().map_or(NOWHERE, |entry| key(entry.physical, entry.wide))
    }

    fn now(state: &Vr4300) -> u64 {
        state.now()
    }

    /// Nothing: compiled code writes the time itself.
    fn spend(_: &mut Vr4300, _: u64) {}

    fn source(&mut self, state: &mut Vr4300, wanted: u64) -> Option<Source> {
        if wanted == NOWHERE {
            return None;
        }
        let (physical, wide) = from_key(wanted);
        let window = physical & !(WINDOW - 1);
        // A unit that has a block here, whose lines the cache has with the same words: its source, so that it is found again. Its other
        // blocks check their own lines when they run.
        let known = self.starts.get(&wanted).and_then(|known| {
            known
                .iter()
                .rev()
                .map(|(at, lines)| (&self.sources[*at], lines))
                .find(|(source, lines)| lines_are_cached(state, source, lines))
                .map(|(source, _)| source)
        });
        let source = match known {
            Some(source) => source.clone(),
            // Inside a block of a unit, after it left for the interpreter in its middle: the interpreter goes on to the next block.
            None if self.inside.contains(&wanted) && !self.starts.contains_key(&wanted) => {
                return None;
            }
            None => {
                let root = (physical - window) as usize / 4;
                let plan = Unit::new(window, window_words(state, window), &[root])?;
                let source = plan.source(wide);
                self.remember(&plan, &source);
                source
            }
        };
        self.own_lines(state, &source);
        Some(source)
    }

    /// **A block found a line with another owner:** the source's lines that the cache has with the same words get their owners again,
    /// and the block goes on if all of its own are among them.
    fn recheck(&mut self, state: &mut Vr4300, key: u64, source: &Source) -> bool {
        // The block's own lines, found by the source's words (comparing them is cheaper than hashing them).
        let Some(known) = self.starts.get(&key) else { return false };
        let Some((_, lines)) = known.iter().find(|(at, _)| self.sources[*at] == *source) else {
            return false;
        };
        let (window, _) = window_of(source);
        let lines = lines.clone();
        lines.iter().all(|&line| {
            let physical = window + 32 * line as u32;
            let words: [u32; 8] = source.words[8 * line..8 * line + 8].try_into().unwrap_or([0; 8]);
            let same = state.cached_line(kseg0(physical), physical) == Some(&words);
            if same {
                let owner = self.owners.of(physical, words);
                state.set_line_owner((physical >> 5 & 511) as usize, owner);
                self.counts.owned += 1;
            }
            same
        })
    }

    fn entries(&mut self, source: &Source, wanted: u64) -> Vec<u64> {
        let (window, wide) = window_of(source);
        let index = |key: u64| from_key(key).0.wrapping_sub(window) as usize / 4;
        let root = (source.address as u32).wrapping_sub(window) as usize / 4;
        let mut keys = vec![wanted];
        if let Some(plan) = Unit::new(window, source.words.to_vec(), &[index(wanted), root]) {
            // A source of a hot list, which `source` has not seen: its keys find it from now on.
            self.remember(&plan, source);
            keys.extend(
                plan.blocks
                    .iter()
                    .map(|block| key(window + 4 * block.start as u32, wide))
                    .filter(|&other| other != wanted),
            );
        }
        keys
    }

    fn build(
        &mut self,
        source: &Source,
        entries: &[u64],
        emit: &mut Emit<'_>,
    ) -> Result<(), Error> {
        let (window, wide) = window_of(source);
        let index = |entry: u64| {
            let (physical, entry_wide) = from_key(entry);
            let offset = physical.wrapping_sub(window);
            (entry_wide == wide && offset < WINDOW && offset & 3 == 0)
                .then_some(offset as usize / 4)
        };
        let roots: Vec<usize> = entries.iter().filter_map(|&entry| index(entry)).collect();
        let plan = Unit::new(window, source.words.to_vec(), &roots);
        self.counts.compiled_instructions += plan
            .as_ref()
            .map_or(0, |plan| plan.blocks.iter().map(|block| block.length as u64).sum());
        let Some(plan) = plan else {
            // No block at any entry: each leaves for the interpreter.
            let empty =
                Unit { window, words: Vec::new(), blocks: Vec::new(), by_start: HashMap::new() };
            let entries: Vec<(u64, Option<usize>)> =
                entries.iter().map(|&entry| (entry, None)).collect();
            return build::unit(emit, &empty, wide, &[], &entries);
        };
        let owners: Vec<Vec<(usize, u64)>> = plan
            .blocks
            .iter()
            .map(|block| {
                block
                    .lines
                    .iter()
                    .map(|&line| {
                        let physical = window + 32 * line as u32;
                        let words: [u32; 8] =
                            source.words[8 * line..8 * line + 8].try_into().unwrap_or([0; 8]);
                        ((physical >> 5 & 511) as usize, self.owners.of(physical, words))
                    })
                    .collect()
            })
            .collect();
        let entries: Vec<(u64, Option<usize>)> = entries
            .iter()
            .map(|&entry| (entry, index(entry).and_then(|at| plan.by_start.get(&at).copied())))
            .collect();
        build::unit(emit, &plan, wide, &owners, &entries)
    }
}

impl<B: Bus> OnHost<B> for Front {
    fn call(number: usize) -> CallFn<Self, B> {
        match number as u32 {
            CALL_BRANCHED_BACK => branched_back::<B>,
            _ => step::<B>,
        }
    }

    fn regions(state: &mut Vr4300, _: &mut B) -> [RawRegion; REGIONS] {
        let caches = state.cache_arrays();
        let mut regions = [RawRegion::none(); REGIONS];
        let mut put = |at: n64_jit::RegionId, words: &mut [u32]| {
            regions[at.0 as usize] = RawRegion::of_words(words).unwrap_or(RawRegion::none());
        };
        put(build::DATA_WORDS, caches.data_words);
        put(build::DATA_TAGS, caches.data_tags);
        put(build::CODE_WORDS, caches.code_words);
        put(build::CODE_TAGS, caches.code_tags);
        regions
    }

    /// When the time has reached the processor's limit, it first looks at everything as the interpreter's run does
    /// ([`Vr4300::block_attend`]); if the processor has reached the end of its run then, the run of `n64-jit` ends after this
    /// ([`FrontEnd::after_step`]).
    fn interpret(&mut self, state: &mut Vr4300, host: &mut B) {
        let note = state.take_exit_note();
        let why = match state.why_no_entry() {
            0 if note != 0 => 5,
            0 => 0,
            why => usize::from(why),
        };
        self.counts.interpreted[why] += 1;
        if let Some(reason) = Reason::of(note) {
            self.counts.reasons[reason as usize - 1] += 1;
            let word = state.current_word();
            match reason {
                Reason::NotCompiled | Reason::Slot => {
                    let kind = Kind::of(word);
                    let at = Kind::ALL.iter().position(|&other| other == kind).unwrap_or(0);
                    self.counts.kinds[at] += 1;
                }
                Reason::SlowPath => {
                    let at = match classify(word) {
                        Op::Alu => 0,
                        Op::Load(..) => 1,
                        Op::Store(_) => 2,
                        _ => 3,
                    };
                    self.counts.slow[at] += 1;
                }
                Reason::Words | Reason::NoBlock | Reason::NearLimit => {}
            }
        }
        if state.now() >= state.limit() && !state.block_attend(host, self.until) {
            self.ended = true;
            return;
        }
        let count = state.instructions();
        state.block_step(host);
        self.counts.interpreted_instructions += state.instructions() - count;
        self.counts.interpreted_steps += 1;
    }

    /// The run ends where the processor's does, which its step finds.
    fn after_step(&mut self, _: &Vr4300, _: &B, limit: u64) -> Option<u64> {
        (!std::mem::take(&mut self.ended)).then_some(limit)
    }

    /// The interpreter from `before`, step by step until it has run as many instructions as compiled code did, with a bus that only has
    /// the stop and the pins: compiled code never uses the bus, so the interpreter may not either.
    fn compare(
        &mut self,
        before: &Vr4300,
        after: &Vr4300,
        host: &mut B,
        _: u64,
    ) -> Result<(), String> {
        let mut reference = before.clone();
        let mut probe = Probe { stop: host.stop_at(), pins: host.interrupts(), used: None };
        let mut steps = 0;
        while reference.instructions() < after.instructions() && steps < 100_000 {
            reference.block_step(&mut probe);
            steps += 1;
        }
        let differences = reference.differences(after);
        if probe.used.is_some() || !differences.is_empty() {
            return Err(format!(
                "lockstep: from {:X} at cycle {} ({} steps): the interpreter used the bus: {:?}\n{differences}",
                before.pc(),
                before.now(),
                steps,
                probe.used
            ));
        }
        Ok(())
    }
}

/// A bus with only a stop and pins, which notes any other call.
struct Probe {
    stop: u64,
    pins: u8,
    used: Option<String>,
}

impl Probe {
    fn note(&mut self, what: String) {
        self.used.get_or_insert(what);
    }
}

impl Bus for Probe {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        self.note(format!("read {address:X} {size:?} at {at}"));
        (0, NO_ANSWER)
    }
    fn write(&mut self, at: u64, address: u32, size: Size, _: u64) -> u32 {
        self.note(format!("write {address:X} {size:?} at {at}"));
        1
    }
    fn write_masked(&mut self, at: u64, address: u32, _: u64, _: u8) -> u32 {
        self.note(format!("masked write {address:X} at {at}"));
        1
    }
    fn read_line(&mut self, at: u64, address: u32, _: &mut [u32]) -> u32 {
        self.note(format!("line read {address:X} at {at}"));
        NO_ANSWER
    }
    fn write_line(&mut self, at: u64, address: u32, _: &[u32; 4]) -> u32 {
        self.note(format!("line write {address:X} at {at}"));
        1
    }
    fn stop_at(&self) -> u64 {
        self.stop
    }
    fn interrupts(&self) -> u8 {
        self.pins
    }
}
