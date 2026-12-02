//! **The VR4300's recompiler:** `n64-jit`'s front end for the Nintendo 64's processor. Off by default: the interpreter in `n64-vr4300` is
//! the reference, and this has to give exactly what it gives, in every state and every call to the bus.
//!
//! - [`plan`]: which instructions are compiled, and how a unit is found: the blocks of a window of 4 KB that can be reached from where it
//!   is wanted, from the words that the instruction cache has, with direct jumps between them.
//! - [`build`]: the code of a unit, with `n64-jit`'s [`Emit`](n64_jit::Emit): guest registers in the processor's memory, the waits of each
//!   block found when compiling, and one shared exit for the interpreter.
//! - [`front`]: the front end itself ([`n64_jit::FrontEnd`]), the lines' owners, and the lockstep check.
//! - [`Jit`]: what the console uses. It runs the processor as [`Vr4300::run`] does, and gives `n64-jit`'s dispatcher ([`n64_jit::Jit::run`])
//!   the time up to each point at which the interpreter would look at interrupts, the write buffer and the bus.
//!
//! **No `unsafe` code here:** compiled code reaches memory only through `n64-jit`'s helpers, the processor's fields by their offsets
//! ([`n64_vr4300::recompile::layout`]) and the caches' arrays as regions ([`Vr4300::caches`]).
#![forbid(unsafe_code)]

pub mod build;
pub mod front;
pub mod plan;

use std::any::Any;

use n64_jit::{Check, HotList, RunEnd, Settings};
use n64_vr4300::recompile::Blocks;
use n64_vr4300::{Bus, Vr4300};

pub use front::{Front, FrontCounts, NAME};

/// **For developers:** what the recompiler did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// The console's calls to run the processor ([`Jit::run`]).
    pub console_runs: u64,
    /// `n64-jit`'s counters: its runs are the times that the processor ran up to its next look at the rest of the console.
    pub jit: n64_jit::Counts,
    /// The front end's own.
    pub front: FrontCounts,
    /// What ended each of `n64-jit`'s runs, by [`RUN_ENDS`].
    pub run_ends: [u64; RUN_ENDS.len()],
    /// Whether a list of hot code could not be compiled (or was another front end's).
    pub failed_hot: bool,
    /// Whether the recompiler failed (its heap is full, or a fault of its own), so that the interpreter runs alone since.
    pub failed: bool,
}

/// The names of what ended a run of `n64-jit` ([`Counts::run_ends`]): the `until` of the console's run; or the processor found that its
/// run ended (the bus's stop), or a call into Rust asked the console to look. **The processor's own limits** (the timer, the write buffer,
/// a use of the bus) **end no run,** and neither do the bus's stops that it may pass: the interpreter looks at everything there and goes on
/// ([`Front`]'s step).
pub const RUN_ENDS: [&str; 2] = ["limit", "stop"];

/// **The recompiler of one processor,** for a bus of type `B`. It is no state: a copy of a console gets a new one.
pub struct Jit<B: Bus> {
    jit: Option<n64_jit::Jit<Front<B>>>,
    console_runs: u64,
    run_ends: [u64; RUN_ENDS.len()],
    failed: bool,
    failed_hot: bool,
}

impl<B: Bus> std::fmt::Debug for Jit<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jit").field("counts", &self.counts()).finish_non_exhaustive()
    }
}

impl<B: Bus> Jit<B> {
    /// A recompiler without units. With [`Check::Lockstep`], each block is compared with the interpreter, and a difference ends the
    /// process with what differs: it is slow, and for finding faults.
    ///
    /// # Errors
    /// Cranelift does not support the host, or there is no memory for code.
    pub fn new(check: Check) -> Result<Self, n64_jit::Error> {
        let settings = Settings { verify: check == Check::Lockstep, ..Settings::default() };
        let jit = n64_jit::Jit::new(Front::default(), settings, check)?;
        Ok(Self {
            jit: Some(jit),
            console_runs: 0,
            run_ends: [0; RUN_ENDS.len()],
            failed: false,
            failed_hot: false,
        })
    }

    /// **Runs the processor as [`Vr4300::run`] does,** with compiled code where it has some.
    ///
    /// # Panics
    /// In lockstep, when compiled code did not do what the interpreter does.
    pub fn run(&mut self, cpu: &mut Vr4300, bus: &mut B, until: u64) {
        self.console_runs += 1;
        let mut runner = Runner {
            jit: &mut self.jit,
            failed: &mut self.failed,
            run_ends: &mut self.run_ends,
            until,
        };
        cpu.run_with(bus, until, &mut runner);
    }

    /// **Compiles the processor's list of hot code** from an earlier run of the game ([`n64_jit::Jit::prepare`]), before the first
    /// frame. A list of another front end, or one that cannot be compiled, is left: nothing is wrong then, it only compiles during play.
    pub fn prepare(&mut self, hot: &HotList) {
        if let Some(jit) = self.jit.as_mut()
            && jit.prepare(hot).is_err()
        {
            self.failed_hot = true;
        }
    }

    /// The processor's list of hot code: the units that were entered, and those that it was prepared with.
    #[must_use]
    pub fn hot_list(&self) -> Option<HotList> {
        self.jit.as_ref().map(n64_jit::Jit::hot_list)
    }

    /// What it did.
    #[must_use]
    pub fn counts(&self) -> Counts {
        let (jit, front) =
            self.jit.as_ref().map_or_else(Default::default, |jit| (jit.counts(), jit.front.counts));
        Counts {
            console_runs: self.console_runs,
            jit,
            front,
            run_ends: self.run_ends,
            failed: self.failed,
            failed_hot: self.failed_hot,
        }
    }
}

/// What [`Vr4300::run_with`] asks at each boundary.
struct Runner<'a, B: Bus> {
    jit: &'a mut Option<n64_jit::Jit<Front<B>>>,
    failed: &'a mut bool,
    run_ends: &'a mut [u64; RUN_ENDS.len()],
    until: u64,
}

impl<B: Bus> Blocks<B> for Runner<'_, B> {
    fn run_block(&mut self, cpu: &mut Vr4300, bus: &mut B) -> bool {
        let Some(jit) = self.jit.as_mut() else { return false };
        if cpu.now() >= cpu.limit() {
            return false;
        }
        // The run goes on over the processor's own limits and the bus's stops that it may pass, and ends where the processor's run
        // ends: the processor finds that itself (`Front`'s step).
        jit.front.until = self.until;
        let end = jit.run(cpu, bus, self.until);
        self.run_ends[usize::from(end != RunEnd::Limit)] += 1;
        match end {
            RunEnd::Limit | RunEnd::Contact => true,
            RunEnd::Differs(why) => panic!("{why}"),
            RunEnd::Failed(_) => {
                // The interpreter runs alone from here, from the state as it left it.
                *self.failed = true;
                *self.jit = None;
                true
            }
        }
    }
}

/// **A recompiler for any bus,** for a console that keeps one without naming its bus's type.
pub trait AnyJit: Any {
    /// What it did.
    fn counts(&self) -> Counts;
    /// [`Jit::prepare`].
    fn prepare(&mut self, hot: &HotList);
    /// [`Jit::hot_list`].
    fn hot_list(&self) -> Option<HotList>;
    /// Itself, to find its type again.
    fn as_any(&mut self) -> &mut dyn Any;
}

impl<B: Bus + 'static> AnyJit for Jit<B> {
    fn counts(&self) -> Counts {
        Self::counts(self)
    }
    fn prepare(&mut self, hot: &HotList) {
        Self::prepare(self, hot);
    }
    fn hot_list(&self) -> Option<HotList> {
        Self::hot_list(self)
    }
    fn as_any(&mut self) -> &mut dyn Any {
        self
    }
}
