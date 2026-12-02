//! **The code of a unit,** described with `n64-jit`'s [`Emit`]. Each block of the plan is a sequence of whole steps of the interpreter, and
//! does what the interpreter's step does for the same instructions, in the same order. Everything is in the processor's memory at each
//! boundary between blocks: the general registers always (they are read and written there), and the pipeline, the time and the count of
//! instructions at the end of each block. So every block starts in the same way, from a unit's entry or from another block:
//!
//! 1. **Its words:** the processor's current and next words have to be the block's, and each line of the instruction cache whose words the
//!    block's code fetches itself has to have the owner that its words got ([`Vr4300::set_line_owner`](n64_vr4300::Vr4300::set_line_owner)).
//!    If not, it exits ([`Stop::Fallback`], [`Stop::Changed`]) with nothing changed.
//! 2. **What its first instruction waits for:** the interlock with the instruction before (4.6.5), and the wait after a store to the data
//!    cache (4.6.7). These depend on where the run came from, so they are found when it runs; all other waits are found when compiling.
//! 3. **The time:** the block runs only if all of its cycles end before the limit, which is when the interpreter would next look at
//!    anything (`n64-jit`'s time left). Otherwise it exits, and the interpreter runs its instructions one by one. So nothing can stop a
//!    block in its middle, and `n64-jit` takes its cycles from the time left at its end ([`Emit::end_block`]).
//!
//! **What is compiled:** integer arithmetic, HI and LO, branches and jumps, and loads and stores of bytes to doublewords when the data cache
//! has their line in kseg0, as the interpreter's quick way does. Anything else exits **before the instruction changes anything**, at a
//! boundary that the interpreter could have stopped at, and the interpreter runs it: an overflow, a miss, an access that is not to kseg0's
//! cache, a fetch that the cache does not have.
//!
//! **Fetches:** an instruction that is not a branch fetches the word two places after it from the block's words, which were checked at its
//! start. A branch and its delay slot fetch where the program goes from the cache's arrays, as the interpreter's fetch does when its line is
//! there; otherwise the unit exits before the branch or the slot, and the interpreter fetches.

use n64_jit::ir::types::{I8, I32, I64};
use n64_jit::ir::{Block as Ir, FunctionBuilder, InstBuilder, IntCC, Value, Variable};
use n64_jit::{Emit, Error, RegionId, Stop};
use n64_vr4300::recompile::{
    DATA_DIRTY, DATA_VALID, Instruction, KSEG0_BASE, Layout, Needs, general, layout,
};

use crate::plan::{End, Op, Target, Unit, classify, key, uses_data};

/// The data cache's words, as a region.
pub const DATA_WORDS: RegionId = RegionId(0);
/// The data cache's tags.
pub const DATA_TAGS: RegionId = RegionId(1);
/// The instruction cache's words.
pub const CODE_WORDS: RegionId = RegionId(2);
/// The instruction cache's tags.
pub const CODE_TAGS: RegionId = RegionId(3);

/// Where the reason for a [`Stop::Fallback`] is in the shared exit's parameter, above the key. The exit writes it to the processor's
/// note ([`Vr4300::take_exit_note`](n64_vr4300::Vr4300::take_exit_note)) for the counters, and leaves with the key.
pub const REASON_SHIFT: u32 = 40;

/// Why a unit exited for the interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reason {
    /// An instruction that is not compiled.
    NotCompiled = 1,
    /// A compiled instruction whose quick way could not be taken: an overflow, a miss, an access that is not to kseg0's cache, a line of
    /// data that is still filling, or a fetch that the instruction cache does not have.
    SlowPath = 2,
    /// The processor's current or next word is not the block's.
    Words = 3,
    /// A delay slot that is not compiled.
    Slot = 4,
    /// A unit's entry that has no block: its words there are not what it was made for.
    NoBlock = 5,
    /// The block's cycles do not all end before the processor's limit ([`Vr4300::limit`](n64_vr4300::Vr4300::limit)).
    NearLimit = 6,
}

impl Reason {
    /// All of them, by their numbers less 1.
    pub const ALL: [Self; 6] = [
        Self::NotCompiled,
        Self::SlowPath,
        Self::Words,
        Self::Slot,
        Self::NoBlock,
        Self::NearLimit,
    ];

    /// The reason of a note ([`Vr4300::take_exit_note`](n64_vr4300::Vr4300::take_exit_note)), if it has one.
    #[must_use]
    pub fn of(note: u64) -> Option<Self> {
        Self::ALL.get(note.wrapping_sub(1) as usize).copied()
    }

    /// Its name in the counters.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotCompiled => "not_compiled",
            Self::SlowPath => "slow_path",
            Self::Words => "words",
            Self::Slot => "slot",
            Self::NoBlock => "no_block",
            Self::NearLimit => "near_limit",
        }
    }
}

/// The number of the call into Rust for a branch back ([`crate::front`]).
pub const CALL_BRANCHED_BACK: u32 = 0;
/// The number of the call into Rust that runs the interpreter's step for an instruction that is not compiled: its arguments are how
/// many steps (1, or 2 for a branch and its delay slot) and, for 2, the address of the slot. It gives the address where the processor
/// is at the start of an instruction that is not in a delay slot then, or [`NOT_AT_START`].
pub const CALL_STEP: u32 = 1;
/// What [`CALL_STEP`] gives when the processor is not at the start of an instruction outside a delay slot.
pub const NOT_AT_START: u64 = u64::MAX;

/// The cycles of a block when nothing is waited for at its start, and what may be waited for there: the interlock, and the wait after a
/// store.
#[derive(Clone, Copy, Debug)]
pub struct Cycles {
    /// When nothing is waited for at its start.
    pub fixed: u32,
    /// Whether its first instruction needs a register, so that it can wait for the instruction before.
    pub may_interlock: bool,
    /// Whether its first instruction uses the data cache, so that it can wait after a store.
    pub may_wait: bool,
    /// Whether it ends with a step of the interpreter, which has to start before the processor's limit too.
    pub steps: bool,
}

/// What the instruction at `k` of a block gives too late for the next one: the register of a load.
fn late(word: u32) -> Needs {
    match classify(word) {
        Op::Load(..) => general(Instruction(word).rt()),
        _ => 0,
    }
}

/// The cycles of a block.
#[must_use]
pub fn cycles(plan: &Unit, block: usize) -> Cycles {
    let block = &plan.blocks[block];
    let first = plan.word(block.start);
    let mut fixed = 0;
    for k in block.start..block.start + block.length {
        fixed += 1;
        if k > block.start {
            let (before, word) = (plan.word(k - 1), plan.word(k));
            fixed += u32::from(late(before) & Instruction(word).needs(true) != 0);
            fixed += u32::from(matches!(classify(before), Op::Store(_)) && uses_data(word));
        }
    }
    let compiled = block.length != 0;
    Cycles {
        fixed,
        may_interlock: compiled && Instruction(first).needs(true) & !1 != 0,
        may_wait: compiled && uses_data(first),
        steps: matches!(block.end, End::Step { .. } | End::Branch { slot: false, .. }),
    }
}

/// Whether an instruction waits after a store to the data cache before its access.
#[derive(Clone, Copy)]
enum Wait {
    /// It does not.
    No,
    /// It does: the instruction before stored to the cache.
    Yes,
    /// It does if this `i64` is 1: the first instruction of a block.
    Dynamic(Value),
}

/// The pipeline at a boundary between two steps.
#[derive(Clone, Copy)]
struct Pipe {
    pc: Value,
    next: Value,
    word: Value,
    next_word: Value,
    delayed: bool,
}

/// What a branch found when it ran.
#[derive(Clone, Copy)]
struct Branch {
    /// Whether it is taken (an `i8`), or `None` if it always is.
    taken: Option<Value>,
    /// Where the program goes after the delay slot.
    after: Value,
    /// The delay slot's word, which is 0 for a likely branch that is not taken.
    slot_word: Value,
    /// The word at `after`, which the branch fetched.
    fetched: Value,
    /// The word after it, when it is known from the source (then nothing is fetched when it runs).
    fetched_next: Option<Value>,
    likely: bool,
}

/// Makes the code of a unit.
struct Compiler<'e, 'a> {
    emit: &'e mut Emit<'a>,
    plan: &'e Unit,
    wide: bool,
    layout: Layout,
    /// Where each block is entered from outside of it: from an entry of the unit, or after a step of the interpreter. Memory has the
    /// boundary there, which this reads.
    heads: Vec<Ir>,
    /// Where each block goes on from its head, or from a block before it in the unit, with the boundary in variables.
    bodies: Vec<Ir>,
    /// The shared exits ([`Stop::Fallback`], [`Stop::Changed`], [`Stop::Limit`]), with the boundary as their parameters.
    exits: [Ir; 3],
    now: Variable,
    instructions: Variable,
    /// What the boundary at a block's start has besides the pipeline: what the instruction before gives late, the waits, and the limit.
    in_needed: Variable,
    in_waited: Variable,
    in_fetch: Variable,
    limit: Variable,
    /// The boundary before the current instruction, as an exit for the interpreter writes it.
    boundary: Option<Boundary>,
}

/// What the boundary before an instruction has, besides the pipeline and the count: the time, and what the instruction waits for.
#[derive(Clone, Copy)]
struct Boundary {
    now: Value,
    needed: Value,
    waited: Value,
    fetch: Value,
}

/// **Emits the function of a unit:** entry `n` starts block `entries[n]` of the plan, or exits for the interpreter where it is `None`.
/// `owners` has, for each block, the lines of the instruction cache that its code fetches from, and the owner that each has to have.
///
/// # Errors
/// What [`Emit`] refuses.
pub fn unit(
    emit: &mut Emit<'_>,
    plan: &Unit,
    wide: bool,
    owners: &[Vec<(usize, u64)>],
    entries: &[(u64, Option<usize>)],
) -> Result<(), Error> {
    let heads: Vec<Ir> = plan.blocks.iter().map(|_| emit.builder().create_block()).collect();
    let bodies: Vec<Ir> = plan.blocks.iter().map(|_| emit.builder().create_block()).collect();
    let starts = emit.entries().to_vec();
    for (&start, &(_, block)) in starts.iter().zip(entries) {
        if let Some(block) = block {
            emit.builder().switch_to_block(start);
            emit.builder().ins().jump(heads[block], &[]);
        }
    }
    let b = emit.builder();
    let exits = [(); 3].map(|()| b.create_block());
    for exit in exits {
        for ty in [I64, I64, I32, I32, I8, I64, I64, I64, I64, I64, I64] {
            b.append_block_param(exit, ty);
        }
    }
    let [now, instructions, in_needed, in_waited, in_fetch, limit] =
        [(); 6].map(|()| b.declare_var(I64));
    let mut c = Compiler {
        emit,
        plan,
        wide,
        layout: layout(),
        heads,
        bodies,
        exits,
        now,
        instructions,
        in_needed,
        in_waited,
        in_fetch,
        limit,
        boundary: None,
    };
    for (exit, stop) in exits.into_iter().zip([Stop::Fallback, Stop::Changed, Stop::Limit]) {
        c.fill_exit(exit, stop);
    }
    for (&start, &(key, block)) in starts.iter().zip(entries) {
        if block.is_none() {
            c.b().switch_to_block(start);
            c.note(Reason::NoBlock);
            c.emit.exit_at(Stop::Fallback, key);
        }
    }
    for (block, owners) in owners.iter().enumerate().take(plan.blocks.len()) {
        c.block(block, owners);
    }
    Ok(())
}

impl<'a> Compiler<'_, 'a> {
    fn b(&mut self) -> &mut FunctionBuilder<'a> {
        self.emit.builder()
    }

    fn constant(&mut self, value: u64) -> Value {
        self.b().ins().iconst(I64, value.cast_signed())
    }

    fn word_constant(&mut self, value: u32) -> Value {
        self.b().ins().iconst(I32, i64::from(value.cast_signed()))
    }

    fn load(&mut self, offset: usize) -> Value {
        self.emit.load_state(I64, offset)
    }

    fn store(&mut self, offset: usize, value: Value) {
        self.emit.store_state(offset, value);
    }

    fn store_constant(&mut self, offset: usize, value: u64) {
        let value = self.constant(value);
        self.store(offset, value);
    }

    /// A general register.
    fn get(&mut self, number: usize) -> Value {
        if number == 0 {
            return self.constant(0);
        }
        self.load(self.layout.general + 8 * number)
    }

    /// Writes a general register; the first one stays 0.
    fn set(&mut self, number: usize, value: Value) {
        if number != 0 {
            self.store(self.layout.general + 8 * number, value);
        }
    }

    fn var(&mut self, variable: Variable) -> Value {
        self.b().use_var(variable)
    }

    fn set_var(&mut self, variable: Variable, value: Value) {
        self.b().def_var(variable, value);
    }

    fn now(&mut self) -> Value {
        self.var(self.now)
    }

    fn add_now(&mut self, cycles: Value) {
        let now = self.now();
        let now = self.b().ins().iadd(now, cycles);
        self.set_var(self.now, now);
    }

    /// The end of a step: its own cycle, and the next instruction is the current one.
    fn count_step(&mut self) {
        let now = self.now();
        let now = self.b().ins().iadd_imm(now, 1);
        self.set_var(self.now, now);
        let count = self.var(self.instructions);
        let count = self.b().ins().iadd_imm(count, 1);
        self.set_var(self.instructions, count);
    }

    /// The boundary before the next instruction, which nothing waits for when it starts but what the one before gives late, and the time.
    fn set_boundary(&mut self, needed: Needs, waited: Value) {
        let now = self.now();
        let needed = self.constant(needed);
        let fetch = self.constant(0);
        self.boundary = Some(Boundary { now, needed, waited, fetch });
    }

    /// The low 32 bits, with their sign extended.
    fn word(&mut self, value: Value) -> Value {
        let low = self.b().ins().ireduce(I32, value);
        self.b().ins().sextend(I64, low)
    }

    /// The key of an address in kseg0 when it is known only when running, with a reason above it.
    fn key_of(&mut self, address: Value, reason: Option<Reason>) -> Value {
        let offset = self.b().ins().iadd_imm(address, KSEG0_BASE.wrapping_neg().cast_signed());
        let physical = self.b().ins().band_imm(offset, 0xFFFF_FFFF);
        let high = key(0, self.wide) | reason.map_or(0, |reason| (reason as u64) << REASON_SHIFT);
        self.b().ins().bor_imm(physical, high.cast_signed())
    }

    /// The key of an index of the window.
    fn key_at(&self, index: usize) -> u64 {
        key(self.plan.window + 4 * index as u32, self.wide)
    }

    /// The pipeline at the start of the instruction at an index, which is not a delay slot, from the plan's words.
    fn pipe_at(&mut self, index: usize) -> Pipe {
        let pc = self.constant(self.plan.address(index));
        let next = self.constant(self.plan.address(index + 1));
        let word = self.word_constant(self.plan.word(index));
        let next_word = self.word_constant(self.plan.word(index + 1));
        Pipe { pc, next, word, next_word, delayed: false }
    }

    /// The shared exit for the interpreter: it writes the pipeline, the time and the count of instructions, with nothing waited for, as
    /// after the start of the instruction's EX.
    fn fill_exit(&mut self, exit: Ir, stop: Stop) {
        self.b().switch_to_block(exit);
        let params = self.b().block_params(exit).to_vec();
        let l = self.layout;
        self.store(l.pc, params[0]);
        self.store(l.next, params[1]);
        self.store(l.word, params[2]);
        self.store(l.next_word, params[3]);
        self.store(l.delayed, params[4]);
        self.store(l.now, params[5]);
        self.store(l.instructions, params[6]);
        self.store(l.needed, params[7]);
        self.store(l.waited, params[8]);
        self.store(l.waited_fetch, params[9]);
        let note = self.b().ins().ushr_imm(params[10], i64::from(REASON_SHIFT));
        self.store(l.exit_note, note);
        let next = self.b().ins().band_imm(params[10], (1 << REASON_SHIFT) - 1);
        self.emit.exit(stop, next);
    }

    /// Writes why the unit leaves for the interpreter, for the counters.
    fn note(&mut self, reason: Reason) {
        self.store_constant(self.layout.exit_note, reason as u64);
    }

    /// Exits for the interpreter at the boundary before the current instruction ([`Compiler::boundary`]), before it changed anything.
    fn exit_here(&mut self, pipe: Pipe, reason: Reason) {
        let Boundary { now, needed, waited, fetch } =
            self.boundary.expect("an instruction's boundary before its exit");
        let count = self.var(self.instructions);
        let delayed = self.b().ins().iconst(I8, i64::from(pipe.delayed));
        let key = self.key_of(pipe.pc, Some(reason));
        let args = [
            pipe.pc,
            pipe.next,
            pipe.word,
            pipe.next_word,
            delayed,
            now,
            count,
            needed,
            waited,
            fetch,
            key,
        ];
        let args: Vec<_> = args.iter().map(|&value| value.into()).collect();
        let exit = self.exits[0];
        self.b().ins().jump(exit, &args);
    }

    /// Exits at the start of a block, from its body, where the boundary is in variables: it writes it first.
    fn or_exit_at_start(&mut self, fine: Value, start: usize, stop: Stop, reason: Option<Reason>) {
        let (go_on, out) = (self.b().create_block(), self.b().create_block());
        self.b().ins().brif(fine, go_on, &[], out, &[]);
        self.b().switch_to_block(out);
        let pipe = self.pipe_at(start);
        let delayed = self.b().ins().iconst(I8, 0);
        let (now, count) = (self.var(self.now), self.var(self.instructions));
        let (needed, waited, fetch) =
            (self.var(self.in_needed), self.var(self.in_waited), self.var(self.in_fetch));
        let key = self.key_at(start) | reason.map_or(0, |reason| (reason as u64) << REASON_SHIFT);
        let key = self.constant(key);
        let args = [
            pipe.pc,
            pipe.next,
            pipe.word,
            pipe.next_word,
            delayed,
            now,
            count,
            needed,
            waited,
            fetch,
            key,
        ];
        let args: Vec<_> = args.iter().map(|&value| value.into()).collect();
        let exit = self.exits[match stop {
            Stop::Changed => 1,
            Stop::Limit => 2,
            _ => 0,
        }];
        self.b().ins().jump(exit, &args);
        self.b().switch_to_block(go_on);
    }

    /// Goes on in a new block if `fine` is not 0, and exits for the interpreter at `pipe` otherwise.
    fn or_exit(&mut self, fine: Value, pipe: Pipe, reason: Reason) {
        let (go_on, out) = (self.b().create_block(), self.b().create_block());
        self.b().ins().brif(fine, go_on, &[], out, &[]);
        self.b().switch_to_block(out);
        self.exit_here(pipe, reason);
        self.b().switch_to_block(go_on);
    }

    /// Exits with nothing written but the note, as memory has the whole state: at the start of a block.
    fn or_exit_plain(&mut self, fine: Value, stop: Stop, next: u64, reason: Option<Reason>) {
        let (go_on, out) = (self.b().create_block(), self.b().create_block());
        self.b().ins().brif(fine, go_on, &[], out, &[]);
        self.b().switch_to_block(out);
        if let Some(reason) = reason {
            self.note(reason);
        }
        self.emit.exit_at(stop, next);
        self.b().switch_to_block(go_on);
    }

    /// Writes the boundary at the end of a block: the pipeline, what the last instruction gives late, its wait, the time and the count.
    fn store_end(&mut self, pipe: Pipe, needed: Needs, waited: Value) {
        let l = self.layout;
        self.store(l.pc, pipe.pc);
        self.store(l.next, pipe.next);
        self.emit.store_state(l.word, pipe.word);
        self.emit.store_state(l.next_word, pipe.next_word);
        let delayed = self.b().ins().iconst(I8, i64::from(pipe.delayed));
        self.emit.store_state(l.delayed, delayed);
        self.store_constant(l.needed, needed);
        self.store(l.waited, waited);
        self.store_constant(l.waited_fetch, 0);
        let now = self.now();
        self.store(l.now, now);
        let count = self.var(self.instructions);
        self.store(l.instructions, count);
    }

    /// **Ends a block** that took `cycles` and what its first instruction waited for (`extra`, an `i64` of 0 to 2), going on at `next`
    /// in `then`. With `boundary`, the boundary is not in memory: the ways out of the unit write it (with `note`), and the way to `then`
    /// (a block's body) does not, but sets the variables of its start.
    fn end(
        &mut self,
        cycles: Cycles,
        extra: Value,
        next: Value,
        then: Option<Ir>,
        boundary: Option<(Pipe, Needs, Value)>,
        note: Option<Reason>,
    ) {
        let total = self.b().ins().iadd_imm(extra, i64::from(cycles.fixed));
        let Some((pipe, needed, waited)) = boundary else {
            self.emit.end_block_by(total, next, then, &mut |_| {});
            return;
        };
        if then.is_some() {
            let (needed_value, zero) = (self.constant(needed), self.constant(0));
            self.set_var(self.in_needed, needed_value);
            self.set_var(self.in_waited, waited);
            self.set_var(self.in_fetch, zero);
        }
        let l = self.layout;
        let delayed = self.b().ins().iconst(I8, i64::from(pipe.delayed));
        let needed = self.constant(needed);
        let zero = self.constant(0);
        let note = note.map(|reason| self.constant(reason as u64));
        let (now, count) = (self.now, self.instructions);
        self.emit.end_block_by(total, next, then, &mut |emit: &mut Emit<'_>| {
            emit.store_state(l.pc, pipe.pc);
            emit.store_state(l.next, pipe.next);
            emit.store_state(l.word, pipe.word);
            emit.store_state(l.next_word, pipe.next_word);
            emit.store_state(l.delayed, delayed);
            emit.store_state(l.needed, needed);
            emit.store_state(l.waited, waited);
            emit.store_state(l.waited_fetch, zero);
            let now = emit.builder().use_var(now);
            emit.store_state(l.now, now);
            let count = emit.builder().use_var(count);
            emit.store_state(l.instructions, count);
            if let Some(note) = note {
                emit.store_state(l.exit_note, note);
            }
        });
    }

    /// Where a block's end goes for a target: a block's body, or out of the unit (with the note for one that the interpreter runs).
    fn body_of(&self, target: Target) -> (Option<Ir>, Option<Reason>) {
        match target {
            Target::Block(block) => (Some(self.bodies[block]), None),
            Target::Interpret => (None, Some(Reason::NotCompiled)),
            Target::Outside => (None, None),
        }
    }

    /// One block: its head, which reads the boundary from memory, and its body.
    #[allow(clippy::too_many_lines)]
    fn block(&mut self, number: usize, owners: &[(usize, u64)]) {
        let plan = self.plan;
        let block = plan.blocks[number].clone();
        let s = block.start;
        let here = self.key_at(s);
        let cycles = cycles(plan, number);
        let l = self.layout;
        // The head: the processor's words have to be the block's; then the boundary into variables.
        let head = self.heads[number];
        self.b().switch_to_block(head);
        let word = self.emit.load_state(I32, l.word);
        let next_word = self.emit.load_state(I32, l.next_word);
        let first = self.b().ins().bxor_imm(word, i64::from(plan.word(s).cast_signed()));
        let second = self.b().ins().bxor_imm(next_word, i64::from(plan.word(s + 1).cast_signed()));
        let differs = self.b().ins().bor(first, second);
        let same = self.b().ins().icmp_imm(IntCC::Equal, differs, 0);
        self.or_exit_plain(same, Stop::Fallback, here, Some(Reason::Words));
        for (offset, variable) in [
            (l.needed, self.in_needed),
            (l.waited, self.in_waited),
            (l.waited_fetch, self.in_fetch),
            (l.now, self.now),
            (l.instructions, self.instructions),
            (l.limit, self.limit),
        ] {
            let value = self.load(offset);
            self.set_var(variable, value);
        }
        let body = self.bodies[number];
        self.b().ins().jump(body, &[]);
        // The body: its lines, what its first instruction waits for, and the time.
        self.b().switch_to_block(body);
        for &(line, owner) in owners {
            let found = self.load(l.code_owner + 8 * line);
            let same = self.b().ins().icmp_imm(IntCC::Equal, found, owner.cast_signed());
            self.or_exit_at_start(same, s, Stop::Changed, None);
        }
        let first_word = plan.word(s);
        let zero = self.constant(0);
        let needed = self.var(self.in_needed);
        let waited_before = self.var(self.in_waited);
        let fetch = self.var(self.in_fetch);
        let interlock = if cycles.may_interlock {
            let needs = Instruction(first_word).needs(true).cast_signed();
            let hit = self.b().ins().band_imm(needed, needs);
            let hit = self.b().ins().icmp_imm(IntCC::NotEqual, hit, 0);
            let no_fetch = self.b().ins().icmp_imm(IntCC::Equal, fetch, 0);
            let both = self.b().ins().band(hit, no_fetch);
            self.b().ins().uextend(I64, both)
        } else {
            zero
        };
        let wait = if cycles.may_wait {
            // The store before is in memory at once, and the count of instructions in its variable.
            let after_store = self.load(l.after_store);
            let count = self.var(self.instructions);
            let busy = self.b().ins().icmp(IntCC::Equal, after_store, count);
            self.b().ins().uextend(I64, busy)
        } else {
            zero
        };
        let extra = self.b().ins().iadd(interlock, wait);
        // The time: as `Emit::begin_block` does, with what the first instruction waits for, which is known only now.
        let left = self.emit.left();
        let need =
            self.b().ins().iadd_imm(extra, i64::from(cycles.fixed + u32::from(cycles.steps)));
        let fits = self.b().ins().icmp(IntCC::SignedGreaterThanOrEqual, left, need);
        self.or_exit_at_start(fits, s, Stop::Limit, None);
        // And before the processor's own limit, where the interpreter looks at interrupts, the timer, the write buffer and the bus.
        let now = self.var(self.now);
        let limit = self.var(self.limit);
        let end = self.b().ins().iadd(now, need);
        let fits = self.b().ins().icmp(IntCC::UnsignedLessThanOrEqual, end, limit);
        self.or_exit_at_start(fits, s, Stop::Fallback, Some(Reason::NearLimit));
        self.boundary = Some(Boundary { now, needed, waited: waited_before, fetch });
        self.add_now(interlock);
        // The instructions.
        let branch_at = match block.end {
            End::Branch { slot: true, .. } => Some(s + block.length - 2),
            End::Branch { slot: false, .. } => Some(s + block.length - 1),
            End::Fall(_) | End::Step { .. } => None,
        };
        let mut waited = zero;
        let mut needed: Needs = 0;
        for k in s..branch_at.unwrap_or(s + block.length) {
            let word = plan.word(k);
            let pipe = self.pipe_at(k);
            if k > s {
                self.set_boundary(needed, waited);
                let before = plan.word(k - 1);
                if late(before) & Instruction(word).needs(true) != 0 {
                    let one = self.constant(1);
                    self.add_now(one);
                }
            }
            // The wait after a store, which is known here but for the first instruction.
            let store_wait = if k == s {
                if cycles.may_wait { Wait::Dynamic(wait) } else { Wait::No }
            } else if matches!(classify(plan.word(k - 1)), Op::Store(_)) && uses_data(word) {
                Wait::Yes
            } else {
                Wait::No
            };
            self.instruction(word, pipe, store_wait);
            needed = late(word);
            waited = match store_wait {
                Wait::No => zero,
                Wait::Yes => self.constant(1),
                Wait::Dynamic(value) => value,
            };
            self.count_step();
        }
        let Some(at) = branch_at else {
            let after = s + block.length;
            match block.end {
                End::Step { branch, taken, not_taken } => {
                    // The boundary before the instruction that is stepped, in memory for the interpreter.
                    if block.length == 0 {
                        self.store_start(s);
                    } else {
                        let pipe = self.pipe_at(after);
                        self.store_end(pipe, needed, waited);
                    }
                    let mut targets = vec![(after + if branch { 2 } else { 1 }, not_taken)];
                    if branch {
                        targets.extend(
                            taken
                                .zip(static_index(plan, plan.word(after), after))
                                .map(|(t, at)| (at, t)),
                        );
                    }
                    let slot = plan.address(after + 1);
                    self.step(cycles, extra, after, if branch { 2 } else { 1 }, slot, &targets);
                }
                End::Fall(target) => {
                    let pipe = self.pipe_at(after);
                    let next = self.constant(self.key_at(after));
                    let (then, note) = self.body_of(target);
                    self.end(cycles, extra, next, then, Some((pipe, needed, waited)), note);
                }
                End::Branch { .. } => unreachable!("a branch has its index"),
            }
            return;
        };
        let End::Branch { slot, taken, not_taken } = block.end else { unreachable!("a branch") };
        let word = plan.word(at);
        let pipe = self.pipe_at(at);
        if at > s {
            self.set_boundary(needed, waited);
            let before = plan.word(at - 1);
            if late(before) & Instruction(word).needs(true) != 0 {
                let one = self.constant(1);
                self.add_now(one);
            }
        }
        let afters = if block.fetches_known { plan.afters(&block) } else { None };
        let branch = self.branch(at, pipe, afters.as_deref());
        // The delay slot is the current instruction now.
        let slot_pc = self.constant(plan.address(at + 1));
        let at_slot = Pipe {
            pc: slot_pc,
            next: branch.after,
            word: branch.slot_word,
            next_word: branch.fetched,
            delayed: true,
        };
        self.branched_back(at, &branch, at_slot);
        self.set_boundary(0, zero);
        if !slot {
            // The interpreter's step runs the slot.
            self.store_end(at_slot, 0, zero);
            let mut targets: Vec<(usize, Target)> =
                not_taken.map(|t| (at + 2, t)).into_iter().collect();
            targets.extend(taken.zip(static_index(plan, word, at)).map(|(t, index)| (index, t)));
            self.step(cycles, extra, at + 1, 1, 0, &targets);
            return;
        }
        let slot_word = plan.word(at + 1);
        // The slot fetches the word after where the program goes: known from the source, or from the cache's arrays.
        let after4 = self.b().ins().iadd_imm(branch.after, 4);
        let fetched = match branch.fetched_next {
            Some(word) => word,
            None => {
                let (quick, fetched) = self.quick_fetch(after4);
                self.or_exit(quick, at_slot, Reason::SlowPath);
                fetched
            }
        };
        let end_pipe = Pipe {
            pc: branch.after,
            next: after4,
            word: branch.fetched,
            next_word: fetched,
            delayed: false,
        };
        let known = branch.fetched_next.is_some();
        let zero_wait = zero;
        // Ends one way: to a block's body where the words are known from the source, to its head (which compares them) otherwise.
        let finish = |c: &mut Self, needed: Needs, target: Option<Target>, which: Option<usize>| {
            let next = match which {
                Some(index) => c.constant(c.key_at(index)),
                None => c.key_of(branch.after, None),
            };
            match target.unwrap_or(Target::Outside) {
                Target::Block(block) if !known => {
                    c.store_end(end_pipe, needed, zero_wait);
                    let head = c.heads[block];
                    c.end(cycles, extra, next, Some(head), None, None);
                }
                target => {
                    let (then, note) = c.body_of(target);
                    c.end(cycles, extra, next, then, Some((end_pipe, needed, zero_wait)), note);
                }
            }
        };
        let target_index = static_index(plan, word, at);
        let taken_end = (taken, target_index);
        let not_taken_end = (not_taken, Some(at + 2));
        let slot_needed = late(slot_word);
        match branch.taken {
            None => {
                self.instruction(slot_word, at_slot, Wait::No);
                self.count_step();
                finish(self, slot_needed, taken_end.0.or(Some(Target::Outside)), taken_end.1);
            }
            Some(condition) if branch.likely => {
                let (run, skip) = (self.b().create_block(), self.b().create_block());
                self.b().ins().brif(condition, run, &[], skip, &[]);
                self.b().switch_to_block(run);
                self.instruction(slot_word, at_slot, Wait::No);
                self.count_step();
                finish(self, slot_needed, taken_end.0.or(Some(Target::Outside)), taken_end.1);
                self.b().switch_to_block(skip);
                self.count_step();
                finish(self, 0, not_taken_end.0, not_taken_end.1);
            }
            Some(condition) => {
                self.instruction(slot_word, at_slot, Wait::No);
                self.count_step();
                let (yes, no) = (self.b().create_block(), self.b().create_block());
                self.b().ins().brif(condition, yes, &[], no, &[]);
                self.b().switch_to_block(yes);
                finish(self, slot_needed, taken_end.0.or(Some(Target::Outside)), taken_end.1);
                self.b().switch_to_block(no);
                finish(self, slot_needed, not_taken_end.0, not_taken_end.1);
            }
        }
    }

    /// Writes the boundary at a block's start from its variables, for a step of the interpreter there.
    fn store_start(&mut self, start: usize) {
        let l = self.layout;
        let pipe = self.pipe_at(start);
        self.store(l.pc, pipe.pc);
        self.store(l.next, pipe.next);
        self.emit.store_state(l.word, pipe.word);
        self.emit.store_state(l.next_word, pipe.next_word);
        let delayed = self.b().ins().iconst(I8, 0);
        self.emit.store_state(l.delayed, delayed);
        for (offset, variable) in [
            (l.needed, self.in_needed),
            (l.waited, self.in_waited),
            (l.waited_fetch, self.in_fetch),
            (l.now, self.now),
            (l.instructions, self.instructions),
        ] {
            let value = self.var(variable);
            self.store(offset, value);
        }
    }

    /// **The interpreter's step** for the instruction at `at` (and its delay slot, with `steps` 2), whose boundary memory has. Then the
    /// block ends: it goes on in the block of one of `targets` (an index of the window, and where it goes) that the processor is at, or
    /// leaves for the dispatcher. In lockstep, the unit leaves for the interpreter before the step instead, so that only compiled code is
    /// compared.
    fn step(
        &mut self,
        cycles: Cycles,
        extra: Value,
        at: usize,
        steps: u64,
        slot: u64,
        targets: &[(usize, Target)],
    ) {
        if self.emit.lockstep() {
            let next = self.constant(self.key_at(at));
            // A block of no compiled instruction leaves for the interpreter at once, and does not end with no cycles, which would
            // leave to itself.
            if cycles.fixed != 0 {
                let exit = self.b().create_block();
                self.end(cycles, extra, next, Some(exit), None, None);
                self.b().switch_to_block(exit);
            }
            self.note(Reason::NotCompiled);
            self.emit.exit(Stop::Fallback, next);
            return;
        }
        let steps = self.constant(steps);
        let slot = self.constant(slot);
        let pc = self.emit.call(CALL_STEP, steps, slot, None);
        for &(index, target) in targets {
            let Target::Block(block) = target else { continue };
            let (there, elsewhere) = (self.b().create_block(), self.b().create_block());
            let address = self.plan.address(index);
            let same = self.b().ins().icmp_imm(IntCC::Equal, pc, address.cast_signed());
            self.b().ins().brif(same, there, &[], elsewhere, &[]);
            self.b().switch_to_block(there);
            let next = self.constant(self.key_at(index));
            let head = self.heads[block];
            self.end(cycles, extra, next, Some(head), None, None);
            self.b().switch_to_block(elsewhere);
        }
        // Anywhere else, or not at the start of an instruction: the dispatcher finds where.
        self.emit.exit(Stop::Leave, pc);
    }

    /// The word at an address from the instruction cache, if the interpreter's fetch would find it there without a call: in kseg0 with the
    /// shortcuts on, a multiple of 4, and its line there. Gives whether it is (an `i8`), and the word.
    fn quick_fetch(&mut self, address: Value) -> (Value, Value) {
        let l = self.layout;
        let offset = self.b().ins().iadd_imm(address, KSEG0_BASE.wrapping_neg().cast_signed());
        let direct = self.load(l.fetch_direct);
        let inside = self.b().ins().icmp(IntCC::UnsignedLessThan, offset, direct);
        let low = self.b().ins().band_imm(address, 3);
        let aligned = self.b().ins().icmp_imm(IntCC::Equal, low, 0);
        let line = self.b().ins().ushr_imm(address, 5);
        let line = self.b().ins().band_imm(line, 511);
        let tag_at = self.b().ins().ishl_imm(line, 2);
        let tag = self.emit.load_region(CODE_TAGS, I32, tag_at);
        let tag = self.b().ins().uextend(I64, tag);
        let want = self.b().ins().band_imm(offset, 0xFFFF_F000);
        let want = self.b().ins().bor_imm(want, i64::from(DATA_VALID));
        let has = self.b().ins().icmp(IntCC::Equal, tag, want);
        let word_at = self.b().ins().band_imm(address, 0x3FFC);
        let word = self.emit.load_region(CODE_WORDS, I32, word_at);
        let quick = self.b().ins().band(inside, aligned);
        let quick = self.b().ins().band(quick, has);
        (quick, word)
    }

    /// A branch or jump at `at`, and the end of its step: where the program goes after its delay slot, and the word there fetched. It exits
    /// before it changes anything if the cache does not have that word.
    fn branch(&mut self, at: usize, pipe: Pipe, known: Option<&[usize]>) -> Branch {
        let word = self.plan.word(at);
        let i = Instruction(word);
        let pc = self.plan.address(at);
        let slot = pc.wrapping_add(4);
        let back = pc.wrapping_add(8);
        let mut likely = false;
        let mut link = None;
        let (taken, after) = match i.opcode() {
            0x00 => {
                let rs = self.get(i.rs());
                let after = if self.wide { rs } else { self.word(rs) };
                if i.function() == 0x09 {
                    link = Some(i.rd());
                }
                (None, after)
            }
            0x02 | 0x03 => {
                if i.opcode() == 0x03 {
                    link = Some(31);
                }
                (None, self.constant(i.jump(slot)))
            }
            0x01 => {
                let rs = self.get(i.rs());
                let rt = i.rt();
                let cc = if rt & 1 == 0 {
                    IntCC::SignedLessThan
                } else {
                    IntCC::SignedGreaterThanOrEqual
                };
                let condition = self.b().ins().icmp_imm(cc, rs, 0);
                likely = rt & 2 != 0;
                if rt & 0x10 != 0 {
                    link = Some(31);
                }
                let target = self.constant(i.branch(slot));
                let not = self.constant(back);
                (Some(condition), self.b().ins().select(condition, target, not))
            }
            opcode => {
                let (rs, rt) = (self.get(i.rs()), self.get(i.rt()));
                let condition = match opcode & 3 {
                    0 => self.b().ins().icmp(IntCC::Equal, rs, rt),
                    1 => self.b().ins().icmp(IntCC::NotEqual, rs, rt),
                    2 => self.b().ins().icmp_imm(IntCC::SignedLessThanOrEqual, rs, 0),
                    _ => self.b().ins().icmp_imm(IntCC::SignedGreaterThan, rs, 0),
                };
                likely = opcode >= 0x14;
                let target = self.constant(i.branch(slot));
                let not = self.constant(back);
                (Some(condition), self.b().ins().select(condition, target, not))
            }
        };
        // A condition that cannot be false.
        let taken = taken.filter(|_| !crate::plan::is_unconditional(word));
        // Where the program goes, and the word after it: from the source, whose lines the block checked, or from the cache's arrays.
        let (fetched, fetched_next) = match known {
            Some(afters) => {
                let words = |c: &mut Self, offset: usize| {
                    let first = c.word_constant(c.plan.word(afters[0] + offset));
                    match (taken, afters.get(1)) {
                        (Some(condition), Some(&other)) => {
                            let second = c.word_constant(c.plan.word(other + offset));
                            c.b().ins().select(condition, first, second)
                        }
                        _ => first,
                    }
                };
                (words(self, 0), Some(words(self, 1)))
            }
            None => {
                let (quick, fetched) = self.quick_fetch(after);
                self.or_exit(quick, pipe, Reason::SlowPath);
                (fetched, None)
            }
        };
        if let Some(number) = link {
            let back = self.constant(back);
            self.set(number, back);
        }
        let slot_word = self.plan.word(at + 1);
        let slot_word = self.word_constant(slot_word);
        let slot_word = match taken {
            Some(condition) if likely => {
                let zero = self.word_constant(0);
                self.b().ins().select(condition, slot_word, zero)
            }
            _ => slot_word,
        };
        self.count_step();
        Branch { taken, after, slot_word, fetched, fetched_next, likely }
    }

    /// After a branch or jump back that was taken, the search for loops that wait, as the interpreter's step does it: while it skips
    /// branches, it only counts them here; otherwise the interpreter's own search is called, with the whole state at the delay slot.
    fn branched_back(&mut self, at: usize, branch: &Branch, at_slot: Pipe) {
        let pc = self.plan.address(at);
        let word = self.plan.word(at);
        // A branch forward is never back.
        if let Some(target) = crate::plan::static_target(word, pc)
            && target > pc
        {
            return;
        }
        let l = self.layout;
        let back =
            self.b().ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, branch.after, pc.cast_signed());
        let (look, skips, call, done) = (
            self.b().create_block(),
            self.b().create_block(),
            self.b().create_block(),
            self.b().create_block(),
        );
        self.b().ins().brif(back, look, &[], done, &[]);
        self.b().switch_to_block(look);
        let skip = self.emit.load_state(I32, l.watch_skip);
        self.b().ins().brif(skip, skips, &[], call, &[]);
        self.b().switch_to_block(skips);
        let less = self.b().ins().iadd_imm(skip, -1);
        self.emit.store_state(l.watch_skip, less);
        let count = self.load(l.branches_back);
        let count = self.b().ins().iadd_imm(count, 1);
        self.store(l.branches_back, count);
        self.b().ins().jump(done, &[]);
        self.b().switch_to_block(call);
        let zero = self.constant(0);
        self.store_end(at_slot, 0, zero);
        // The rest of the block is its delay slot: it goes on only if that starts before the limit.
        let slot_key = self.key_at(at + 1);
        let one = self.constant(1);
        self.emit.call(CALL_BRANCHED_BACK, one, zero, Some(slot_key));
        let now = self.load(l.now);
        let count = self.load(l.instructions);
        self.set_var(self.now, now);
        self.set_var(self.instructions, count);
        self.b().ins().jump(done, &[]);
        self.b().switch_to_block(done);
    }

    /// The work of an instruction that is not a branch, on the quick way, with the wait after a store to the data cache that comes before
    /// its access (an `i64` of 0 or 1).
    fn instruction(&mut self, word: u32, pipe: Pipe, store_wait: Wait) {
        match classify(word) {
            Op::Alu => self.alu(Instruction(word), pipe),
            Op::Load(bytes, signed) => {
                self.load_data(Instruction(word), bytes, signed, pipe, store_wait)
            }
            Op::Store(bytes) => self.store_data(Instruction(word), bytes, pipe, store_wait),
            Op::Branch | Op::Interpret => unreachable!("not in a block's body"),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn alu(&mut self, i: Instruction, pipe: Pipe) {
        let (rs, rt, rd) = (i.rs(), i.rt(), i.rd());
        if i.opcode() == 0 {
            let function = i.function();
            let sa = i64::from(i.sa());
            match function {
                0x00 | 0x02 | 0x03 => {
                    let value = self.get(rt);
                    let low = self.b().ins().ireduce(I32, value);
                    let shifted = match function {
                        0x00 => self.b().ins().ishl_imm(low, sa),
                        0x02 => self.b().ins().ushr_imm(low, sa),
                        _ => self.b().ins().sshr_imm(low, sa),
                    };
                    let result = self.b().ins().sextend(I64, shifted);
                    self.set(rd, result);
                }
                0x04 | 0x06 | 0x07 => {
                    let (value, by) = (self.get(rt), self.get(rs));
                    let low = self.b().ins().ireduce(I32, value);
                    let by = self.b().ins().ireduce(I32, by);
                    let by = self.b().ins().band_imm(by, 31);
                    let shifted = match function {
                        0x04 => self.b().ins().ishl(low, by),
                        0x06 => self.b().ins().ushr(low, by),
                        _ => self.b().ins().sshr(low, by),
                    };
                    let result = self.b().ins().sextend(I64, shifted);
                    self.set(rd, result);
                }
                0x0F => {}
                0x10 => {
                    let hi = self.load(self.layout.hi);
                    self.set(rd, hi);
                }
                0x12 => {
                    let lo = self.load(self.layout.lo);
                    self.set(rd, lo);
                }
                0x11 => {
                    let value = self.get(rs);
                    self.store(self.layout.hi, value);
                }
                0x13 => {
                    let value = self.get(rs);
                    self.store(self.layout.lo, value);
                }
                0x14 | 0x16 | 0x17 => {
                    let (value, by) = (self.get(rt), self.get(rs));
                    let by = self.b().ins().band_imm(by, 63);
                    let result = match function {
                        0x14 => self.b().ins().ishl(value, by),
                        0x16 => self.b().ins().ushr(value, by),
                        _ => self.b().ins().sshr(value, by),
                    };
                    self.set(rd, result);
                }
                0x20 | 0x22 | 0x2C | 0x2E => {
                    // ADD, SUB, DADD and DSUB, which raise an exception on an overflow: the interpreter does that.
                    let (x, y) = (self.get(rs), self.get(rt));
                    let wide = function >= 0x2C;
                    let (x, y) = if wide {
                        (x, y)
                    } else {
                        (self.b().ins().ireduce(I32, x), self.b().ins().ireduce(I32, y))
                    };
                    let (result, overflow) = if function & 2 == 0 {
                        self.b().ins().sadd_overflow(x, y)
                    } else {
                        self.b().ins().ssub_overflow(x, y)
                    };
                    let result = if wide { result } else { self.b().ins().sextend(I64, result) };
                    let fine = self.b().ins().icmp_imm(IntCC::Equal, overflow, 0);
                    self.or_exit(fine, pipe, Reason::SlowPath);
                    self.set(rd, result);
                }
                0x21 | 0x23 | 0x2D | 0x2F => {
                    let (x, y) = (self.get(rs), self.get(rt));
                    let result = if function & 2 == 0 {
                        self.b().ins().iadd(x, y)
                    } else {
                        self.b().ins().isub(x, y)
                    };
                    let result = if function < 0x2C { self.word(result) } else { result };
                    self.set(rd, result);
                }
                0x24..=0x27 => {
                    let (x, y) = (self.get(rs), self.get(rt));
                    let result = match function {
                        0x24 => self.b().ins().band(x, y),
                        0x25 => self.b().ins().bor(x, y),
                        0x26 => self.b().ins().bxor(x, y),
                        _ => {
                            let or = self.b().ins().bor(x, y);
                            self.b().ins().bnot(or)
                        }
                    };
                    self.set(rd, result);
                }
                0x2A | 0x2B => {
                    let (x, y) = (self.get(rs), self.get(rt));
                    let cc = if function == 0x2A {
                        IntCC::SignedLessThan
                    } else {
                        IntCC::UnsignedLessThan
                    };
                    let less = self.b().ins().icmp(cc, x, y);
                    let result = self.b().ins().uextend(I64, less);
                    self.set(rd, result);
                }
                0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => {
                    let by = i64::from(i.sa()) | i64::from(function & 4) << 3;
                    let value = self.get(rt);
                    let result = match function & 3 {
                        0 => self.b().ins().ishl_imm(value, by),
                        2 => self.b().ins().ushr_imm(value, by),
                        _ => self.b().ins().sshr_imm(value, by),
                    };
                    self.set(rd, result);
                }
                _ => unreachable!("not an ALU function"),
            }
            return;
        }
        let immediate = i.signed();
        match i.opcode() {
            opcode @ (0x08 | 0x18) => {
                let x = self.get(rs);
                let wide = opcode == 0x18;
                let (x, y) = if wide {
                    (x, self.constant(immediate))
                } else {
                    let low = self.b().ins().ireduce(I32, x);
                    (low, self.b().ins().iconst(I32, i64::from(immediate as i32)))
                };
                let (result, overflow) = self.b().ins().sadd_overflow(x, y);
                let result = if wide { result } else { self.b().ins().sextend(I64, result) };
                let fine = self.b().ins().icmp_imm(IntCC::Equal, overflow, 0);
                self.or_exit(fine, pipe, Reason::SlowPath);
                self.set(rt, result);
            }
            0x09 => {
                let x = self.get(rs);
                let sum = self.b().ins().iadd_imm(x, immediate.cast_signed());
                let result = self.word(sum);
                self.set(rt, result);
            }
            0x19 => {
                let x = self.get(rs);
                let sum = self.b().ins().iadd_imm(x, immediate.cast_signed());
                self.set(rt, sum);
            }
            opcode @ (0x0A | 0x0B) => {
                let x = self.get(rs);
                let cc =
                    if opcode == 0x0A { IntCC::SignedLessThan } else { IntCC::UnsignedLessThan };
                let less = self.b().ins().icmp_imm(cc, x, immediate.cast_signed());
                let result = self.b().ins().uextend(I64, less);
                self.set(rt, result);
            }
            opcode @ 0x0C..=0x0E => {
                let x = self.get(rs);
                let unsigned = i64::from(i.0 & 0xFFFF);
                let result = match opcode {
                    0x0C => self.b().ins().band_imm(x, unsigned),
                    0x0D => self.b().ins().bor_imm(x, unsigned),
                    _ => self.b().ins().bxor_imm(x, unsigned),
                };
                self.set(rt, result);
            }
            0x0F => {
                let result = self.constant(immediate << 16);
                self.set(rt, result);
            }
            _ => unreachable!("not an ALU opcode"),
        }
    }

    /// The checks of the interpreter's quick way for a load or a store (`Vr4300::hits` and `settle`): kseg0 with the shortcuts on, aligned,
    /// the line is in the data cache, and its rest is not on its way. If not, it exits. Then the wait after a store to the cache. Gives the
    /// address, and the place of its tag in the tags' region.
    fn quick_access(
        &mut self,
        i: Instruction,
        bytes: u8,
        pipe: Pipe,
        store_wait: Wait,
    ) -> (Value, Value) {
        let l = self.layout;
        let base = self.get(i.rs());
        let sum = self.b().ins().iadd_imm(base, i.signed().cast_signed());
        let address = if self.wide { sum } else { self.word(sum) };
        let offset = self.b().ins().iadd_imm(address, KSEG0_BASE.wrapping_neg().cast_signed());
        let direct = self.load(l.direct);
        let inside = self.b().ins().icmp(IntCC::UnsignedLessThan, offset, direct);
        let misaligned = self.b().ins().band_imm(offset, i64::from(bytes) - 1);
        let aligned = self.b().ins().icmp_imm(IntCC::Equal, misaligned, 0);
        let line = self.b().ins().ushr_imm(address, 4);
        let line = self.b().ins().band_imm(line, 511);
        let tag_at = self.b().ins().ishl_imm(line, 2);
        let tag = self.emit.load_region(DATA_TAGS, I32, tag_at);
        let tag = self.b().ins().band_imm(tag, i64::from(!DATA_DIRTY));
        let tag = self.b().ins().uextend(I64, tag);
        let want = self.b().ins().band_imm(offset, 0xFFFF_F000);
        let want = self.b().ins().bor_imm(want, i64::from(DATA_VALID));
        let has = self.b().ins().icmp(IntCC::Equal, tag, want);
        let now = self.now();
        let filled_at = self.load(l.filled_at);
        let filled = self.b().ins().icmp(IntCC::UnsignedGreaterThanOrEqual, now, filled_at);
        let quick = self.b().ins().band(inside, aligned);
        let quick = self.b().ins().band(quick, has);
        let quick = self.b().ins().band(quick, filled);
        self.or_exit(quick, pipe, Reason::SlowPath);
        // The wait after a store to the data cache (4.6.7), which also ends it.
        self.wait_after_store(store_wait);
        (address, tag_at)
    }

    /// The wait after a store: 1 cycle, and the store is forgotten.
    fn wait_after_store(&mut self, store_wait: Wait) {
        let l = self.layout;
        match store_wait {
            Wait::No => {}
            Wait::Yes => {
                self.store_constant(l.after_store, 0);
                let one = self.constant(1);
                self.add_now(one);
            }
            Wait::Dynamic(value) => {
                let (wait, go_on) = (self.b().create_block(), self.b().create_block());
                self.b().ins().brif(value, wait, &[], go_on, &[]);
                self.b().switch_to_block(wait);
                self.store_constant(l.after_store, 0);
                self.b().ins().jump(go_on, &[]);
                self.b().switch_to_block(go_on);
                self.add_now(value);
            }
        }
    }

    /// The place of an access's bytes in the data cache's words, which have the first byte of a word in their highest bits, on a
    /// little-endian host.
    fn data_index(&mut self, address: Value, bytes: u8) -> Value {
        let within = self.b().ins().band_imm(address, 0x1FFF);
        match bytes {
            1 => self.b().ins().bxor_imm(within, 3),
            2 => self.b().ins().bxor_imm(within, 2),
            _ => within,
        }
    }

    fn load_data(&mut self, i: Instruction, bytes: u8, signed: bool, pipe: Pipe, store_wait: Wait) {
        let (address, _) = self.quick_access(i, bytes, pipe, store_wait);
        let at = self.data_index(address, bytes);
        let value = match bytes {
            1 => self.emit.load_region(DATA_WORDS, I8, at),
            2 => self.emit.load_region(DATA_WORDS, n64_jit::ir::types::I16, at),
            4 => self.emit.load_region(DATA_WORDS, I32, at),
            _ => self.emit.load_region(DATA_WORDS, I64, at),
        };
        let value = match (bytes, signed) {
            (8, _) => self.b().ins().rotl_imm(value, 32),
            (_, true) => self.b().ins().sextend(I64, value),
            (_, false) => self.b().ins().uextend(I64, value),
        };
        self.set(i.rt(), value);
    }

    fn store_data(&mut self, i: Instruction, bytes: u8, pipe: Pipe, store_wait: Wait) {
        let value = self.get(i.rt());
        let (address, tag_at) = self.quick_access(i, bytes, pipe, store_wait);
        let at = self.data_index(address, bytes);
        let value = match bytes {
            1 => self.b().ins().ireduce(I8, value),
            2 => self.b().ins().ireduce(n64_jit::ir::types::I16, value),
            4 => self.b().ins().ireduce(I32, value),
            _ => self.b().ins().rotl_imm(value, 32),
        };
        self.emit.store_region(DATA_WORDS, at, value);
        let tag = self.emit.load_region(DATA_TAGS, I32, tag_at);
        let tag = self.b().ins().bor_imm(tag, i64::from(DATA_DIRTY));
        self.emit.store_region(DATA_TAGS, tag_at, tag);
        let count = self.var(self.instructions);
        let next = self.b().ins().iadd_imm(count, 1);
        self.store(self.layout.after_store, next);
    }
}

/// The index in the window of a branch's static target, if it has one there.
fn static_index(plan: &Unit, word: u32, at: usize) -> Option<usize> {
    crate::plan::static_target(word, plan.address(at)).and_then(|target| plan.index(target))
}
