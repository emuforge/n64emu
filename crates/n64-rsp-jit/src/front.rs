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
//! # How it runs in the RSP
//! `n64-rsp` asks [`RspJit`] to run between the steps that call the console ([`Recompiler::run`]); it runs `n64-jit`'s dispatcher
//! ([`Jit::run`]) with this front end. **The front end has no console** ([`FrontEnd::Host`] is `()`): where the next step would call it,
//! its [`FrontEnd::interpret`] runs nothing and [`FrontEnd::after_step`] ends the run, and `n64-rsp` runs that step (or block) with the
//! console. Units leave with the key of where the program goes on written to the state ([`Rsp::compiled_key`]), which is put into the
//! fields ([`sync`]) before the interpreter or anything else looks at them.

use std::fmt::Write as _;

use n64_jit::{
    CallStats, Calls, Check, Counts, Emit, Error, FrontEnd, Jit, REGIONS, RawRegion, RunEnd,
    Settings, Source, Stop,
};
use n64_rsp::recompile::Recompiler;
use n64_rsp::transfer::Memory;
use n64_rsp::{Bus, Rsp};

use crate::{build, calls, key, plan};

/// The front end: what `n64-jit` needs to know of the RSP.
pub struct Front {
    calls: Calls<Front>,
    /// Units are made for lockstep: then all nodes are entries.
    lockstep: bool,
    /// The last step of [`FrontEnd::interpret`] could not run, as it calls the console, or the RSP is halted now.
    stuck: bool,
    /// IMEM's words, while [`Rsp::code_epoch`] is this.
    source: Option<(u64, Source)>,
}

impl Front {
    fn new(lockstep: bool) -> Self {
        Self { calls: Calls::new(&calls::table()), lockstep, stuck: false, source: None }
    }
}

/// **Puts the key that a unit left with into the fields** (the program counter and the pipeline), if there is one.
pub fn sync(rsp: &mut Rsp) {
    let key = rsp.compiled_key();
    if key != key::NONE {
        key::place(rsp, key);
        rsp.set_compiled_key(key::NONE);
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
        match state.compiled_key() {
            key::NONE => key::of(state).unwrap_or(key::NONE),
            key => key,
        }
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

    /// IMEM's words, if a node can start at the key: not where the first step is the interpreter's.
    fn source(&mut self, state: &Rsp, (): &(), key: u64) -> Option<Source> {
        if key == key::NONE || plan::node(&state.imem, key).is_none() {
            return None;
        }
        let epoch = state.code_epoch();
        match &self.source {
            Some((known, source)) if *known == epoch => Some(source.clone()),
            _ => {
                let source = source_of(&state.imem);
                self.source = Some((epoch, source.clone()));
                Some(source)
            }
        }
    }

    /// The wanted key, and in lockstep every node that can be reached from it (as each node leaves there).
    fn entries(&mut self, source: &Source, wanted: u64) -> Vec<u64> {
        if self.lockstep {
            plan::unit(&imem_of(source), &[wanted]).nodes.iter().map(|node| node.key).collect()
        } else {
            vec![wanted]
        }
    }

    fn build(&mut self, source: &Source, entries: &[u64], emit: &mut Emit<'_>) -> Result<(), Error> {
        let plan = plan::unit(&imem_of(source), entries);
        build::unit(&plan, entries, emit)
    }

    /// One step, if it calls no console: this front end has none ([`FrontEnd::Host`] is `()`), so the interpreter's steps that call it are
    /// run by `n64-rsp` itself, after the run ([`FrontEnd::after_step`] ends it).
    fn interpret(&mut self, state: &mut Rsp, (): &mut ()) {
        sync(state);
        // Compiled code may have run since the interpreter left a block.
        state.leave_block();
        let (clock, pc) = (state.clock, state.scalar.pc);
        let mut refuse = Refuse::default();
        state.run_to_call(state.clock, &mut refuse);
        // A step that halted (BREAK, or MTC0 to SP_STATUS without the interrupt) ends the run too: nothing runs while halted.
        self.stuck = (state.clock, state.scalar.pc) == (clock, pc) || state.status.halted;
    }

    fn after_step(&mut self, _: &Rsp, (): &(), limit: u64) -> Option<u64> {
        (!self.stuck).then_some(limit)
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
        sync(&mut reference);
        reference.set_exact_waits(true);
        let mut refuse = Refuse::default();
        // Up to just before the time, and not to a DMA row's end at it, which `run_to` would do: compiled code stops before that.
        let reached = reference.run_to_call(before.clock + cycles - 1, &mut refuse);
        let mut after = after.clone();
        sync(&mut after);
        let after = &after;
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
                    let word = u32::from_be_bytes([before.imem[at], before.imem[at + 1], before.imem[at + 2], before.imem[at + 3]]);
                    format!("{:?}:{word:08x}", n64_rsp::decode::decode(word).op)
                })
                .collect();
            Err(format!("from {pc:03x} at {} (dma due {}, reached {reached}, halted {}, delay {}, pipeline {:?}) for {cycles} cycles [{}]:{why}", before.clock, before.dma.due, reference.status.halted, reference.scalar.delay, reference.pipeline, words.join(" ")))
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
    /// The calls of `n64-rsp`'s `run_to` (and the others) in which a program ran, with the RSP's cycles in each: how the console calls the
    /// RSP.
    pub calls: CallStats,
    /// Calls of [`Recompiler::run`] from `n64-rsp`.
    pub asked: u64,
    /// Those that ran nothing: the next step was the interpreter's.
    pub declined: u64,
    /// Units that a call stopped in a delay slot ([`calls::ARRIVE`]).
    pub stopped_in_slot: u64,
    /// Times that IMEM may have changed while a program ran, so that the directory was forgotten.
    pub code_changes: u64,
}

/// **The RSP's recompiler,** which `n64-rsp` runs between the steps that call the console ([`Rsp::set_recompiler`]).
pub struct RspJit {
    jit: Jit<Front>,
    epoch: Option<u64>,
    more: More,
    /// Why it stopped: a difference that lockstep found, or a fault. Then it runs nothing more.
    failed: Option<String>,
}

impl std::fmt::Debug for RspJit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RspJit").field("jit", &self.jit).field("more", &self.more).finish_non_exhaustive()
    }
}

impl RspJit {
    /// A recompiler with no units.
    ///
    /// # Errors
    /// Cranelift does not support the host, or there is no memory that can be run.
    pub fn new(options: Options) -> Result<Self, Error> {
        let settings = Settings { verify: options.verify, ..Settings::default() };
        let front = Front::new(options.check == Check::Lockstep);
        Ok(Self { jit: Jit::new(front, settings, options.check)?, epoch: None, more: More::default(), failed: None })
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
                .map(|(bucket, n)| format!("{}:{n}", if bucket == 0 { 0 } else { 1u64 << (bucket - 1) }))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = writeln!(
            text,
            "rsp_jit calls {} cycles {} per_call {:.1} by_length [{}]",
            more.calls.calls,
            more.calls.cycles,
            more.calls.mean(),
            histogram(&more.calls)
        );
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
            "rsp_jit entered {} compiled_cycles {} interpreted_in_runs {} interpreted_outside {} stops limit {} leave {} contact {} fallback {} not_compiled_steps {} limit_steps {} fallbacks {} stopped_in_slot {}",
            counts.entries,
            counts.compiled_cycles,
            counts.interpreted_cycles,
            more.calls.cycles.saturating_sub(counts.compiled_cycles + counts.interpreted_cycles),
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
            "rsp_jit units_compiled_in_play {} at_start {} found_again {} code_changes {} compile_ms {:.1} code_bytes {} compared {}",
            counts.compiled_in_play,
            counts.compiled_at_start,
            counts.found_again,
            more.code_changes,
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
        if self.jit.check() == Check::Lockstep {
            rsp.set_exact_waits(true);
        }
        // IMEM may have changed: keys are found again, by IMEM's words.
        if self.epoch != Some(rsp.code_epoch()) {
            if self.epoch.is_some() {
                self.more.code_changes += 1;
            }
            self.jit.forget();
            self.epoch = Some(rsp.code_epoch());
        }
        let start = rsp.clock;
        let end = self.jit.run(rsp, &mut (), limit);
        sync(rsp);
        match end {
            RunEnd::Limit | RunEnd::Contact => {}
            RunEnd::Differs(why) => self.failed = Some(format!("lockstep: {why}")),
            RunEnd::Failed(error) => self.failed = Some(format!("{error}")),
        }
        let ran = rsp.clock != start;
        if !ran {
            self.more.declined += 1;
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
