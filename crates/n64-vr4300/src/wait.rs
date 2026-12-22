//! **Loops that wait are passed.** Games wait a lot: for an interrupt, in an idle loop, for a value in memory that only an
//! interrupt's handler changes, or for a time. Such a loop does the same thing again and again until something from outside comes, so its time can be
//! added at once.
//!
//! **What makes a loop a wait.** At a branch back, the processor is compared with what it was at the same branch the last time around:
//! the registers, CP0, CP1, the pipeline, the write buffer, the TLB, and the lines of the data cache that the round wrote to. Times are compared as how far
//! they are from now. And nothing may have happened in between that this does not show ([`Scratch::effects`](crate::processor::Scratch)): no miss of a cache, no
//! CACHE, no TLB instruction, no interrupt, no read of Random, no write of Count, Compare or Wired, and no use of the bus but for the accesses
//! below. Exceptions, ERET and MTC0 change only what is compared.
//!
//! **The processor between two runs** can also change what a loop sees: the interrupt pins and the timer's interrupt. So these count as effects too, when they
//! change something. Then a round that follows one that was found to be a wait, from the same place and without any effect, is one too, and is not compared again.
//!
//! **Then the next time around is the same,** as nothing that it uses can change: the caches only change by the processor itself, the
//! interrupt pins only in a call to the bus or between runs, and the timer's interrupt and all writes that wait are before the limit
//! of the run. So the time and the number of instructions of the whole rounds that end before that limit are added. Count and Random are
//! made from these, so they are as after each step. The last round is always run as usual, and so is all that comes after it.
//!
//! **Accesses that a loop may repeat** are those for which the bus says so ([`Bus::repeats`](crate::Bus::repeats)): registers whose access takes the same time
//! whenever it comes, which only the processor changes ([`Bus::kept`](crate::Bus::kept)), or which others change in a way that can be seen
//! ([`Bus::raised`](crate::Bus::raised)). The first are compared, and a change of the others is an effect. An idle loop that goes through the game's operating system turns
//! interrupts off and on in this way. The wait for the bus's clock depends on the time modulo 3 ([`crate::timing::to_sclock`]), so a round with such an access has to
//! have a multiple of 3 cycles. If one time around has not, several are taken as one round.
//!
//! **A round that reads Count, or whose registers or words of the cache move,** is not the same as the one before. [`crate::steps`] follows one such round, and says what moves
//! by how much, and for how many rounds it is certain that they all go the same way. Then rounds are passed in the same way, and what moves is moved on. One round
//! more than for other waits is run as usual after that, inside of what is certain, so that also those values are right that each round makes again. A
//! round that reads Count has to have an even number of cycles, as Count goes up with every second one.
//!
//! After a loop that turns out to be no wait, the next 4 to 256 branches back are left alone, as comparing costs time. One that was compared as a whole is
//! also kept, and left alone 1 to 2048 times after that.

use crate::buffer::Buffer;
use crate::cop0::Cop0;
use crate::cop1::Cop1;
use crate::processor::{Fault, Pipe, Registers, Vr4300};
use crate::steps::{Line, Moves, Steps, Wild};
use crate::tlb::Tlb;

/// How many instructions a round may have at most. Longer ones are no wait that this looks for.
const LONGEST: u64 = 1024;
/// How many branches back are left alone after a loop that is no wait, at first and at most.
const FIRST_SKIP: u32 = 4;
const LONGEST_SKIP: u32 = 256;
/// How many loops that were no wait are kept, and how often each is left alone at most before it is looked at as a whole again.
const KNOWN: usize = 64;
const LONGEST_REST: u16 = 2048;
/// How many lines of the data cache a round may write to.
const LOGGED_LINES: usize = 64;

/// Times and numbers of instructions that the processor keeps. Those from before a round do not matter in it any more, and the others are as far from
/// now in each round.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Kept {
    since: u64,
    filled_at: u64,
    free_at: u64,
    /// These two are numbers of instructions.
    after_store: u64,
    fault_at: u64,
}

impl Kept {
    const fn of(processor: &Vr4300) -> Self {
        let Pipe { since, filled_at, after_store, fault_at, .. } = processor.pipe;
        Self { since, filled_at, free_at: processor.buffer.free_at, after_store, fault_at }
    }

    const fn all(self) -> [u64; 5] {
        [self.since, self.filled_at, self.free_at, self.after_store, self.fault_at]
    }

    /// Whether nothing waits for any of them any more.
    const fn is_over(self, now: u64, instructions: u64) -> [bool; 5] {
        // `since` and `fault_at` only mean something while an access waits or there is a fault
        [true, self.filled_at <= now, self.free_at <= now, self.after_store < instructions, true]
    }
}

/// All that a round could depend on, but for the general registers and the caches.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rest {
    cop0: Cop0,
    cop1: Cop1,
    /// Without what [`Kept`] has.
    pipe: Pipe,
    buffer: Buffer,
    tlb: Tlb,
    linked: bool,
    is_stopped: bool,
    has_nmi: bool,
    /// [`Bus::kept`](crate::Bus::kept) after the last access.
    bus: u32,
    kept: Kept,
}

fn pipe_without_times(pipe: &Pipe) -> Pipe {
    Pipe { since: 0, filled_at: 0, after_store: 0, fault_at: 0, ..pipe.clone() }
}

impl Rest {
    fn of(processor: &Vr4300) -> Self {
        Self {
            cop0: processor.cop0.clone(),
            cop1: processor.cop1.clone(),
            pipe: pipe_without_times(&processor.pipe),
            buffer: Buffer { free_at: 0, ..processor.buffer.clone() },
            tlb: processor.tlb.clone(),
            linked: processor.registers.linked,
            is_stopped: processor.is_stopped,
            has_nmi: processor.has_nmi,
            bus: processor.scratch.bus_kept,
            kept: Kept::of(processor),
        }
    }

    fn is(&self, processor: &Vr4300) -> bool {
        self.cop0 == processor.cop0
            && self.pipe == pipe_without_times(&processor.pipe)
            && self.buffer == Buffer { free_at: 0, ..processor.buffer.clone() }
            && self.tlb == processor.tlb
            && self.linked == processor.registers.linked
            && self.is_stopped == processor.is_stopped
            && self.has_nmi == processor.has_nmi
            && self.bus == processor.scratch.bus_kept
    }
}

/// **For developers:** how much the processor waited, and how much of that was passed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitCounts {
    /// Branches back.
    pub branches_back: u64,
    /// How many of them were compared with the round before.
    pub compared: u64,
    /// Rounds that were found to be waits, and were run as usual.
    pub rounds_run: u64,
    /// Their cycles.
    pub cycles_run: u64,
    /// Rounds that were passed.
    pub rounds_passed: u64,
    /// Their cycles.
    pub cycles_passed: u64,
    /// Rounds that were followed for what moves in them ([`crate::steps`]).
    pub followed: u64,
    /// How many of them were waits.
    pub moving: u64,
    /// Cycles that were passed in loops in which something moves, and in loops that use the bus. They are in `cycles_passed` too.
    pub cycles_moving: u64,
    /// The same for loops that use the bus.
    pub cycles_with_bus: u64,
}

/// What is known of the loop that the last branch back is in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    /// Nothing: there is no loop, or it was left.
    #[default]
    Nothing,
    /// It was at this place once, or came back to it once with other registers.
    Seen,
    /// The next round is compared as a whole.
    Compares,
    /// The next round is followed.
    Follows,
    /// The last round was found to be a wait.
    Waits,
}

/// A loop that was compared or followed, and is no wait.
#[derive(Clone, Copy, Debug, Default)]
struct Known {
    /// The lower half of [`Watch::pc`].
    pc: u32,
    /// How often it is left alone from now on, and the next time.
    rest: u16,
    next: u16,
}

/// What is kept of the last branch back. **It is no state:** not saved, and equal to any other.
#[derive(Clone, Debug)]
pub struct Watch {
    /// Whether waits are passed, and not only counted.
    pub passes: bool,
    stage: Stage,
    /// The address of the delay slot after the branch.
    pc: u64,
    effects: u64,
    now: u64,
    instructions: u64,
    registers: Registers,
    /// How many cycles and instructions a round has, or none before the first one.
    round: (u64, u64),
    /// The rest, for a round that is compared.
    rest: Option<Box<Rest>>,
    /// The lines of the data cache that were written to since the anchor, as they were before that.
    lines: Vec<Line>,
    /// Which lines these are.
    logged: [u64; 8],
    /// The lines are noted.
    logs: bool,
    /// The round read Count.
    reads_count: bool,
    /// The round used the bus, with accesses that may be repeated.
    pub(crate) uses_bus: bool,
    /// The round that is followed.
    pub(crate) steps: Option<Box<Steps>>,
    /// What moves in each round, and for how many rounds from the last branch back it is certain that they go the same way.
    moving: Moves,
    is_moving: bool,
    left: u64,
    /// Which of [`Kept`]'s times move with the rounds.
    times: [bool; 5],
    pub(crate) skip: u32,
    next_skip: u32,
    known: Box<[Known; KNOWN]>,
    /// What was counted.
    pub counts: WaitCounts,
}

impl Watch {
    /// A watch that passes waits, or only counts them.
    pub(crate) fn new(passes: bool) -> Self {
        Self {
            passes,
            stage: Stage::Nothing,
            pc: 0,
            effects: 0,
            now: 0,
            instructions: 0,
            registers: Registers::default(),
            round: (0, 0),
            rest: None,
            lines: Vec::new(),
            logged: [0; 8],
            logs: false,
            reads_count: false,
            uses_bus: false,
            steps: None,
            moving: Moves::default(),
            is_moving: false,
            left: 0,
            times: [false; 5],
            skip: 0,
            next_skip: FIRST_SKIP,
            known: Box::new([Known::default(); KNOWN]),
            counts: WaitCounts::default(),
        }
    }

    /// What is known of the loop with this delay slot.
    fn known(&mut self, pc: u64) -> &mut Known {
        let known = &mut self.known[(pc >> 2) as usize % KNOWN];
        if known.pc != pc as u32 {
            *known = Known { pc: pc as u32, rest: 0, next: 1 };
        }
        known
    }

    /// Whether the loop at this place was no wait a short time ago.
    fn is_known(&mut self, pc: u64) -> bool {
        let known = self.known(pc);
        let rests = known.rest != 0;
        known.rest = known.rest.saturating_sub(1);
        rests
    }

    /// The loop was looked at as a whole, and is no wait.
    fn refuse(&mut self) {
        let known = self.known(self.pc);
        known.rest = known.next;
        known.next = (known.next * 2).min(LONGEST_REST);
        self.give_up();
    }

    /// Whether a store to the data cache has to be noted.
    #[inline(always)]
    pub(crate) const fn is_watching(&self) -> bool {
        self.logs
    }

    /// The round read Count.
    pub(crate) const fn read_count(&mut self) {
        self.reads_count = true;
    }

    /// Nothing is known of a loop any more.
    fn forget(&mut self) {
        self.stage = Stage::Nothing;
        self.logs = false;
        self.steps = None;
        self.uses_bus = false;
        self.reads_count = false;
    }

    /// The loop is no wait. It is looked at again later.
    fn give_up(&mut self) {
        self.forget();
        self.skip = self.next_skip;
        self.next_skip = (self.next_skip * 2).min(LONGEST_SKIP);
    }

    /// **Compiled code runs from here, which does not say what it changes.** So nothing holds of a loop that the interpreter was in, and a round that is followed ends:
    /// it keeps the limit at 0, at which compiled code would come back here for ever.
    pub(crate) fn leave_interpreter(&mut self) {
        match self.stage {
            Stage::Nothing => {}
            Stage::Compares | Stage::Follows => self.refuse(),
            Stage::Seen | Stage::Waits => self.forget(),
        }
    }

    /// The lines that are written to from now on are noted.
    fn log(&mut self) {
        self.logs = true;
        self.lines.clear();
        self.logged = [0; 8];
    }
}

impl PartialEq for Watch {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Watch {}

impl Vr4300 {
    /// Keeps a line of the data cache as it is, before a store changes it.
    #[inline(never)]
    pub(crate) fn note_dcache_write(&mut self, line: usize) {
        let watch = &mut self.scratch.watch;
        let (word, bit) = (line / 64, 1 << (line % 64));
        if watch.logged[word] & bit != 0 {
            return;
        }
        if watch.effects != self.scratch.effects
            || self.instructions - watch.instructions > LONGEST
            || watch.lines.len() == LOGGED_LINES
        {
            watch.forget();
            return;
        }
        watch.logged[word] |= bit;
        watch.lines.push(Line {
            line: line as u16,
            tag: self.data.tags[line],
            words: self.data.line_words(line),
        });
    }

    /// Whether every line that the round wrote to is as it was.
    fn dcache_unchanged(&self) -> bool {
        self.scratch.watch.lines.iter().all(|kept| {
            let line = usize::from(kept.line);
            self.data.tags[line] == kept.tag && self.data.line_words(line) == kept.words
        })
    }

    /// Follows the current instruction, while a round is followed for what moves in it.
    #[inline(never)]
    pub(crate) fn follow(&mut self) {
        if self.scratch.watch.effects != self.scratch.effects {
            self.scratch.watch.refuse();
        } else if let Some(mut steps) = self.scratch.watch.steps.take() {
            // Also a round that is not covered is run to its end, to see which values do not move by a step
            steps.follow(self);
            self.scratch.watch.steps = Some(steps);
        }
    }

    /// A round begins here.
    fn anchor(&mut self, stage: Stage) {
        let watch = &mut self.scratch.watch;
        watch.stage = stage;
        (watch.pc, watch.effects) = (self.pipe.pc, self.scratch.effects);
        (watch.now, watch.instructions) = (self.now, self.instructions);
        watch.registers.clone_from(&self.registers);
        watch.reads_count = false;
        watch.uses_bus = false;
        watch.logs = false;
        watch.steps = None;
        if stage != Stage::Seen {
            watch.log();
            let rest = Rest::of(self);
            match &mut self.scratch.watch.rest {
                Some(kept) => **kept = rest,
                kept @ None => *kept = Some(Box::new(rest)),
            }
        }
    }

    /// Whether all but the registers, CP1 and the data cache is as at the start of the round. It also gives which times moved with it.
    fn came_back(&self, round: (u64, u64)) -> Option<[bool; 5]> {
        let watch = &self.scratch.watch;
        let rest = watch.rest.as_ref()?;
        if !rest.is(self) {
            return None;
        }
        let was_over = rest.kept.is_over(watch.now, watch.instructions);
        let (before, after) = (rest.kept.all(), Kept::of(self).all());
        let mut moved = [false; 5];
        for n in 0..5 {
            let by = if n < 3 { round.0 } else { round.1 };
            moved[n] = after[n] != before[n];
            if moved[n] && after[n].wrapping_sub(before[n]) != by || !moved[n] && !was_over[n] {
                return None;
            }
        }
        Some(moved)
    }

    /// A branch back was taken, and its delay slot is the current instruction.
    #[inline(never)]
    pub(crate) fn branched_back(&mut self) {
        let watch = &mut self.scratch.watch;
        watch.counts.branches_back += 1;
        if watch.skip != 0 {
            watch.skip -= 1;
            return;
        }
        let round = (self.now - watch.now, self.instructions - watch.instructions);
        let still_within = watch.stage != Stage::Nothing
            && watch.effects == self.scratch.effects
            && round.1 <= LONGEST;
        // An inner branch back (such as a helper call's return) leaves the outer anchor in place so multi-branch loops are caught.
        if still_within && watch.pc != self.pipe.pc {
            return;
        }
        let clean = !self.cop0.is_waiting()
            && self.pipe.fault == Fault::None
            && !self.pipe.is_waiting
            && self.buffer.count == 0;
        if !clean {
            if !still_within {
                self.scratch.watch.forget();
            }
            return;
        }
        if !still_within {
            self.scratch.watch.round = (0, 0);
            self.anchor(Stage::Seen);
            return;
        }
        // The next time around does the same only if it begins at the same place of the bus's clock and of Count
        if watch.uses_bus && !round.0.is_multiple_of(3)
            || watch.reads_count && !round.0.is_multiple_of(2)
        {
            return;
        }
        let before = std::mem::replace(&mut watch.round, round);
        let same_round = before == round;
        match watch.stage {
            Stage::Nothing => {}
            Stage::Waits => {
                if same_round {
                    self.waits();
                } else {
                    self.anchor(Stage::Seen);
                }
            }
            Stage::Seen => {
                // Without the same registers, only a round that took as long as the one before is looked at
                let looks = same_round || !watch.reads_count && watch.registers == self.registers;
                if !looks && before == (0, 0) {
                    self.anchor(Stage::Seen);
                } else if looks && !watch.is_known(self.pipe.pc) {
                    self.anchor(Stage::Compares);
                } else {
                    watch.give_up();
                }
            }
            Stage::Compares => {
                watch.counts.compared += 1;
                match self.came_back(round) {
                    Some(times) => self.compared(times),
                    None => self.scratch.watch.refuse(),
                }
            }
            Stage::Follows => {
                let times = self.came_back(round).filter(|_| same_round);
                let steps = self.scratch.watch.steps.take();
                let watch = &self.scratch.watch;
                let (Some(times), Some(steps), Some(rest)) = (times, steps, &watch.rest) else {
                    self.scratch.watch.refuse();
                    return;
                };
                let Some(moving) = steps.finish(self, &rest.cop1) else {
                    match steps.wild(self, &watch.lines) {
                        Some(wild) => self.follow_next(wild),
                        None => self.scratch.watch.refuse(),
                    }
                    return;
                };
                let watch = &mut self.scratch.watch;
                watch.counts.moving += 1;
                (watch.left, watch.is_moving) = (moving.rounds.saturating_add(1), true);
                watch.moving = moving;
                self.found(times);
            }
        }
    }

    /// The round came back to the same place, with all but the registers, CP1 and the data cache as before. If these are too, it is a wait. If not, the next
    /// one is followed.
    fn compared(&mut self, times: [bool; 5]) {
        let watch = &self.scratch.watch;
        let Some(rest) = &watch.rest else { return };
        let is_same = watch.registers == self.registers && rest.cop1 == self.cop1;
        if !watch.reads_count && is_same && self.dcache_unchanged() {
            self.scratch.watch.is_moving = false;
            self.found(times);
            return;
        }
        if self.scratch.careful {
            self.scratch.watch.refuse();
            return;
        }
        self.follow_next(Wild::default());
    }

    /// The next round is followed. The last one is compared with it for the steps.
    fn follow_next(&mut self, wild: Wild) {
        let watch = &self.scratch.watch;
        let Some(rest) = &watch.rest else { return };
        let before = (&watch.registers, &rest.cop1);
        let steps = Steps::new(self, before, &watch.lines, watch.round.0, wild);
        self.anchor(Stage::Follows);
        self.scratch.watch.counts.followed += 1;
        self.scratch.watch.steps = Some(Box::new(steps));
        // Everything is looked at before each instruction
        self.scratch.limit = 0;
    }

    /// The round that ends here was a wait.
    fn found(&mut self, times: [bool; 5]) {
        let watch = &mut self.scratch.watch;
        watch.stage = Stage::Waits;
        watch.times = times;
        watch.logs = false;
        watch.next_skip = FIRST_SKIP;
        *watch.known(watch.pc) = Known::default();
        self.waits();
    }

    /// The round since the last branch back was a wait. Whole rounds that end before the limit are passed.
    fn waits(&mut self) {
        let limit = self.scratch.limit;
        let watch = &mut self.scratch.watch;
        let (cycles, instructions) = watch.round;
        watch.counts.rounds_run += 1;
        watch.counts.cycles_run += cycles;
        if watch.is_moving {
            watch.left -= 1;
            if watch.left == 0 {
                watch.round = (0, 0);
                self.anchor(Stage::Seen);
                return;
            }
        }
        if watch.passes && !self.scratch.careful && cycles != 0 && limit > self.now + cycles {
            // The last round ends before the limit, so that nothing in it could have stopped.
            let mut rounds = (limit - self.now - 1) / cycles;
            if watch.is_moving {
                // One more is run as usual, and goes the same way
                rounds = rounds.min(watch.left) - 1;
                watch.left -= rounds;
            }
            let added_cycles = rounds * cycles;
            let added_instructions = rounds * instructions;
            watch.counts.rounds_passed += rounds;
            watch.counts.cycles_passed += added_cycles;
            watch.counts.cycles_moving += if watch.is_moving { added_cycles } else { 0 };
            watch.counts.cycles_with_bus += if watch.uses_bus { added_cycles } else { 0 };
            self.now += added_cycles;
            self.instructions += added_instructions;
            let times = [
                &mut self.pipe.since,
                &mut self.pipe.filled_at,
                &mut self.buffer.free_at,
                &mut self.pipe.after_store,
                &mut self.pipe.fault_at,
            ];
            for (n, (time, moves)) in times.into_iter().zip(watch.times).enumerate() {
                if moves {
                    *time += if n < 3 { added_cycles } else { added_instructions };
                }
            }
            if watch.is_moving && rounds != 0 {
                let moving = std::mem::take(&mut watch.moving);
                let left = watch.left + rounds;
                self.move_all(&moving, left, rounds);
                self.scratch.watch.moving = moving;
            }
        }
        let watch = &mut self.scratch.watch;
        (watch.now, watch.instructions) = (self.now, self.instructions);
    }

    /// **While the processor is in a loop that waits,** the time before which it does nothing but go around it, as long as what it sees from outside
    /// stays as it is and the bus's stop is later: the timer's interrupt, a write that waits, or a round that could go another way. Then a console need
    /// not run it for stops that change nothing that it sees: a later run with the same pins does what all of the runs in between would have done (how a
    /// run is cut makes no difference). `None` when it is not in a wait that was found, or waits are not passed.
    ///
    /// What it sees from outside are the interrupt pins, and [`Bus::raised`](crate::Bus::raised) if it [uses the bus](Vr4300::wait_uses_bus).
    #[must_use]
    pub fn waits_until(&self) -> Option<u64> {
        let watch = &self.scratch.watch;
        // A loop that uses the bus can be stopped in the middle of an access that it repeats. Its writes that wait are such accesses, too
        let is_settled = watch.uses_bus
            || !self.cop0.is_waiting() && !self.pipe.is_waiting && self.buffer.count == 0;
        let waits = watch.passes
            && watch.stage == Stage::Waits
            && watch.effects == self.scratch.effects
            && !self.scratch.careful
            && !self.has_nmi
            && !self.is_stopped
            && self.pipe.fault == Fault::None
            && is_settled;
        let certain = if watch.is_moving {
            watch.now.saturating_add(watch.left.saturating_mul(watch.round.0))
        } else {
            u64::MAX
        };
        waits.then(|| self.cop0.timer_at.min(certain))
    }

    /// Whether the wait that was found makes accesses to the bus that it may repeat. Then it holds only while [`Bus::raised`](crate::Bus::raised)
    /// stays the same, and the interrupt pins can change within a round.
    #[must_use]
    pub fn wait_uses_bus(&self) -> bool {
        self.scratch.watch.uses_bus
    }

    /// **The interrupt pins as it last saw them,** as [`crate::Bus::interrupts`] gives them. [`Vr4300::waits_until`] holds only while the
    /// bus's pins are these: when they changed while it was not running, it has not seen it yet, and has to be run.
    #[must_use]
    pub const fn pins(&self) -> u8 {
        (self.cop0.pins >> 10) as u8
    }

    /// The same for [`crate::Bus::raised`], for a wait that uses the bus.
    #[must_use]
    pub const fn raised(&self) -> u32 {
        self.scratch.bus_raised
    }

    /// **For developers:** whether waits are passed. Without, they are only counted. Nothing but the speed may differ.
    pub fn pass_waits(&mut self, passes: bool) {
        self.scratch.watch.passes = passes;
    }

    /// **For developers:** what was counted of waits since the processor was made.
    #[must_use]
    pub fn wait_counts(&self) -> WaitCounts {
        self.scratch.watch.counts
    }
}
