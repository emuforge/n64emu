//! **What a front end uses:** the dispatcher, which goes from unit to unit until the limit or a contact, the units by their contents, the
//! list of hot code, and the counters.
//!
//! The scheduler calls [`Jit::run`] once per real event, with the time of the next interaction as the limit. Inside, units are entered and
//! left without returning to the scheduler: a [`Stop::Leave`] looks the next key up and goes on, a [`Stop::Fallback`] lets the interpreter
//! do one step and goes on, and only [`Stop::Limit`] and [`Stop::Contact`] return.

use crate::cache::{CodeCache, Directory, Source};
use crate::calls::Calls;
use crate::counts::Counts;
use crate::emit::Emit;
use crate::engine::{Engine, Error, Settings};
#[allow(unused_imports)]
use crate::frame::Stop;
use crate::frame::{REGIONS, RawRegion};
use crate::hot::HotList;

/// **One processor that is recompiled:** the VR4300's front end (side S) or the RSP's (side R). See the crate's docs.
pub trait FrontEnd: Sized {
    /// The guest state that compiled code reads and writes by offsets: the interpreter's own processor type, so that the interpreter and
    /// compiled code share it.
    type State;
    /// The rest of the console, which calls into Rust use: the bus.
    type Host;
    /// How many regions it uses (at most 4).
    const REGIONS: usize;
    /// Its name in a [`HotList`].
    const NAME: [u8; 4];

    /// **The key of where the state is now:** an address with the bits of the mode it runs in, so that one key is one place to enter a
    /// unit.
    fn key(state: &Self::State) -> u64;

    /// The guest's time now, in its own cycles.
    fn now(state: &Self::State) -> u64;

    /// Adds cycles that compiled code spent to the state's time ([`Exit::cycles`](crate::Exit::cycles)).
    fn spend(state: &mut Self::State, cycles: u64);

    /// The memories that compiled code reaches, made from the state and the host. It is called at each entry and after each call into Rust,
    /// so pointers are always made from the latest references. Unused places are [`RawRegion::none`].
    fn regions(state: &mut Self::State, host: &mut Self::Host) -> [RawRegion; REGIONS];

    /// **What a unit at `key` would be made of now,** if one can be made: the words that the console has there (IMEM, or the instruction
    /// cache's lines). `None` keeps that key in the interpreter.
    fn source(&mut self, state: &Self::State, host: &Self::Host, key: u64) -> Option<Source>;

    /// The keys where a unit made from `source` can be entered, in the order of its entries. The unit's function is made with as many
    /// entries.
    fn entries(&mut self, source: &Source, wanted: u64) -> Vec<u64>;

    /// **Emits a unit's function** for `source`, with an entry at each key of `entries`. It uses only [`Emit`]'s helpers to reach memory.
    ///
    /// # Errors
    /// A part of the source that it cannot compile ends the unit there by itself (with a fallback); an error is for a fault of its own.
    fn build(&mut self, source: &Source, entries: &[u64], emit: &mut Emit<'_>)
    -> Result<(), Error>;

    /// **One step of the interpreter,** at the state's key, for a fallback or a key without a unit. Its cycles are in the state's time.
    fn interpret(&mut self, state: &mut Self::State, host: &mut Self::Host);

    /// The calls into Rust that its units make, by their numbers.
    fn calls(&self) -> &Calls<Self>;

    /// For [`Check::Lockstep`]: compares what a unit did, from `before`, with what the interpreter does from there for the same cycles.
    /// It returns what differs. The default compares nothing.
    ///
    /// # Errors
    /// What differs, which ends the run ([`RunEnd::Differs`]).
    fn compare(
        &mut self,
        before: &Self::State,
        after: &Self::State,
        host: &mut Self::Host,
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
    /// [`FrontEnd::compare`] is called after each.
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

/// **A recompiler for one processor of one game:** the engine, the units, the directory, the hot list and the counters. It is in no state:
/// a copy of a console gets a new one.
pub struct Jit<F: FrontEnd> {
    /// The front end.
    pub front: F,
    engine: Engine,
    cache: CodeCache,
    directory: Directory,
    counts: Counts,
    check: Check,
    /// Whether units are compiled during play, or only at the start from the hot list (developers: to see the cost of each).
    compile_in_play: bool,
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
            directory: Directory::default(),
            counts: Counts::default(),
            check,
            compile_in_play: true,
        })
    }

    /// Whether units are made during play when a key has none. Off: only those of the hot list are made, and the interpreter runs the rest.
    pub fn set_compile_in_play(&mut self, on: bool) {
        self.compile_in_play = on;
    }

    /// **Runs the state up to `limit`** (the guest's time, in its own cycles), or until a call into Rust asks the scheduler to look. It
    /// goes from unit to unit without returning, and uses the interpreter where there is none. **The result is the same as the
    /// interpreter's for the same limit,** in every state and every call to the host.
    pub fn run(&mut self, state: &mut F::State, host: &mut F::Host, limit: u64) -> RunEnd {
        let _ = (state, host, limit);
        unimplemented!("part-jit: the dispatcher")
    }

    /// **Compiles the units of a hot list,** at the start, before the game runs. Units whose sources are not what the console has now are
    /// still made: they are only entered where the words fit.
    ///
    /// # Errors
    /// The heap is full, or a front end's fault. Units made before it stay.
    pub fn prepare(&mut self, hot: &HotList) -> Result<(), Error> {
        let _ = hot;
        unimplemented!("part-jit")
    }

    /// The units that were entered, for the app to keep for this game.
    #[must_use]
    pub fn hot_list(&self) -> HotList {
        unimplemented!("part-jit")
    }

    /// Forgets which unit each key enters, as after a state was loaded. Units stay, and are found again by their words.
    pub fn forget(&mut self) {
        self.directory.clear();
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
