//! **The RSP's front end on `n64-jit`** ([`Front`]), and what runs it in the RSP ([`RspJit`], the [`Recompiler`] that `n64-rsp` asks).
//!
//! # The design (`n64-bench/modern/PLAN.md`, part 4)
//! - **One unit per microcode:** its [`Source`] is all of IMEM's words, compared in full when IMEM may have changed
//!   ([`Rsp::code_epoch`]). A microcode that comes back finds its unit again.
//! - **Entered by key** ([`crate::key`]: the program counter and the whole pipeline). A unit has entries only where a run started or
//!   came back from the interpreter; **a key that it does not have is added, and the unit is made again with all of its entries.**
//! - **It leaves only** at the limit, before a step that is the interpreter's (a call of the bus, or what halts: [`crate::plan`]), or for a
//!   jump to a place that it does not have. The interpreter runs the steps there, with the console, and then calls this again.
//!
//! # The dispatcher here is a stand-in
//! `n64-jit`'s [`n64_jit::Jit::run`], code cache, directory and hot list are signatures that another agent fills now, so this has its
//! own, small ones, with [`Engine::enter`] and `n64-jit`'s [`Counts`]. It keeps their meanings, so that it can move to `Jit` when that is
//! there.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use n64_jit::{
    CallStats, Calls, Check, Counts, Emit, Engine, Error, FrontEnd, REGIONS, RawRegion, Settings,
    Source, Stop, Unit,
};
use n64_rsp::recompile::Recompiler;
use n64_rsp::transfer::Memory;
use n64_rsp::{Bus, Rsp};

use crate::{build, calls, key, plan};

/// The front end: what `n64-jit` needs to know of the RSP.
pub struct Front {
    calls: Calls<Front>,
}

impl Default for Front {
    fn default() -> Self {
        Self { calls: Calls::new(&calls::table()) }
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
        let _ = write!(what, " pc {:03x}/{:03x}/{} != {:03x}/{:03x}/{}", want.scalar.pc, want.scalar.next_pc, want.scalar.delay, have.scalar.pc, have.scalar.next_pc, have.scalar.delay);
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
        if (a.divide_in, a.divide_out, a.divide_double) != (b.divide_in, b.divide_out, b.divide_double) {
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
    type Host = ();
    const REGIONS: usize = 1;
    const NAME: [u8; 4] = *b"RSP ";

    fn key(state: &Rsp) -> u64 {
        key::of(state).unwrap_or(key::NONE)
    }

    fn now(state: &Rsp) -> u64 {
        state.clock
    }

    fn spend(state: &mut Rsp, cycles: u64) {
        state.clock += cycles;
    }

    fn regions(state: &mut Rsp, (): &mut ()) -> [RawRegion; REGIONS] {
        let mut regions = [RawRegion::none(); REGIONS];
        // DMEM is 4096 bytes, a power of two, so this is always a region.
        if let Some(dmem) = RawRegion::of(&mut state.dmem[..]) {
            regions[0] = dmem;
        }
        regions
    }

    fn source(&mut self, state: &Rsp, (): &(), _: u64) -> Option<Source> {
        Some(source_of(&state.imem))
    }

    fn entries(&mut self, _: &Source, wanted: u64) -> Vec<u64> {
        vec![wanted]
    }

    fn build(&mut self, source: &Source, entries: &[u64], emit: &mut Emit<'_>) -> Result<(), Error> {
        let plan = plan::unit(&imem_of(source), entries);
        build::unit(&plan, entries, emit)
    }

    /// One step, if it calls no bus: this front end has no console ([`FrontEnd::Host`] is `()`), so the interpreter's steps that call
    /// it are run by `n64-rsp` itself, around compiled code.
    fn interpret(&mut self, state: &mut Rsp, (): &mut ()) {
        let mut refuse = Refuse::default();
        state.run_to_call(state.clock, &mut refuse);
    }

    fn calls(&self) -> &Calls<Self> {
        &self.calls
    }

    /// **The lockstep check:** the interpreter runs the same cycles from `before` (with each round of a loop that waits run, as compiled code
    /// does in lockstep), and all of the state has to be the same, with the count for loops that wait moved on or not alike.
    fn compare(&mut self, before: &Rsp, after: &Rsp, (): &mut (), cycles: u64) -> Result<(), String> {
        if cycles == 0 {
            return Ok(());
        }
        let mut reference = before.clone();
        reference.set_exact_waits(true);
        let mut refuse = Refuse::default();
        reference.run_to(before.clock + cycles - 1, &mut refuse);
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
            Err(format!("from {pc:03x} at {} for {cycles} cycles:{why}", before.clock))
        }
    }
}

/// What can be chosen for [`RspJit`]: developers' settings, which change the speed and never what comes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// [`Check::Lockstep`]: every node leaves at its end, and is compared with the interpreter ([`FrontEnd::compare`]). Loops that wait run
    /// each round then. Slow.
    pub check: Check,
    /// Cranelift checks each unit's IR.
    pub verify: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { check: Check::Off, verify: false }
    }
}

/// An entry of a unit: its number, and [`plan::Node::before_last`] of its node.
#[derive(Clone, Copy, Debug)]
struct Entry {
    number: u32,
    before_last: u32,
}

/// What is kept for one microcode.
struct Microcode {
    source: Source,
    imem: Box<Memory>,
    /// The keys of its unit's entries, in their order, and those that wait to be added.
    keys: Vec<u64>,
    unit: Option<Unit>,
    entries: HashMap<u64, Entry>,
    /// Every node of the unit, by key, with its [`plan::Node::before_last`].
    nodes: HashMap<u64, u32>,
    /// The keys whose first step is the interpreter's.
    interpreter: HashSet<u64>,
}

/// More counters than [`Counts`] has, for the RSP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct More {
    /// The calls of `n64-rsp`'s `run_to` (and the others) while a program ran, with the cycles that each ran: how the console calls the
    /// RSP.
    pub calls: CallStats,
    /// Calls of [`Recompiler::run`] from `n64-rsp`.
    pub asked: u64,
    /// The program was in a delay slot or at a place without a key.
    pub no_key: u64,
    /// The next step was the interpreter's (a call of the bus, or what halts).
    pub interpreter: u64,
    /// Too little time was left for the next node: the interpreter ran its steps.
    pub short: u64,
    /// Microcodes that were seen.
    pub microcodes: u64,
    /// Entries that were added to a unit that was already made.
    pub entries_added: u64,
    /// Units that were left at a contact by a call ([`calls::ARRIVE`]).
    pub stopped_in_slot: u64,
}

/// **The RSP's recompiler,** which `n64-rsp` runs between the steps that call the console ([`Rsp::set_recompiler`]).
pub struct RspJit {
    front: Front,
    engine: Engine,
    options: Options,
    microcodes: Vec<Microcode>,
    by_bucket: HashMap<u64, Vec<usize>>,
    current: Option<usize>,
    epoch: Option<u64>,
    counts: Counts,
    more: More,
    /// Why it stopped: a difference that lockstep found, or a fault. Then it runs nothing more.
    failed: Option<String>,
}

impl std::fmt::Debug for RspJit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RspJit").field("counts", &self.counts).field("more", &self.more).finish_non_exhaustive()
    }
}

impl RspJit {
    /// A recompiler with no units.
    ///
    /// # Errors
    /// Cranelift does not support the host, or there is no memory that can be run.
    pub fn new(options: Options) -> Result<Self, Error> {
        let settings = Settings { verify: options.verify, ..Settings::default() };
        Ok(Self {
            front: Front::default(),
            engine: Engine::new(settings)?,
            options,
            microcodes: Vec::new(),
            by_bucket: HashMap::new(),
            current: None,
            epoch: None,
            counts: Counts::default(),
            more: More::default(),
            failed: None,
        })
    }

    /// What it did, in `n64-jit`'s counters.
    #[must_use]
    pub fn counts(&self) -> Counts {
        Counts { code_bytes: self.engine.code_bytes() as u64, ..self.counts }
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

    /// Finds the microcode that is in IMEM now, by all of its words.
    fn find(&mut self, rsp: &Rsp) {
        let source = source_of(&rsp.imem);
        let bucket = source.bucket();
        let found = self.by_bucket.get(&bucket).and_then(|candidates| {
            candidates.iter().copied().find(|&n| self.microcodes[n].source == source)
        });
        let index = found.unwrap_or_else(|| {
            let imem = Box::new(*rsp.imem);
            self.microcodes.push(Microcode {
                source,
                imem,
                keys: Vec::new(),
                unit: None,
                entries: HashMap::new(),
                nodes: HashMap::new(),
                interpreter: HashSet::new(),
            });
            self.more.microcodes += 1;
            let index = self.microcodes.len() - 1;
            self.by_bucket.entry(bucket).or_default().push(index);
            index
        });
        if found.is_some() && self.current != Some(index) && self.microcodes[index].unit.is_some() {
            self.counts.found_again += 1;
        }
        self.current = Some(index);
    }

    /// Makes the microcode's unit again, with all of its keys as entries (in lockstep, every node is one).
    fn compile(&mut self, index: usize) -> Result<(), Error> {
        let started = std::time::Instant::now();
        let lockstep = self.options.check == Check::Lockstep;
        let microcode = &mut self.microcodes[index];
        let plan = plan::unit(&microcode.imem, &microcode.keys);
        let entries: Vec<u64> = if lockstep {
            plan.nodes.iter().map(|node| node.key).collect()
        } else {
            microcode.keys.iter().copied().filter(|key| plan.by_key.contains_key(key)).collect()
        };
        let unit = self.engine.compile::<Front>(
            u32::try_from(entries.len()).unwrap_or(u32::MAX),
            lockstep,
            |emit| build::unit(&plan, &entries, emit),
        )?;
        microcode.unit = Some(unit);
        microcode.entries = entries
            .iter()
            .enumerate()
            .map(|(number, &key)| {
                let before_last = plan.nodes[plan.by_key[&key]].before_last();
                (key, Entry { number: number as u32, before_last })
            })
            .collect();
        microcode.nodes = plan.nodes.iter().map(|node| (node.key, node.before_last())).collect();
        microcode.interpreter.extend(plan.interpreter.iter().copied());
        self.counts.compiled_in_play += 1;
        self.counts.compile_nanos += started.elapsed().as_nanos() as u64;
        Ok(())
    }

    /// The entry for a key that the unit does not have: none if the interpreter runs there, or the unit made again with it.
    fn miss(&mut self, index: usize, key: u64, left: u64) -> Option<Entry> {
        let microcode = &mut self.microcodes[index];
        if microcode.interpreter.contains(&key) {
            self.more.interpreter += 1;
            return None;
        }
        // A node of the unit that is no entry: it was only left for the time.
        if let Some(&before_last) = microcode.nodes.get(&key)
            && left <= u64::from(before_last)
        {
            self.more.short += 1;
            return None;
        }
        if plan::node(&microcode.imem, key).is_none() {
            microcode.interpreter.insert(key);
            self.more.interpreter += 1;
            return None;
        }
        if microcode.unit.is_some() {
            self.more.entries_added += 1;
        }
        microcode.keys.push(key);
        if let Err(error) = self.compile(index) {
            self.failed = Some(format!("compiling: {error}"));
            return None;
        }
        self.microcodes[index].entries.get(&key).copied()
    }

    /// The text of [`Recompiler::report`].
    fn text(&self) -> String {
        let counts = self.counts();
        let more = self.more;
        let mut text = String::new();
        let histogram = |stats: &CallStats| {
            stats
                .by_length
                .iter()
                .enumerate()
                .filter(|&(_, &n)| n > 0)
                .map(|(bucket, n)| format!("<2^{bucket}:{n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = writeln!(
            text,
            "rsp_jit calls {} cycles {} per_call {:.1} [{}]",
            more.calls.calls,
            more.calls.cycles,
            more.calls.mean(),
            histogram(&more.calls)
        );
        let _ = writeln!(
            text,
            "rsp_jit runs {} compiled_cycles {} per_run {:.1} entered {} [{}]",
            counts.runs,
            counts.compiled_cycles,
            counts.run_cycles.mean(),
            counts.entries,
            histogram(&counts.run_cycles)
        );
        let _ = writeln!(
            text,
            "rsp_jit interpreted_cycles {} asked {} no_key {} interpreter {} short {} stops limit {} leave {} contact {}",
            more.calls.cycles.saturating_sub(counts.compiled_cycles),
            more.asked,
            more.no_key,
            more.interpreter,
            more.short,
            counts.stops[Stop::Limit as usize],
            counts.stops[Stop::Leave as usize],
            counts.stops[Stop::Contact as usize],
        );
        let _ = writeln!(
            text,
            "rsp_jit microcodes {} units_compiled {} entries_added {} found_again {} compile_ms {:.1} code_bytes {} compared {}",
            more.microcodes,
            counts.compiled_in_play,
            more.entries_added,
            counts.found_again,
            counts.compile_nanos as f64 / 1e6,
            counts.code_bytes,
            counts.compared,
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
        let lockstep = self.options.check == Check::Lockstep;
        if lockstep {
            rsp.set_exact_waits(true);
        }
        if self.epoch != Some(rsp.code_epoch()) {
            self.find(rsp);
            self.epoch = Some(rsp.code_epoch());
        }
        let Some(index) = self.current else { return false };
        let start = rsp.clock;
        let mut ran = false;
        while rsp.clock < limit {
            let Some(key) = key::of(rsp) else {
                self.more.no_key += 1;
                break;
            };
            let left = limit - rsp.clock;
            let entry = match self.microcodes[index].entries.get(&key) {
                Some(&entry) => entry,
                None => match self.miss(index, key, left) {
                    Some(entry) => entry,
                    None => break,
                },
            };
            if left <= u64::from(entry.before_last) {
                self.more.short += 1;
                break;
            }
            let Some(unit) = self.microcodes[index].unit else { break };
            let before = lockstep.then(|| rsp.clone());
            let calls = self.front.calls();
            let exit = self.engine.enter::<Front>(
                unit,
                entry.number,
                rsp,
                &mut (),
                calls,
                i64::try_from(left).unwrap_or(i64::MAX),
            );
            rsp.clock += exit.cycles;
            if exit.stop == Stop::Contact {
                self.more.stopped_in_slot += 1;
            } else {
                key::place(rsp, exit.next);
            }
            self.counts.entries += 1;
            self.counts.compiled_cycles += exit.cycles;
            self.counts.stops[exit.stop as usize] += 1;
            if let Some(before) = before {
                self.counts.compared += 1;
                if let Err(why) = self.front.compare(&before, rsp, &mut (), exit.cycles) {
                    self.failed = Some(format!("lockstep: {why}"));
                    break;
                }
            }
            ran |= exit.cycles > 0;
            if exit.stop != Stop::Leave || exit.cycles == 0 {
                break;
            }
        }
        if ran {
            self.counts.runs += 1;
            self.counts.run_cycles.add(rsp.clock - start);
        } else {
            self.counts.fallbacks += 1;
        }
        ran
    }

    fn called(&mut self, cycles: u64) {
        self.more.calls.add(cycles);
    }

    fn report(&self) -> String {
        self.text()
    }
}
