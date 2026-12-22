//! **What a front end uses:** the dispatcher, which goes from unit to unit until the limit or a contact, the units by their contents, the
//! list of hot code, and the counters.
//!
//! The scheduler calls [`Jit::run`] once per real event, with the time of the next interaction as the limit. Inside, units are entered and
//! left without returning to the scheduler: a [`Stop::Leave`] looks the next key up and goes on, a [`Stop::Fallback`] lets the interpreter
//! do one step and goes on, and only [`Stop::Limit`] and [`Stop::Contact`] return.
//!
//! # The flow of a run
//! At each key, the [`Directory`] says what to do: enter a unit at an entry, let the interpreter do one step (a key without a unit), or
//! ask the front end for the key's [`Source`]. A source is looked for in the [`CodeCache`] by its words; when no unit has it, one is
//! compiled (unless compiling during play is off), and when there is no source, the interpreter runs the key. A key that the interpreter
//! runs is asked about again only after 16 visits, then 32, and so on up to 4096, so that a key without a unit
//! costs a look in the directory and no more, and words that come later (a unit of the hot list whose microcode was loaded) are still found.
//!
//! - **The limit:** a run ends when the state's time is at the limit or past it. A call into Rust can bring the limit earlier
//!   ([`Call::stop_within`](crate::Call::stop_within)), and that holds for the rest of the run. A unit that stopped with [`Stop::Limit`]
//!   before the limit (its next block would have passed it: [`Emit::begin_block`]) leaves the rest to the interpreter, step by step. After
//!   each step of the interpreter, [`OnHost::after_step`] can bring the limit earlier or end the run.
//! - **A unit grows by pieces:** at a key that no unit of its source has an entry for, a new unit is made beside the others
//!   ([`FrontEnd::entries_beside`], [`FrontEnd::build_beside`]), so that only new code is compiled; going from one piece to another is a
//!   [`Stop::Leave`] inside the run. The hot list keeps one unit for each source, with the keys of all of its pieces.
//! - **After each exit,** [`FrontEnd::place`] can write the key where the run goes on, so that compiled code need not.
//! - **A unit that found its words changed** ([`Stop::Changed`]) is entered again at once when the front end finds them the same
//!   ([`FrontEnd::recheck`]); otherwise its key is dropped and found again by its words. When a unit is made or found, the directory
//!   learns all of its entries.
//! - **Lockstep** ([`Check::Lockstep`]): units are made so that each block leaves, the state is copied before each entry, and
//!   [`OnHost::compare`] is called after each exit with that copy. A difference ends the run with [`RunEnd::Differs`].
//! - **Nothing on the hot path allocates or hashes:** a key that the direct table has costs one multiplication and one comparison, and the
//!   interpreter's steps at keys without a unit count down a number in that table. Only a key that is new, or asked about again, reaches
//!   the map, the front end's source, the cache and the compiler.

use std::collections::{HashMap, VecDeque};

use crate::cache::{CodeCache, Directory, Looked, Source, UnitId};
use crate::calls::{CallFn, Slots};
use crate::counts::Counts;
use crate::emit::Emit;
use crate::engine::{Engine, Error, Settings, Unit};
use crate::frame::{REGIONS, RawRegion, Stop};
use crate::hot::HotList;
use crate::worker::Worker;

/// **One processor that is recompiled,** such as the RSP's front end in `n64-rsp-jit`. See the crate's docs. What does not depend on
/// the host is here; what does is in [`OnHost`], once for each type of host that the front end runs on, so that one [`Jit`] and its units
/// serve all of them.
pub trait FrontEnd: Sized {
    /// The guest state that compiled code reads and writes by offsets: the interpreter's own processor type, so that the interpreter and
    /// compiled code share it. **Its key is current after each exit,** where the exit says: compiled code writes it, or
    /// [`FrontEnd::place`] does. It is copied before each entry in lockstep ([`Check::Lockstep`]).
    type State: Clone;
    /// How many regions it uses (at most 4).
    const REGIONS: usize;
    /// **The sizes of the regions in bytes, if they never change and no call into Rust moves a region** (`None`, the default: units read
    /// where each is, and its size, again after each call). Then units have the sizes in their code and read once where the regions are.
    /// Both are checked, at each entry and after each call, and another region ends the program with a panic. Each is a power of two.
    const FIXED: Option<&'static [u32]> = None;
    /// **How many calls into Rust its units make:** [`Emit::call`] refuses a number that is not below it, and [`OnHost::call`] gives each.
    const CALL_COUNT: usize;
    /// Its name in a [`HotList`].
    const NAME: [u8; 4];
    /// **Whether an exit's key is always the key that [`FrontEnd::key`] gives after it** (after [`FrontEnd::place`]): then the dispatcher
    /// takes it, and does not ask for the key again after an exit. The default, `false`, asks: as for a processor whose key is a
    /// place where no unit may start ([`FrontEnd::key`] gives another key there) after some exits.
    ///
    /// **With it, a unit that leaves for a key of another unit is followed by that one at once** ([`Stop::Leave`]), and [`FrontEnd::place`] and
    /// [`FrontEnd::spend`] are called only after the last of them, with its key and the cycles of all: so units may not read from the state
    /// what [`FrontEnd::place`] writes, and a call into Rust has the time from [`Call::spent`](crate::Call::spent), as within one unit.
    const EXIT_IS_KEY: bool = false;

    /// **The key of where the state is now:** an address with the bits of the mode it runs in, so that one key is one place to enter a
    /// unit.
    fn key(state: &Self::State) -> u64;

    /// The guest's time now, in its own cycles.
    fn now(state: &Self::State) -> u64;

    /// Adds cycles that compiled code spent to the state's time ([`Exit::cycles`](crate::Exit::cycles)).
    fn spend(state: &mut Self::State, cycles: u64);

    /// **Makes the state's key `next`, after a unit left there** ([`Exit::next`](crate::Exit::next)), before anything else looks at the
    /// state, so that compiled code does not have to write it at each block's end. The default does nothing: compiled code writes it.
    fn place(state: &mut Self::State, next: u64) {
        let _ = (state, next);
    }

    /// **What a unit at `key` would be made of now,** if one can be made: the words that the console has there (IMEM, or the instruction
    /// cache's lines). `None` keeps that key in the interpreter. It may mark in the state what it checked (a front end for the processor
    /// could give the lines that it compared a number of its own).
    fn source(&mut self, state: &mut Self::State, key: u64) -> Option<Source>;

    /// The keys where a unit made from `source` can be entered, in the order of its entries, **with `wanted` among them.** The unit's
    /// function is made with as many entries. A unit can be made with the keys of several calls together (for several wanted keys, as the
    /// hot list has them), and [`FrontEnd::build`] has to make each of them. **The directory learns all of them** when the unit is made or
    /// found again, so each entry has to check its words, as the crate's docs say.
    fn entries(&mut self, source: &Source, wanted: u64) -> Vec<u64>;

    /// **The entries of a piece of a unit:** asked in place of [`FrontEnd::entries`] when units of the same `source` have entries at the
    /// keys `known` already (never empty), and a new one is made for `wanted` beside them (a unit grows by pieces, so that only the new code is compiled).
    /// The default ignores `known`.
    fn entries_beside(&mut self, source: &Source, wanted: u64, known: &[u64]) -> Vec<u64> {
        let _ = known;
        self.entries(source, wanted)
    }

    /// **Emits a unit's function** for `source`, with an entry at each key of `entries`. It uses only [`Emit`]'s helpers to reach memory.
    ///
    /// # Errors
    /// A part of the source that it cannot compile ends the unit there by itself (with a fallback); an error is for a fault of its own.
    fn build(&mut self, source: &Source, entries: &[u64], emit: &mut Emit<'_>)
    -> Result<(), Error>;

    /// **Emits a piece of a unit,** in place of [`FrontEnd::build`], beside the units of the same `source` that have entries at the keys
    /// `known` (never empty): code that goes on at such
    /// a key can leave for it ([`Stop::Leave`]), and the dispatcher goes there without returning, so that it need not be compiled again.
    /// The default is [`FrontEnd::build`].
    ///
    /// # Errors
    /// As [`FrontEnd::build`].
    fn build_beside(
        &mut self,
        source: &Source,
        entries: &[u64],
        known: &[u64],
        emit: &mut Emit<'_>,
    ) -> Result<(), Error> {
        let _ = known;
        self.build(source, entries, emit)
    }

    /// **A unit found its words changed at `key`** ([`Stop::Changed`]): this compares them with its `source` again, and says whether the
    /// unit can be entered there now (as when a line was filled again with the same words, and only the front end's mark of it was lost).
    /// `true`: the unit is entered at `key` at once, without the directory or the cache, if it has an entry there; only once in a row at the
    /// same key without cycles in between. `false`, the default: the key is dropped and found again by its words, after a step of the
    /// interpreter.
    fn recheck(&mut self, state: &mut Self::State, key: u64, source: &Source) -> bool {
        let _ = (state, key, source);
        false
    }

    /// **A unit left with a note** ([`Exit::note`](crate::Exit::note), not 0), for the front end's counters. The default does nothing.
    fn noted(&mut self, stop: Stop, note: u32) {
        let _ = (stop, note);
    }
}

/// **A front end on a host of type `H`:** the rest of the console, which the interpreter and the calls into Rust use (the bus, or a bus
/// that holds the pins while the processor waits). A front end can run on several types of host with one [`Jit`]: the units' code is the
/// same, and only the table of calls is made for each.
pub trait OnHost<H: ?Sized>: FrontEnd {
    /// **The call into Rust of this number** in [`Emit::call`], below [`FrontEnd::CALL_COUNT`]: the same calls by the same numbers on every
    /// host. It is asked at each run, whose table of calls it makes, so it should only pick a function.
    fn call(number: usize) -> CallFn<Self, H>;

    /// The memories that compiled code reaches, made from the state and the host. It is called at each entry and after each call into Rust,
    /// so pointers are always made from the latest references. Unused places are [`RawRegion::none`].
    fn regions(state: &mut Self::State, host: &mut H) -> [RawRegion; REGIONS];

    /// Called before interpreting after compiled code ran in this [`Jit::run`] call.
    fn before_interpret(&mut self, _state: &mut Self::State) {}

    /// Optional fast path for [`Stop::Limit`]: runs the interpreter up to `limit` in one call instead of one step at a time.
    /// Returns `Some(true)` if the limit was reached, `Some(false)` if stopped early for contact/halt, or `None` to use the
    /// default step-by-step loop.
    fn finish_limit(
        &mut self,
        _state: &mut Self::State,
        _host: &mut H,
        _limit: u64,
    ) -> Option<bool> {
        None
    }

    /// **One step of the interpreter,** at the state's key, for a fallback or a key without a unit. Its cycles are in the state's time.
    fn interpret(&mut self, state: &mut Self::State, host: &mut H);

    /// **After each step of the interpreter in a run:** the limit from now on, which the step can have brought earlier (it used the host,
    /// and something that the scheduler has to see now happens sooner), or `None` when the scheduler has to look now ([`RunEnd::Contact`]).
    /// It is for the interpreter what [`Call::stop_within`](crate::Call::stop_within) and [`Call::stop_now`](crate::Call::stop_now) are for
    /// compiled code. The default keeps the limit. It is called after every step, so it should be cheap.
    fn after_step(&mut self, state: &Self::State, host: &H, limit: u64) -> Option<u64> {
        let _ = (state, host);
        Some(limit)
    }

    /// For [`Check::Lockstep`]: compares what a unit did, from `before`, with what the interpreter does from there for the same cycles.
    /// It returns what differs. The default compares nothing.
    ///
    /// # Errors
    /// What differs, which ends the run ([`RunEnd::Differs`]).
    fn compare(
        &mut self,
        before: &Self::State,
        after: &Self::State,
        host: &mut H,
        cycles: u64,
    ) -> Result<(), String> {
        let _ = (before, after, host, cycles);
        Ok(())
    }
}

/// Whether compiled code is checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Check {
    /// Not checked: for play.
    #[default]
    Off,
    /// **Every block is compared with the interpreter,** which is slow: units are made to leave after each block ([`Emit::lockstep`]), and
    /// [`OnHost::compare`] is called after each.
    Lockstep,
}

/// How [`Jit::run`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEnd {
    /// The limit was reached (or passed by what the last step took).
    Limit,
    /// A call into Rust asked the scheduler to look, before the limit.
    Contact,
    /// Lockstep found a difference, which is the text.
    Differs(String),
    /// The recompiler failed (the heap is full, or a front end's fault). The state is as the interpreter left it, and the run can go on
    /// with the interpreter alone.
    Failed(Error),
}

/// The host's nanoseconds since then.
fn nanos_since(began: std::time::Instant) -> u64 {
    u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// A unit whose machine code is being made. Until it is there, the interpreter runs its keys.
struct Pending {
    id: UnitId,
    entries: u32,
    /// The directory that it was wanted in.
    directory: usize,
    /// Keys of that directory that no unit has, and that nobody was asked about meanwhile: the interpreter gets to places inside the unit's
    /// blocks, which are no entries.
    put_off: Vec<u64>,
}

/// **A recompiler for one processor of one game:** the engine, the units, the directory, the hot list and the counters. It is in no state:
/// a copy of a console gets a new one.
pub struct Jit<F: FrontEnd> {
    /// The front end.
    pub front: F,
    engine: Engine,
    cache: CodeCache,
    directories: Vec<Directory>,
    active_dir: usize,
    counts: Counts,
    check: Check,
    /// Whether units are compiled during play, or only at the start from the hot list (developers: to see the cost of each).
    compile_in_play: bool,
    /// Whether another thread makes the machine code of the units of play.
    in_background: bool,
    /// That thread, from the first such unit on.
    worker: Option<Worker>,
    /// The units that it has not made yet, in their order.
    pending: VecDeque<Pending>,
    /// Whether [`Jit::prepare`] makes pieces, as play does, instead of one whole unit for each source.
    prepare_as_pieces: bool,
    /// For each unit, by its number: the keys of its entries that were entered, or that a hot list had, for [`Jit::hot_list`].
    hot: Vec<Vec<u64>>,
}

impl<F: FrontEnd> std::fmt::Debug for Jit<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jit")
            .field("units", &self.cache.len())
            .field("counts", &self.counts)
            .finish_non_exhaustive()
    }
}

impl<F: FrontEnd> Jit<F> {
    /// A recompiler with no units.
    ///
    /// # Errors
    /// The engine could not be made ([`Engine::new`]).
    pub fn new(front: F, settings: Settings, check: Check) -> Result<Self, Error> {
        Ok(Self {
            front,
            engine: Engine::new(settings)?,
            cache: CodeCache::default(),
            directories: vec![Directory::default()],
            active_dir: 0,
            counts: Counts::default(),
            check,
            compile_in_play: true,
            in_background: false,
            worker: None,
            pending: VecDeque::new(),
            prepare_as_pieces: false,
            hot: Vec::new(),
        })
    }

    /// **Whether [`Jit::prepare`] makes pieces,** as play does, in the hot list's order, instead of one whole unit for each source (the
    /// default). Pieces take less time at the start, and run slower (`docs/hw/scheduler.md`).
    pub fn set_prepare_as_pieces(&mut self, on: bool) {
        self.prepare_as_pieces = on;
    }

    /// Whether units are made during play when a key has none. Off: only those of the hot list are made, and the interpreter runs the rest.
    pub fn set_compile_in_play(&mut self, on: bool) {
        self.compile_in_play = on;
    }

    /// **Whether another thread makes the machine code of the units that play needs** (off by default). The interpreter runs their keys until it
    /// is there, so what comes out is the same, and the game does not wait for Cranelift. When a unit is there depends on the host, and with
    /// it the counters. [`Check::Lockstep`] and [`Jit::prepare`] always wait.
    pub fn set_compile_in_background(&mut self, on: bool) {
        self.in_background = on;
    }

    /// **Runs the state up to `limit`** (the guest's time, in its own cycles) on a host of type `H`, or until a call into Rust asks the
    /// scheduler to look. It goes from unit to unit without returning, and uses the interpreter where there is none. **The result is the
    /// same as the interpreter's for the same limit,** in every state and every call to the host. The module's docs say how it goes.
    pub fn run<H: ?Sized>(&mut self, state: &mut F::State, host: &mut H, limit: u64) -> RunEnd
    where
        F: OnHost<H>,
    {
        self.run_with(&Slots::new(), state, host, limit)
    }

    /// [`Jit::run`] with a table of calls that the caller keeps.
    #[inline]
    pub fn run_with<H: ?Sized>(
        &mut self,
        slots: &Slots<F, H>,
        state: &mut F::State,
        host: &mut H,
        limit: u64,
    ) -> RunEnd
    where
        F: OnHost<H>,
    {
        self.counts.runs += 1;
        if !self.pending.is_empty()
            && let Err(error) = self.collect(false)
        {
            return RunEnd::Failed(error);
        }
        let began = F::now(state);
        let end = match self.check {
            Check::Off => self.dispatch::<H, false>(state, host, slots, limit),
            Check::Lockstep => self.dispatch::<H, true>(state, host, slots, limit),
        };
        self.counts.run_cycles.add(F::now(state).saturating_sub(began));
        end
    }

    /// The loop of [`Jit::run`]. `LOCKSTEP` is whether each block is compared ([`Check::Lockstep`]), which copies the state.
    #[allow(clippy::too_many_lines)]
    #[inline(never)]
    fn dispatch<H: ?Sized, const LOCKSTEP: bool>(
        &mut self,
        state: &mut F::State,
        host: &mut H,
        slots: &Slots<F, H>,
        mut limit: u64,
    ) -> RunEnd
    where
        F: OnHost<H>,
    {
        // A key where a unit was entered again after a recheck, until cycles are spent
        let mut rechecked = None;
        // The key after an exit, for a front end whose exits always give it (`FrontEnd::EXIT_IS_KEY`), so that it is not asked again
        let mut known = None;
        // Whether compiled code ran since the last interpreter step in this run
        let mut compiled_ran = false;
        loop {
            let now = F::now(state);
            if now >= limit {
                return RunEnd::Limit;
            }
            let key = match known.take() {
                Some(key) => key,
                None => F::key(state),
            };
            let (id, entry) = match self.directories[self.active_dir].look(key) {
                Looked::Unit(id, entry) => (id, entry),
                Looked::Interpret => {
                    self.counts.not_compiled += 1;
                    if compiled_ran {
                        self.front.before_interpret(state);
                        compiled_ran = false;
                    }
                    match self.step(state, host, limit) {
                        Some(earlier) => limit = earlier,
                        None => return RunEnd::Contact,
                    }
                    continue;
                }
                Looked::Unknown => match self.resolve(key, state) {
                    Ok(Some(found)) => found,
                    Ok(None) => {
                        self.counts.not_compiled += 1;
                        if compiled_ran {
                            self.front.before_interpret(state);
                            compiled_ran = false;
                        }
                        match self.step(state, host, limit) {
                            Some(earlier) => limit = earlier,
                            None => return RunEnd::Contact,
                        }
                        continue;
                    }
                    Err(error) => return RunEnd::Failed(error),
                },
            };
            let Some(&unit) = self.cache.codes.get(id.0 as usize) else {
                // The directory only has units of this cache
                self.directories[self.active_dir].remove(key);
                continue;
            };
            self.counts.entries += 1;
            let before = LOCKSTEP.then(|| Box::new(state.clone()));
            let left = i64::try_from(limit - now).unwrap_or(i64::MAX);
            // From unit to unit in one frame, where exits give the key and each unit does not have to be compared.
            let (directory, codes) = (&self.directories[self.active_dir], &self.cache.codes);
            let chained = F::EXIT_IS_KEY && !LOCKSTEP;
            let last = std::cell::Cell::new(id);
            let (exit, moved, followed) =
                self.engine.enter_chain::<F, H>(unit, entry, state, host, slots, left, |key| {
                    if !chained {
                        return None;
                    }
                    let (unit, entry) = directory.peek(key)?;
                    let code = codes.get(unit as usize)?;
                    last.set(UnitId(unit));
                    Some((code, entry))
                });
            // The unit that stopped
            let id = last.get();
            self.counts.entries += followed;
            self.counts.followed += followed;
            self.counts.stops[Stop::Leave as usize] += followed;
            F::place(state, exit.next);
            F::spend(state, exit.cycles);
            compiled_ran = true;
            self.counts.compiled_cycles += exit.cycles;
            self.counts.stops[exit.stop as usize] += 1;
            if exit.note != 0 {
                self.front.noted(exit.stop, exit.note);
            }
            limit = limit.saturating_sub(moved);
            if exit.cycles > 0 {
                rechecked = None;
            }
            if let Some(before) = before {
                self.counts.compared += 1;
                if let Err(why) = self.front.compare(&before, state, host, exit.cycles) {
                    return RunEnd::Differs(why);
                }
            }
            match exit.stop {
                Stop::Leave => known = F::EXIT_IS_KEY.then_some(exit.next),
                Stop::Contact => return RunEnd::Contact,
                Stop::Limit => {
                    if compiled_ran {
                        self.front.before_interpret(state);
                    }
                    return self.finish(state, host, limit);
                }
                Stop::Changed
                    if rechecked != Some(exit.next) && self.recheck(id, exit.next, state) =>
                {
                    rechecked = Some(exit.next);
                    known = F::EXIT_IS_KEY.then_some(exit.next);
                }
                Stop::Fallback | Stop::Changed => {
                    if exit.stop == Stop::Changed {
                        // Not entered there again until its words are found again; this step goes on at once
                        self.directories[self.active_dir].remove(exit.next);
                        self.counts.not_compiled += 1;
                    } else {
                        self.counts.fallbacks += 1;
                    }
                    if compiled_ran {
                        self.front.before_interpret(state);
                        compiled_ran = false;
                    }
                    match self.step(state, host, limit) {
                        Some(earlier) => limit = earlier,
                        None => return RunEnd::Contact,
                    }
                }
            }
        }
    }

    /// **After a [`Stop::Changed`] at `key` of unit `id`:** whether the front end found its words again ([`FrontEnd::recheck`]) and the
    /// unit has an entry there; then the key enters it.
    #[cold]
    #[inline(never)]
    fn recheck(&mut self, id: UnitId, key: u64, state: &mut F::State) -> bool {
        let Some((source, _, keys)) = self.cache.units.get(id.0 as usize) else { return false };
        let Some(entry) = keys.iter().position(|&other| other == key) else { return false };
        if !self.front.recheck(state, key, source) {
            return false;
        }
        self.counts.rechecked += 1;
        self.directories[self.active_dir].set(key, id, u32::try_from(entry).unwrap_or(u32::MAX));
        true
    }

    /// **One step of the interpreter,** counted, and the limit after it ([`OnHost::after_step`]).
    #[inline]
    fn step<H: ?Sized>(&mut self, state: &mut F::State, host: &mut H, limit: u64) -> Option<u64>
    where
        F: OnHost<H>,
    {
        let before = F::now(state);
        self.front.interpret(state, host);
        self.counts.interpreted_cycles += F::now(state).saturating_sub(before);
        self.front.after_step(state, host, limit).map(|earlier| earlier.min(limit))
    }

    /// After a unit stopped with [`Stop::Limit`]: the interpreter runs the rest up to the limit, if the unit stopped before it.
    fn finish<H: ?Sized>(&mut self, state: &mut F::State, host: &mut H, mut limit: u64) -> RunEnd
    where
        F: OnHost<H>,
    {
        if F::now(state) < limit {
            let before = F::now(state);
            if let Some(reached_limit) = self.front.finish_limit(state, host, limit) {
                self.counts.limit_steps += 1;
                self.counts.interpreted_cycles += F::now(state).saturating_sub(before);
                return if reached_limit { RunEnd::Limit } else { RunEnd::Contact };
            }
        }
        while F::now(state) < limit {
            self.counts.limit_steps += 1;
            match self.step(state, host, limit) {
                Some(earlier) => limit = earlier,
                None => return RunEnd::Contact,
            }
        }
        RunEnd::Limit
    }

    /// **What enters at a key that the directory does not know,** or that it asks about again: the unit of its source, found by its words or
    /// compiled. `None`: the interpreter runs it, and the directory says so.
    #[cold]
    #[inline(never)]
    fn resolve(&mut self, key: u64, state: &mut F::State) -> Result<Option<(UnitId, u32)>, Error> {
        if let Some(pending) =
            self.pending.iter_mut().find(|pending| pending.directory == self.active_dir)
        {
            pending.put_off.push(key);
            self.directories[self.active_dir].interpret(key);
            return Ok(None);
        }
        let Some(source) = self.front.source(state, key) else {
            self.directories[self.active_dir].interpret(key);
            return Ok(None);
        };
        // A unit of these words with an entry here, or the keys of those that have other entries: a new piece goes beside them
        let mut known = Vec::new();
        for id in self.cache.all(&source).collect::<Vec<_>>() {
            let unit_keys = &self.cache.units[id.0 as usize].2;
            if let Some(entry) = unit_keys.iter().position(|&other| other == key) {
                if self.cache.codes[id.0 as usize].is_pending() {
                    self.directories[self.active_dir].interpret(key);
                    return Ok(None);
                }
                self.counts.found_again += 1;
                self.learn(&source);
                return Ok(Some(self.enters(key, id, entry)));
            }
            merge(&mut known, unit_keys.iter().copied());
        }
        if !self.compile_in_play {
            self.directories[self.active_dir].interpret(key);
            return Ok(None);
        }
        let mut keys = Vec::new();
        let entries = if known.is_empty() {
            self.front.entries(&source, key)
        } else {
            self.front.entries_beside(&source, key, &known)
        };
        merge(&mut keys, entries);
        let Some(entry) = keys.iter().position(|&other| other == key) else {
            self.directories[self.active_dir].interpret(key);
            return Err(Error::FrontEnd(format!("the entries for key {key:#x} do not have it")));
        };
        if !known.is_empty() {
            self.counts.pieces += 1;
        }
        if self.in_background && self.check == Check::Off && self.has_worker() {
            self.directories[self.active_dir].interpret(key);
            self.compile_later(source, keys, &known, key)?;
            return Ok(None);
        }
        match self.compile(source, keys, &known, false) {
            Ok(id) => {
                let source = self.cache.units[id.0 as usize].0.clone();
                self.learn(&source);
                Ok(Some(self.enters(key, id, entry)))
            }
            Err(error) => {
                self.directories[self.active_dir].interpret(key);
                Err(error)
            }
        }
    }

    /// **The directory learns the entries of all units of a source** (all pieces of a unit) at the keys that it does not know, or that the
    /// interpreter runs: they are entered there without asking the front end for their sources, as each entry checks its words. So code
    /// that comes back (a microcode loaded again) is found again at once for all of its pieces.
    fn learn(&mut self, source: &Source) {
        let ids: Vec<UnitId> = self.cache.all(source).collect();
        for id in ids {
            let Some((_, unit, keys)) = self.cache.units.get(id.0 as usize) else { continue };
            if unit.is_pending() {
                continue;
            }
            for (entry, &key) in keys.iter().enumerate() {
                if self.directories[self.active_dir].find(key).is_none() {
                    self.directories[self.active_dir].set(
                        key,
                        id,
                        u32::try_from(entry).unwrap_or(u32::MAX),
                    );
                }
            }
        }
    }

    /// The key enters this unit's entry from now on, and it is hot.
    fn enters(&mut self, key: u64, id: UnitId, entry: usize) -> (UnitId, u32) {
        let entry = u32::try_from(entry).unwrap_or(u32::MAX);
        self.directories[self.active_dir].set(key, id, entry);
        if let Some(keys) = self.hot.get_mut(id.0 as usize)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        (id, entry)
    }

    /// **Compiles a unit** with these entries, and keeps it by its source.
    fn compile(
        &mut self,
        source: Source,
        keys: Vec<u64>,
        known: &[u64],
        at_start: bool,
    ) -> Result<UnitId, Error> {
        // The host's clock, only for the counters (see the crate's docs)
        let began = std::time::Instant::now();
        let entries =
            u32::try_from(keys.len()).map_err(|_| Error::FrontEnd("too many entries".into()))?;
        let front = &mut self.front;
        let unit = self.engine.compile::<F>(entries, self.check == Check::Lockstep, |emit| {
            if known.is_empty() {
                front.build(&source, &keys, emit)
            } else {
                front.build_beside(&source, &keys, known, emit)
            }
        })?;
        let took = nanos_since(began);
        self.counts.compile_nanos += took;
        if at_start {
            self.counts.compiled_at_start += 1;
        } else {
            self.counts.compiled_in_play += 1;
            self.held(took);
        }
        let id = self.cache.add(source, unit, keys);
        self.hot.resize(self.cache.len(), Vec::new());
        Ok(id)
    }

    /// Counts time that the game waited for a unit.
    fn held(&mut self, nanos: u64) {
        self.counts.held_nanos += nanos;
        self.counts.longest_held_nanos = self.counts.longest_held_nanos.max(nanos);
    }

    /// Whether there is a thread that compiles; it is started when there is none. Without one, the game waits for each unit.
    fn has_worker(&mut self) -> bool {
        if self.worker.is_none() {
            self.worker = Worker::new(self.engine.isa());
            self.in_background = self.worker.is_some();
        }
        self.in_background
    }

    /// **Has the other thread compile a unit** that was wanted for `key`: its IR is made here. The unit has its number and keys at once, so
    /// that no other is made with them, and its code when it is there ([`Jit::collect`]).
    fn compile_later(
        &mut self,
        source: Source,
        keys: Vec<u64>,
        known: &[u64],
        key: u64,
    ) -> Result<(), Error> {
        let began = std::time::Instant::now();
        let entries =
            u32::try_from(keys.len()).map_err(|_| Error::FrontEnd("too many entries".into()))?;
        let front = &mut self.front;
        let ir = self.engine.ir::<F>(entries, |emit| {
            if known.is_empty() {
                front.build(&source, &keys, emit)
            } else {
                front.build_beside(&source, &keys, known, emit)
            }
        })?;
        if let Some(worker) = &self.worker {
            worker.send(ir)?;
        }
        let id = self.cache.add(source, Unit::PENDING, keys);
        self.hot.resize(self.cache.len(), Vec::new());
        self.hot[id.0 as usize].push(key);
        self.pending.push_back(Pending {
            id,
            entries,
            directory: self.active_dir,
            put_off: Vec::new(),
        });
        let took = nanos_since(began);
        self.counts.compile_nanos += took;
        self.held(took);
        Ok(())
    }

    /// **Takes in the units that the other thread has made;** with `wait`, all that are pending. Their keys, and those that were put off, are
    /// looked at again when they come next.
    #[cold]
    #[inline(never)]
    fn collect(&mut self, wait: bool) -> Result<(), Error> {
        while !self.pending.is_empty() {
            let Some(worker) = &self.worker else { break };
            let Some((code, took)) = worker.next(wait)? else { break };
            let Some(pending) = self.pending.pop_front() else { break };
            let began = std::time::Instant::now();
            self.counts.compile_nanos += took;
            self.counts.compiled_in_play += 1;
            let unit = self.engine.add::<F>(pending.entries, &code?)?;
            self.cache.finish(pending.id, unit);
            let directory = &mut self.directories[pending.directory];
            let keys = &self.cache.units[pending.id.0 as usize].2;
            for &key in keys.iter().chain(&pending.put_off) {
                if directory.find(key).is_none() {
                    directory.remove(key);
                }
            }
            let took = nanos_since(began);
            self.counts.compile_nanos += took;
            self.held(took);
        }
        Ok(())
    }

    /// **Compiles the units of a hot list,** at the start, before the game runs: **one whole unit for each source** (or pieces, as play
    /// makes them: [`Jit::set_prepare_as_pieces`]), with the entries that
    /// this build's front end gives for all of its listed keys ([`FrontEnd::entries`]), so that its code is one function, and the run goes
    /// from block to block inside it. Play makes pieces instead ([`FrontEnd::entries_beside`]), as it learns the keys one by one: a hot list
    /// compiled as pieces took less than half the time at the start, and ran 900 frames of Super Mario 64 about 6 G cycles slower, with
    /// three times as many entries (`docs/hw/scheduler.md`; the owner: runtime over load time). Units whose sources are not what the console
    /// has now are still made: they are only entered where the words fit. A unit of the source that has all of those keys already is not
    /// made again.
    ///
    /// # Errors
    /// The heap is full, or a front end's fault, or the list is another front end's (then nothing is made). Units made before it stay.
    pub fn prepare(&mut self, hot: &HotList) -> Result<(), Error> {
        if hot.front_end != F::NAME {
            return Err(Error::FrontEnd("a hot list of another front end".into()));
        }
        self.collect(true)?;
        for (source, keys) in &hot.units {
            if self.prepare_as_pieces {
                self.prepare_pieces(source, keys)?;
                continue;
            }
            let mut entries = Vec::new();
            for &key in keys {
                merge(&mut entries, self.front.entries(source, key));
            }
            if entries.is_empty() {
                continue;
            }
            let id = match self.cache.find(source) {
                Some(id)
                    if keys.iter().all(|key| self.cache.units[id.0 as usize].2.contains(key)) =>
                {
                    id
                }
                _ => self.compile(source.clone(), entries, &[], true)?,
            };
            let hot_keys = &mut self.hot[id.0 as usize];
            for &key in keys {
                if !hot_keys.contains(&key) {
                    hot_keys.push(key);
                }
            }
        }
        Ok(())
    }

    /// The pieces of one source of a hot list, for its keys in their order, as play would make them.
    fn prepare_pieces(&mut self, source: &Source, keys: &[u64]) -> Result<(), Error> {
        for &key in keys {
            let mut known = Vec::new();
            let mut has = None;
            for id in self.cache.all(source) {
                let unit_keys = &self.cache.units[id.0 as usize].2;
                if unit_keys.contains(&key) {
                    has = Some(id);
                    break;
                }
                merge(&mut known, unit_keys.iter().copied());
            }
            let id = match has {
                Some(id) => id,
                None => {
                    let entries = if known.is_empty() {
                        self.front.entries(source, key)
                    } else {
                        self.front.entries_beside(source, key, &known)
                    };
                    let mut keys = Vec::new();
                    merge(&mut keys, entries);
                    if !keys.contains(&key) {
                        continue;
                    }
                    if !known.is_empty() {
                        self.counts.pieces += 1;
                    }
                    self.compile(source.clone(), keys, &known, true)?
                }
            };
            let hot_keys = &mut self.hot[id.0 as usize];
            if !hot_keys.contains(&key) {
                hot_keys.push(key);
            }
        }
        Ok(())
    }

    /// **The units that were entered,** and those of the hot list that it was prepared with, each with the keys of its entries that were
    /// used or listed: for the app to keep for this game. Units of the same source are one, with their keys together.
    #[must_use]
    pub fn hot_list(&self) -> HotList {
        let mut list = HotList { front_end: F::NAME, units: Vec::new() };
        let mut by_source: HashMap<&Source, usize> = HashMap::new();
        for ((source, _, _), keys) in self.cache.units.iter().zip(&self.hot) {
            if keys.is_empty() {
                continue;
            }
            let at = *by_source.entry(source).or_insert_with(|| {
                list.units.push((source.clone(), Vec::new()));
                list.units.len() - 1
            });
            merge(&mut list.units[at].1, keys.iter().copied());
        }
        list
    }

    /// Selects which directory slot is active, growing the table of directories as needed.
    pub fn select_directory(&mut self, slot: usize) {
        if slot >= self.directories.len() {
            self.directories.resize_with(slot + 1, Directory::default);
        }
        self.active_dir = slot;
    }

    /// Forgets one key of the active directory: it is asked about at its next visit, however often the interpreter was to run it first.
    pub fn forget_key(&mut self, key: u64) {
        self.directories[self.active_dir].remove(key);
    }

    /// Forgets which unit each key enters in the active directory, as after a state was loaded. Units stay, and are found again by their words.
    pub fn forget(&mut self) {
        self.directories[self.active_dir].clear();
    }

    /// What it did.
    #[must_use]
    pub fn counts(&self) -> Counts {
        Counts { code_bytes: self.engine.code_bytes() as u64, ..self.counts }
    }

    /// The engine, for tests that compile and enter a unit directly.
    pub fn engine(&mut self) -> &mut Engine {
        &mut self.engine
    }

    /// How compiled code is checked.
    #[must_use]
    pub const fn check(&self) -> Check {
        self.check
    }
}

/// Adds the keys that `to` does not have yet, in their order.
fn merge(to: &mut Vec<u64>, keys: impl IntoIterator<Item = u64>) {
    for key in keys {
        if !to.contains(&key) {
            to.push(key);
        }
    }
}
