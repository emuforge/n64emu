//! **What a recompiler of the RSP gets.** Our own. The recompiler itself, with all that it compiles, is the crate `n64-rsp-jit`, on the
//! framework `n64-jit`; this module is all that the interpreter gives it, and all of it is safe.
//!
//! - **The hook:** [`Rsp::set_recompiler`] puts a [`Recompiler`] into the RSP. [`Rsp::run_to`] and the others then ask it to run from
//!   each place that is no delay slot, up to the time that they may run to ([`Recompiler::run`]), and run a step or a block themselves
//!   where it runs nothing. **It never gets the [`Bus`](crate::Bus):** compiled code makes no call of it, and leaves before every
//!   instruction that would. So the console's protocol ([`Rsp::run_to`], [`Rsp::run_to_call`], [`Rsp::run_to_signal`], [`Rsp::mark`]
//!   and the others) is the interpreter's own, and only how fast the steps between such calls run changes.
//! - **How long a step takes and what runs beside what:** [`plan_step`], the interpreter's own rules ([`crate::pipeline`],
//!   [`Instruction::pairs_with`]), for code that is made ahead.
//! - **What compiled code calls for what it does not do itself:** [`Rsp::execute_alone`], [`Rsp::store_follows`],
//!   [`Rsp::read_own_register`], [`Rsp::write_own_register`] and [`Rsp::arrive_compiled`].
//! - **Where fields that are not public are,** for compiled code that reads and writes them in place: [`Rsp::offsets`].
//! - **When IMEM may have changed:** [`Rsp::code_epoch`].

use crate::decode::{BRANCH, Instruction, decode};
use crate::pipeline::{Pipeline, Step as Issue};
use crate::transfer::Memory;
use crate::{Bus, Calls, Rsp};

/// A recompiler, which the RSP asks to run its program between calls of the [`Bus`](crate::Bus).
pub trait Recompiler {
    /// **Runs compiled code from where the program is,** if it has some, up to `limit` and not at it: each step that starts before
    /// `limit` may run, and none after. The program is not in a delay slot, and its address is a multiple of 4. It leaves the RSP as the
    /// interpreter would have left it after the same steps, and stops before any step that would call the [`Bus`](crate::Bus). `false` if
    /// it ran nothing: then the interpreter does the next step or block.
    fn run(&mut self, rsp: &mut Rsp, limit: u64) -> bool;

    /// For developers: what it did, as text of one or more lines that start with `rsp_jit`. `calls` is how the console called the RSP.
    fn report(&self, calls: &Calls) -> String {
        calls.report()
    }

    /// **Compiles the code that was hot in an earlier run** (the bytes of [`Recompiler::hot_code`]), before the game runs. It changes no
    /// result. An error says why nothing (or not all) was made; what was made stays.
    ///
    /// # Errors
    /// The bytes are no list of this recompiler, or it could not compile them.
    fn prepare(&mut self, list: &[u8]) -> Result<(), String> {
        let _ = list;
        Err("this recompiler keeps no hot code".into())
    }

    /// **The code that was hot in this run,** as bytes for the app to keep for the game and give to [`Recompiler::prepare`] next time.
    fn hot_code(&self) -> Option<Vec<u8>> {
        None
    }
}

/// Where the recompiler is kept. A copy of the RSP has none, and it is not in a state.
#[derive(Default)]
pub(crate) struct Slot {
    recompiler: Option<Box<dyn Recompiler>>,
    /// Whether it was taken out for a call, and calls the interpreter in turn.
    runs: bool,
}

impl Slot {
    /// Whether there is one.
    #[inline(always)]
    pub(crate) fn is_some(&self) -> bool {
        self.recompiler.is_some()
    }

    /// Whether it runs now, and called the interpreter.
    #[inline(always)]
    pub(crate) fn runs(&self) -> bool {
        self.runs
    }

    /// Takes it out, for a call.
    #[inline(always)]
    pub(crate) fn take(&mut self) -> Option<Box<dyn Recompiler>> {
        self.runs = self.recompiler.is_some();
        self.recompiler.take()
    }

    /// Puts it back.
    #[inline(always)]
    pub(crate) fn set(&mut self, recompiler: Box<dyn Recompiler>) {
        self.runs = false;
        self.recompiler = Some(recompiler);
    }
}

impl Clone for Slot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// It says nothing about the state.
impl PartialEq for Slot {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Slot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.recompiler.is_some() { "Recompiler" } else { "None" })
    }
}

/// A console for instructions that call none of it.
pub(crate) struct Nothing;

impl Bus for Nothing {
    fn dma_time(&mut self, _: u64, _: u32, _: usize, _: bool) -> u32 {
        1
    }
    fn dma_read(&mut self, _: u64, _: u32, _: &mut [u8]) {}
    fn dma_write(&mut self, _: u64, _: u32, _: &[u8]) {}
    fn read_dpc(&mut self, _: u64, _: u8) -> u32 {
        0
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {}
    fn set_interrupt(&mut self, _: u64, _: bool) {}
}

/// One step as the interpreter finds it: its first instruction, the second one if two run beside each other, and its cycles if no branch
/// was taken before it (the delay slot of a branch that is taken takes one more).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Planned {
    /// The first instruction.
    pub first: Instruction,
    /// The second one, at the next word.
    pub second: Option<Instruction>,
    /// Its cycles.
    pub cycles: u32,
}

/// **The step at `pc` of this program, with the pipeline before it,** as the interpreter runs it: which instructions run beside each other,
/// and how long they take. `pipeline` becomes the one after the step, if no branch was taken before it. This is the same code as the
/// interpreter's own steps and blocks, so a recompiler that times its code with it has the interpreter's time.
#[must_use]
pub fn plan_step(imem: &Memory, pc: u16, pipeline: &mut Pipeline) -> Planned {
    plan_step_with(pc, pipeline, |pc| {
        let at = usize::from(pc & 0xffc);
        decode(u32::from_be_bytes([imem[at], imem[at + 1], imem[at + 2], imem[at + 3]]))
    })
}

/// The same as [`plan_step`], fetching decoded instructions from `fetch`.
#[must_use]
#[inline]
pub fn plan_step_with(
    pc: u16,
    pipeline: &mut Pipeline,
    mut fetch: impl FnMut(u16) -> Instruction,
) -> Planned {
    let first = fetch(pc);
    let mut issue = Issue::default();
    issue.issue(&first);
    let mut second = None;
    if !pipeline.single && !first.has(BRANCH) {
        let next = fetch(pc.wrapping_add(4) & 0xfff);
        if first.pairs_with(&next) {
            issue.issue(&next);
            second = Some(next);
        }
    }
    let cycles = pipeline.finish(&issue);
    Planned { first, second, cycles }
}

/// Where fields of [`Rsp`] that are not public are, in bytes from its start ([`Rsp::offsets`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offsets {
    /// The count of instructions that loops that wait need (`u32`): each instruction with [`UNSEEN`](crate::decode::UNSEEN) adds one, and
    /// it wraps.
    pub unseen: usize,
    /// The lines of DMEM that a mark has copied, one bit for each 64 bytes (`u64`): before a store to a line whose bit is not set,
    /// [`Rsp::store_follows`] has to be called.
    pub copied: usize,
    /// **What the check for loops that wait keeps of the last branch back** ([`Rsp::arrive_compiled`]), in 8 bytes: its delay slot's address
    /// (`u16`), its target (`u16`), and the count of [`Offsets::unseen`] then (`u32`).
    pub wait_place: usize,
    /// Four bytes after them: whether it is known (`bool`), whether the state was copied there (`bool`), whether the loop is known to wait
    /// (`bool`), and the RDP's registers that were read since the last branch back, one bit for each (`u8`).
    pub wait_flags: usize,
    /// How often the program read each of COP0's 16 registers, for developers (`u64` each).
    pub reads: usize,
    /// The same for writes.
    pub writes: usize,
}

impl Rsp {
    /// Uses this recompiler from now on, or none. It stays through [`Rsp::reset`], and a copy of the RSP has none.
    pub fn set_recompiler(&mut self, recompiler: Option<Box<dyn Recompiler>>) {
        self.recompiler = Slot { recompiler, runs: false };
    }

    /// For developers: what the recompiler did ([`Recompiler::report`]), if there is one.
    #[must_use]
    pub fn recompiler_report(&self) -> Option<String> {
        self.recompiler
            .recompiler
            .as_ref()
            .map(|recompiler| recompiler.report(&self.calls) + &self.accesses.report())
    }

    /// **Compiles the recompiler's hot code of an earlier run** ([`Recompiler::prepare`]). An error if there is no recompiler.
    ///
    /// # Errors
    /// What [`Recompiler::prepare`] says, or that there is no recompiler.
    pub fn prepare_recompiler(&mut self, list: &[u8]) -> Result<(), String> {
        match &mut self.recompiler.recompiler {
            Some(recompiler) => recompiler.prepare(list),
            None => Err("no recompiler".into()),
        }
    }

    /// The recompiler's hot code of this run ([`Recompiler::hot_code`]), if there is a recompiler that keeps it.
    #[must_use]
    pub fn recompiler_hot_code(&self) -> Option<Vec<u8>> {
        self.recompiler.recompiler.as_ref().and_then(|recompiler| recompiler.hot_code())
    }

    /// For a recompiler: does what one instruction does that calls no [`Bus`](crate::Bus) and is no branch, as the interpreter does,
    /// with the registers and memories as they are in the fields.
    pub fn execute_alone(&mut self, word: u32) {
        let op = decode(word).op;
        let at = self.clock;
        self.execute_word(op, word, at, &mut Nothing);
    }

    /// The same, for an instruction at this address of IMEM: if it is the word there, what it is is found once, until IMEM changes there.
    pub fn execute_alone_at(&mut self, pc: u16, word: u32) {
        let fetched = self.fetch(pc & 0xffc);
        let op = if fetched.word == word { fetched.op } else { decode(word).op };
        let at = self.clock;
        self.execute_word(op, word, at, &mut Nothing);
    }

    /// For a recompiler: what the interpreter does after a step with a jump or branch back that was taken, for loops that wait. `limit` is
    /// as for [`Recompiler::run`]. **Where the last branch back was elsewhere** (not known, at another delay slot or target, or with another
    /// count of [`Offsets::unseen`]), all that it does is note this one in [`Offsets::wait_place`], and that it is known in
    /// [`Offsets::wait_flags`], with the other three cleared. It asks the console nothing and moves no time then, so compiled code may do that itself.
    /// The fields have to be as the interpreter's are at that point: the program counter in the delay slot, the time at the end of the step.
    /// It can move the time on, by rounds of the loop that are passed. It asks the console nothing, as [`Rsp::run_to_call`] does not: a
    /// round that read the RDP's registers is then not passed.
    pub fn arrive_compiled(&mut self, limit: u64) {
        self.arrive::<{ crate::run::QUIET }, Nothing>(limit, &mut Nothing);
    }

    /// **For a recompiler: the check for loops that wait after a branch back is left to the interpreter,** which does it right after
    /// [`Recompiler::run`] returns, as [`Rsp::run_to`] would, asking the console about the RDP's registers. The fields have to be as for
    /// [`Rsp::arrive_compiled`], and the run has to end there. For a round that read the RDP's registers ([`Rsp::dpc_read_pending`]):
    /// without the console, the check finds nothing, and such loops would not be passed.
    pub fn defer_arrive(&mut self) {
        self.wait.deferred = true;
    }

    /// Whether the program read the RDP's registers since the last branch back that was taken: then the check for loops that wait asks
    /// the console ([`Rsp::defer_arrive`]).
    #[must_use]
    pub fn dpc_read_pending(&self) -> bool {
        self.wait.dpc_read_pending()
    }

    /// For a recompiler: a store of the program to DMEM at this address follows, which [`Rsp::mark`] has to know of. Only needed when
    /// [`Offsets::copied`] does not have all bits of the store's lines ([`Rsp::store_lines`]).
    pub fn store_follows(&mut self, address: u32) {
        self.will_store(address);
    }

    /// The lines of DMEM that a store at this address can write, one bit for each 64 bytes, as [`Rsp::store_follows`] counts them.
    #[must_use]
    #[inline(always)]
    pub const fn store_lines(address: u32) -> u64 {
        let start = (address & 0xff0) as usize;
        1u64 << (start >> 6) | 1u64 << (((start + 39) & 0xfff) >> 6)
    }

    /// For a recompiler: MFC0 from one of the RSP's own registers (0 to 7), which calls no [`Bus`](crate::Bus). Reading the semaphore
    /// (7) sets it.
    pub fn read_own_register(&mut self, register: u8) -> u32 {
        self.read_cop0(self.clock, register & 7, &mut Nothing)
    }

    /// For a recompiler: MTC0 to one of the RSP's own registers that call no [`Bus`](crate::Bus) and change no time: the DMA's two
    /// addresses (0 and 1), the two that only read (5 and 6) and the semaphore (7). Others are ignored here, as they can start a DMA, halt
    /// or set the interrupt: a recompiler leaves them to the interpreter.
    pub fn write_own_register(&mut self, register: u8, value: u32) {
        if matches!(register, 0 | 1 | 5..=7) {
            self.write_cop0(self.clock, register, value, &mut Nothing);
        }
    }

    /// Where fields that are not public are, for compiled code.
    #[must_use]
    pub const fn offsets() -> Offsets {
        use crate::wait::Wait;
        use core::mem::offset_of;
        let wait = offset_of!(Rsp, wait);
        Offsets {
            unseen: wait + offset_of!(Wait, unseen),
            copied: offset_of!(Rsp, mark) + offset_of!(crate::mark::Mark, copied),
            wait_place: {
                let place = offset_of!(Wait, pc);
                assert!(offset_of!(Wait, next_pc) == place + 2);
                assert!(offset_of!(Wait, count) == place + 4);
                wait + place
            },
            wait_flags: {
                let flags = offset_of!(Wait, known);
                assert!(offset_of!(Wait, copied) == flags + 1);
                assert!(offset_of!(Wait, proven) == flags + 2);
                assert!(offset_of!(Wait, dpc_read) == flags + 3);
                wait + flags
            },
            reads: offset_of!(Rsp, accesses) + offset_of!(crate::count::Accesses, reads),
            writes: offset_of!(Rsp, accesses) + offset_of!(crate::count::Accesses, writes),
        }
    }

    /// **A number that changes whenever IMEM may have changed:** a write of the processor, a DMA into IMEM, a reset, a loaded state, and
    /// [`Rsp::forget_code`]. It can change without a change of IMEM too. A recompiler compares IMEM again when it changes.
    #[must_use]
    pub fn code_epoch(&self) -> u64 {
        self.blocks.epoch
    }

    /// For a recompiler: something else than the interpreter moved the program on, so a block of the interpreter that was left before its
    /// end is not gone on with. Call it before the interpreter runs again after compiled code.
    pub fn leave_block(&mut self) {
        self.blocks.leave();
    }

    /// For tests: the count of instructions that loops that wait need ([`Offsets::unseen`]).
    #[must_use]
    pub fn unseen_count(&self) -> u32 {
        self.wait.unseen
    }
}
