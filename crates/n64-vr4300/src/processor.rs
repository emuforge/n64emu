//! The processor's state, and how it goes from one instruction to the next.
//!
//! # Where an instruction is
//!
//! The pipeline moves all of its stages at once, and stands still as a whole (4.6). So there is one time for all of
//! it. Between two steps, `now` is the cycle in which the current instruction would enter DC, if its EX takes one cycle. The one
//! before it has then left DC, and the next one has been fetched, with the time that this took. So:
//!
//! - **The next instruction is always fetched already.** A store or a CACHE instruction cannot change it any more.
//!   Its line of the cache is filled before the current instruction uses memory.
//! - **EX goes on while DC and RF wait** (4.6.1, 4.7.3). `waited` is how long they did, so a long
//!   instruction is done sooner by that time. RF starts to wait only when DC is done (4.7.3).
//! - **An interlock** (4.6.5, 7.5.6) starts when DC is done, as it needs DC's result. EX starts after it.
//! - **An interrupt is taken in DC** (figure 4-12), so after the cycles that the current instruction needs in EX.
//!
//! A step starts with EX and DC of the current instruction, and ends with the fetch of the one after the next.
//! `waits for its turn`: a step that would use the bus at or after the stop does not. It
//! leaves everything as it is, and goes on from there in the next run ([`Stage`]).

use forge_state::state_enum;

use crate::buffer::Buffer;
use crate::cache::{DataCache, InstructionCache};
use crate::cop0::{self, Cop0, status};
use crate::cop1::Cop1;
use crate::instruction::{self, Existence, Instruction, Kind, Needs};
use crate::space::{Mode, SEGMENT, Space};
use crate::tlb::Tlb;
use crate::wait::Watch;
use crate::{Bus, timing};

/// An exception (table 6-2 and 6.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    /// An interrupt.
    Interrupt,
    /// A store to a page that cannot be written to.
    Modified,
    /// No entry of the TLB has the address. With [`Cause::Store`], it was a store.
    Miss(Cause),
    /// The TLB's entry for the address is not valid.
    Invalid(Cause),
    /// The address is not a multiple of the size, or not allowed in this mode.
    Address(Cause),
    /// The bus answered an instruction fetch with an error.
    FetchBus,
    /// The bus answered a load or a store with an error.
    DataBus,
    /// SYSCALL.
    Syscall,
    /// BREAK.
    Break,
    /// An instruction that does not exist.
    Reserved,
    /// A coprocessor that is not usable.
    Unusable(u8),
    /// An integer overflow.
    Overflow,
    /// A trap instruction's condition is true.
    Trap,
    /// A floating point exception.
    Float,
    /// WatchLo has the address.
    Watch,
}

/// What an address was used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A load, an instruction fetch or CACHE.
    Load,
    /// A store.
    Store,
}

impl Exception {
    /// Its number in Cause (table 6-2).
    const fn code(self) -> u32 {
        match self {
            Self::Interrupt => 0,
            Self::Modified => 1,
            Self::Miss(Cause::Load) | Self::Invalid(Cause::Load) => 2,
            Self::Miss(Cause::Store) | Self::Invalid(Cause::Store) => 3,
            Self::Address(Cause::Load) => 4,
            Self::Address(Cause::Store) => 5,
            Self::FetchBus => 6,
            Self::DataBus => 7,
            Self::Syscall => 8,
            Self::Break => 9,
            Self::Reserved => 10,
            Self::Unusable(_) => 11,
            Self::Overflow => 12,
            Self::Trap => 13,
            Self::Float => 15,
            Self::Watch => 23,
        }
    }
}

/// Why an instruction did not end as usual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    /// It raised an exception, and changed nothing else.
    Raised(Exception),
    /// It has not done anything yet but let time go by. It starts again when its turn comes.
    Paused,
    /// It was ERET.
    Returned,
}

/// Where a program goes on. It is a value of its own, and no part of the processor, as nothing needs it after the step.
#[derive(Clone, Copy, Debug)]
pub struct Flow {
    /// The address of the instruction after the next one.
    pub after: u64,
    /// Bit 0: whether the current instruction is a branch or a jump.
    /// Bit 1: whether it is a branch or jump back (`after <= pc`).
    pub flags: u8,
}

/// What an instruction gives.
pub type Outcome<T = ()> = Result<T, Halt>;

/// A fault of the next instruction's fetch. It is raised when that instruction's turn comes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    /// None.
    #[default]
    None,
    /// An address error.
    Address,
    /// No entry of the TLB has the address.
    Miss,
    /// The entry is not valid.
    Invalid,
    /// The bus answered with an error.
    Bus,
    /// The instruction was not fetched at all, as the one before it would raise an exception in EX, which comes first (4.7.3).
    /// If that does not happen after all, it is fetched then.
    Unfetched,
}

state_enum!(Fault { None, Address, Miss, Invalid, Bus, Unfetched });

/// What has to be done first when the processor goes on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    /// The current instruction, from its start.
    #[default]
    Start,
    /// The current instruction's access to memory waits for its turn on the bus. What comes before that is done.
    Data,
    /// Fetching the current instruction and the next one, as after an exception.
    Refill,
    /// Fetching the next instruction.
    Fetch,
}

state_enum!(Stage { Start, Data, Refill, Fetch });

/// The general registers and what belongs to them (1.4.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Registers {
    /// The general registers. The first one is always 0.
    pub general: [u64; 32],
    /// HI.
    pub hi: u64,
    /// LO.
    pub lo: u64,
    /// LLbit.
    pub linked: bool,
}

/// The instructions in the pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Pipe {
    /// The current instruction's address.
    pub pc: u64,
    /// The next instruction's address: after a branch, its delay slot's.
    pub next: u64,
    /// What the instruction before the current one gives too late for an EX that starts at once.
    pub needed: Needs,
    /// How many cycles DC and RF have waited, while the current instruction could go on in EX.
    pub waited: u64,
    /// How many of them RF has waited, after DC was done.
    pub waited_fetch: u64,
    /// The instruction that stands still if it uses the data cache, as the one before it stored there. They are counted as in
    /// `Vr4300::instructions`. 0 if there is none.
    pub after_store: u64,
    /// When all of `filling` has come.
    pub filled_at: u64,
    /// The data cache's line whose last two words were last to come.
    pub filling: u32,
    /// The current instruction.
    pub word: u32,
    /// The next instruction.
    pub next_word: u32,
    /// Whether the current instruction is in a delay slot.
    pub delayed: bool,
    /// What is wrong with the instruction `fault_at`.
    pub fault: Fault,
    /// Which instruction that is.
    pub fault_at: u64,
    /// What has to be done first.
    pub stage: Stage,
    /// Whether `since` is the time at which the access began that waits for its turn.
    pub is_waiting: bool,
    /// When it began.
    pub since: u64,
}

impl Default for Pipe {
    fn default() -> Self {
        Self {
            pc: RESET,
            next: RESET + 4,
            needed: 0,
            waited: 0,
            waited_fetch: 0,
            after_store: 0,
            filled_at: 0,
            filling: 0,
            word: 0,
            next_word: 0,
            delayed: false,
            fault: Fault::None,
            fault_at: 0,
            stage: Stage::Refill,
            is_waiting: false,
            since: 0,
        }
    }
}

/// Where resets and NMIs go (6.4.2).
const RESET: u64 = 0xFFFF_FFFF_BFC0_0000;
/// The base of the other vectors, with BEV = 0 and 1.
const VECTORS: [u64; 2] = [0xFFFF_FFFF_8000_0000, 0xFFFF_FFFF_BFC0_0200];

/// How many translations are remembered for loads and stores.
pub(crate) const PAGES: usize = 512;
/// Bit in [`Remembered::info`] marking a cached page.
const PAGE_CACHED: u32 = 1;
/// Bit in [`Remembered::info`] marking a writable page.
const PAGE_DIRTY: u32 = 2;

/// A translation that is remembered.
#[derive(Clone, Copy, Debug, Default)]
pub struct Remembered {
    /// The address's bits from 12 on.
    pub page: u64,
    /// The generation in which this entry was recorded (matches [`Scratch::pages_epoch`]).
    pub epoch: u32,
    /// The physical address of these 4 KB (bits 31..12), plus [`PAGE_CACHED`] and [`PAGE_DIRTY`].
    pub info: u32,
}

impl Remembered {
    /// Records a valid 4 KB page for `epoch`.
    #[inline(always)]
    pub(crate) const fn new(
        page: u64,
        epoch: u32,
        physical: u32,
        cached: bool,
        dirty: bool,
    ) -> Self {
        let flags = (if cached { PAGE_CACHED } else { 0 }) | (if dirty { PAGE_DIRTY } else { 0 });
        Self { page, epoch, info: (physical & !0xFFF) | flags }
    }

    /// Physical 4 KB frame base (`bits 31..12`).
    #[inline(always)]
    pub(crate) const fn physical(self) -> u32 {
        self.info & !0xFFF
    }

    /// Whether the caches are used for this page.
    #[inline(always)]
    pub(crate) const fn cached(self) -> bool {
        self.info & PAGE_CACHED != 0
    }

    /// Whether stores are permitted without a TLB Modification exception.
    #[inline(always)]
    pub(crate) const fn dirty(self) -> bool {
        self.info & PAGE_DIRTY != 0
    }
}

/// Cached [`Instruction::needs`] masks for the current `FR` mode, indexed by `(pc >> 2) & 4095`.
/// **It is no state:** it is not saved, and equal to any other.
#[derive(Clone, Debug)]
#[repr(C)]
pub struct NeedsCache {
    /// The words of `needs` (placed before `needs` so the two arrays are 16 KB apart, avoiding 32 KB L1d set aliasing).
    pub words: [u32; 4096],
    /// What [`Instruction::needs`] gave for the word in `words` at the same place.
    pub needs: [Needs; 4096],
    /// Whether `needs` was computed with FR = 1.
    pub fr: bool,
    /// Remembered virtual-to-physical translations (kept out of [`Scratch`] so hot scalar processor fields stay within one 4 KB page).
    pub pages: [Remembered; PAGES],
}

impl Default for NeedsCache {
    fn default() -> Self {
        Self { words: [0; 4096], needs: [0; 4096], fr: true, pages: [Remembered::default(); PAGES] }
    }
}

impl PartialEq for NeedsCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for NeedsCache {}

/// What is found again at any time, or only used inside of a step. **It is no state:** it is not saved, and equal to any other.
#[derive(Clone, Debug)]
#[repr(C)]
pub struct Scratch {
    /// Nothing has to be looked at before this time. It can be too early, and never too late.
    pub limit: u64,
    /// The address of the cached line that instructions come from, divided by 32. All bits are set if there is none.
    pub fetch_line: u64,
    /// How much of kseg0 loads and stores can use without looking at anything but the cache: all of it or nothing.
    pub direct: u64,
    /// How much of `kuseg`/`xuseg` loads and stores can use directly via [`Scratch::pages`] and the data cache, or 0.
    pub user_direct: u64,
    /// `SEGMENT >> 2` if a fetch from kseg0 can use the instruction cache directly (and no fetch fault is pending), or 0.
    pub fetch_direct: u64,
    /// Virtual page numbers (`pc >> 12`, in `kuseg`/`xuseg`) that `tlb.micro` caches for direct instruction fetch, or `u64::MAX`.
    pub fetch_user_page: [u64; 2],
    /// How many cycles of its EX the current instruction has had already.
    pub ahead: u64,
    /// Expected `code.tags[line]` values for `fetch_user_page`.
    pub fetch_user_tag: [u32; 2],
    /// Current generation of [`Scratch::pages`], at least 1.
    pub pages_epoch: u32,
    /// Whether an instruction fetch from the user's segment can use the micro-TLB without looking at anything else.
    pub fetches_user: bool,
    /// Whether 64-bit instructions exist now.
    pub wide: bool,
    /// Whether the instruction may only go as far as DC.
    pub probing: bool,
    /// Whether the order of bytes is reversed now.
    pub reversed: bool,
    /// Whether to look at everything before each instruction, and to take no shortcut.
    pub careful: bool,
    /// What addresses mean now.
    pub space: Space,
    /// Where ERET goes.
    pub target: u64,
    /// The address that an exception is about.
    pub bad_address: u64,
    /// Until when the processor runs at most.
    pub until: u64,
    /// When the bus was last used.
    pub used_at: u64,
    /// A number that changes with all that a loop that waits may not do ([`crate::wait`]).
    pub effects: u64,
    /// The last branch back, to find loops that wait.
    pub watch: Watch,
    /// [`Bus::kept`] and [`Bus::raised`] after the last access that a loop may repeat.
    pub bus_kept: u32,
    pub bus_raised: u32,
}

impl PartialEq for Scratch {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Scratch {}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            limit: 0,
            fetch_line: u64::MAX,
            direct: 0,
            user_direct: 0,
            fetch_direct: 0,
            fetch_user_page: [u64::MAX; 2],
            ahead: 0,
            fetch_user_tag: [0; 2],
            pages_epoch: 1,
            fetches_user: false,
            wide: true,
            probing: false,
            reversed: false,
            careful: false,
            space: Space {
                mode: Mode::Kernel,
                wide: false,
                error_level: true,
                kseg0_cached: false,
            },
            target: 0,
            bad_address: 0,
            until: 0,
            used_at: 0,
            effects: 0,
            watch: Watch::new(true),
            bus_kept: 0,
            bus_raised: 0,
        }
    }
}

/// The processor. [The crate's page](crate) says how it is used.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Vr4300 {
    // It is not next to `instructions`, as the compiler then reads both at once, also right after only one was written.
    pub(crate) now: u64,
    pub(crate) scratch: Scratch,
    /// How many instructions have ended, and 1. It is the current one's number.
    pub(crate) instructions: u64,
    pub(crate) pipe: Pipe,
    pub(crate) registers: Registers,
    pub(crate) cop1: Cop1,
    pub(crate) cop0: Cop0,
    pub(crate) buffer: Buffer,
    /// A read has no answer. Only a cold or a soft reset helps.
    pub(crate) is_stopped: bool,
    /// An NMI has come, and was not taken yet.
    pub(crate) has_nmi: bool,
    pub(crate) tlb: Tlb,
    pub(crate) data: DataCache,
    pub(crate) code: InstructionCache,
    pub(crate) needs_cache: NeedsCache,
}

impl Default for Vr4300 {
    fn default() -> Self {
        Self::new()
    }
}

impl Vr4300 {
    /// A processor at cycle 0, right after a cold reset. **What that leaves undefined is 0 here,** and the caches and the TLB are
    /// empty (6.4.4). On a console, all of that has any value.
    #[must_use]
    pub fn new() -> Self {
        let mut this = Self {
            now: 0,
            instructions: 1,
            scratch: Scratch::default(),
            pipe: Pipe::default(),
            registers: Registers::default(),
            cop1: Cop1::default(),
            cop0: Cop0::default(),
            buffer: Buffer::default(),
            is_stopped: false,
            has_nmi: false,
            tlb: Tlb::default(),
            data: DataCache::EMPTY,
            code: InstructionCache::EMPTY,
            needs_cache: NeedsCache::default(),
        };
        this.cold_reset();
        // Count and Compare are both 0. An interrupt at once would only come from that.
        this.cop0.timer_at = 1 << 33;
        this
    }

    /// The time, in cycles. It can be past the stop of the last [`Vr4300::run`].
    #[inline]
    #[must_use]
    pub const fn now(&self) -> u64 {
        self.now
    }

    /// How many instructions have ended. One that raised an exception has not, and a delay slot that does nothing has.
    #[inline]
    #[must_use]
    pub const fn instructions(&self) -> u64 {
        self.instructions - 1
    }

    /// The address of the current instruction, which is the next one to be run.
    #[inline]
    #[must_use]
    pub const fn pc(&self) -> u64 {
        self.pipe.pc
    }

    /// Does nothing until this cycle, as if it had waited for the bus all the time, and goes on from there. Count goes on with the time. An
    /// earlier cycle changes nothing. It is for a start that leaves the processor as a program that took this long would.
    pub const fn wait_until(&mut self, cycle: u64) {
        if cycle > self.now {
            self.now = cycle;
        }
    }

    /// Goes to an address. Nothing that was fetched is used. It is for starting a program, and takes no time.
    pub const fn set_pc(&mut self, address: u64) {
        self.scratch.effects += 1;
        self.go_to(address, 0);
    }

    /// The word of the current instruction, or nothing while it has not been fetched, as after an exception.
    #[must_use]
    pub const fn word(&self) -> Option<u32> {
        if matches!(self.pipe.stage, Stage::Refill) { None } else { Some(self.pipe.word) }
    }

    /// **Whether a program goes on from here as it does from `other`,** but for how long things take, and as long as it sees nothing of the
    /// time: Count, Random and the interrupts. All that instructions use is compared, with both caches. It says no while something is
    /// under way: an access, a write that waits, a fault, or an NMI.
    #[must_use]
    pub fn goes_on_like(&self, other: &Self) -> bool {
        let is_settled = |one: &Self| {
            !one.pipe.is_waiting
                && one.pipe.stage != Stage::Data
                && one.pipe.fault == Fault::None
                && one.buffer.count == 0
                && !one.cop0.is_waiting()
                && !one.is_stopped
                && !one.has_nmi
        };
        let pipe = |one: &Self| {
            let Pipe { pc, next, word, next_word, delayed, stage, .. } = one.pipe;
            (pc, next, word, next_word, delayed, stage)
        };
        pipe(self) == pipe(other)
            && self.registers == other.registers
            && is_settled(self)
            && is_settled(other)
            && self.cop0 == other.cop0
            && self.cop1 == other.cop1
            && self.tlb == other.tlb
            && self.data == other.data
            && self.code == other.code
    }

    /// A general register. Numbers are taken modulo 32.
    #[inline]
    #[must_use]
    pub const fn register(&self, number: usize) -> u64 {
        self.registers.general[number & 31]
    }

    /// Sets a general register. The first one stays 0.
    #[inline]
    pub const fn set_register(&mut self, number: usize, value: u64) {
        self.scratch.effects += 1;
        self.registers.general[number & 31] = value;
        self.registers.general[0] = 0;
    }

    /// HI and LO.
    #[must_use]
    pub const fn hi_lo(&self) -> (u64, u64) {
        (self.registers.hi, self.registers.lo)
    }

    /// Sets HI and LO.
    pub const fn set_hi_lo(&mut self, hi: u64, lo: u64) {
        self.scratch.effects += 1;
        self.registers.hi = hi;
        self.registers.lo = lo;
    }

    /// A register of CP0, as DMFC0 would read it. What MTC0 wrote right before is not there yet.
    #[must_use]
    pub const fn system(&self, number: usize) -> u64 {
        self.cop0.read(number, self.now, self.instructions)
    }

    /// Writes a register of CP0 as DMTC0 does, and at once.
    pub fn set_system(&mut self, number: usize, value: u64) {
        self.scratch.effects += 1;
        self.set_system_internal(number, value);
    }

    /// Writes a register of CP0 as DMTC0 does, without noting an external effect.
    pub(crate) fn set_system_internal(&mut self, number: usize, value: u64) {
        let asid = self.cop0.asid();
        self.cop0.write(number, value, self.now, self.instructions);
        if self.cop0.asid() != asid {
            self.forget_pages();
            // **A guess:** nothing says that the micro-TLB knows about address spaces.
            self.tlb.forget();
        }
        self.refresh();
    }

    /// All 64 bits of a floating point register. With FR = 0, an even one has its own 32 bits in the lower half, and those
    /// of the odd one after it in the upper half.
    #[must_use]
    pub const fn float(&self, number: usize) -> u64 {
        self.cop1.registers[number & 31]
    }

    /// Sets all 64 bits of a floating point register.
    pub const fn set_float(&mut self, number: usize, value: u64) {
        self.scratch.effects += 1;
        self.cop1.registers[number & 31] = value;
    }

    /// FCR31, the floating point control register.
    #[must_use]
    pub const fn float_control(&self) -> u32 {
        self.cop1.control
    }

    /// Whether a read had no answer, so that the processor does nothing until a cold or a soft reset
    /// ([`NO_ANSWER`](crate::NO_ANSWER)).
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        self.is_stopped
    }

    /// Looks at everything before each instruction, and takes no shortcut. **It is for tests:** nothing but the speed may differ.
    pub fn set_careful(&mut self, careful: bool) {
        self.scratch.effects += 1;
        self.scratch.careful = careful;
        self.forget_pages();
        self.refresh();
    }

    /// A cold reset, as when the console is turned on (6.4.4 and 9.2.2). Time goes on. What the manual calls undefined
    /// stays as it was. **That this includes the caches, and that writes that wait are lost, are guesses.**
    pub fn cold_reset(&mut self) {
        self.land_all();
        self.cop0.cold_reset(self.instructions);
        self.restart();
    }

    /// A soft reset (6.4.5 and 9.2.3). Time goes on. **That the caches are kept and writes that wait are lost are guesses:**
    /// "cache and memory state is undefined".
    pub fn soft_reset(&mut self) {
        self.land_all();
        if self.cop0.status & status::ERL == 0 {
            self.cop0.error_epc = self.resumed_at();
        }
        self.cop0.soft_reset();
        self.cop0.status &= !status::RP;
        self.restart();
    }

    /// A non-maskable interrupt (6.4.6 and 14.1). It is taken before the next instruction, and not while the
    /// processor waits for an answer that never comes.
    pub const fn nmi(&mut self) {
        self.scratch.effects += 1;
        self.has_nmi = true;
        self.scratch.limit = 0;
    }

    /// What both resets do.
    fn restart(&mut self) {
        self.scratch.effects += 1;
        self.buffer = Buffer::default();
        self.is_stopped = false;
        self.has_nmi = false;
        self.pipe.filled_at = 0;
        self.go_to(RESET, 0);
        self.refresh();
    }

    /// Where a program goes on after an exception of the current instruction: at the branch before it, if it is in
    /// a delay slot (6.3.7).
    const fn resumed_at(&self) -> u64 {
        if self.pipe.delayed { self.pipe.pc.wrapping_sub(4) } else { self.pipe.pc }
    }

    /// Starts again at an address after some cycles, with nothing in the pipeline.
    const fn go_to(&mut self, address: u64, cycles: u64) {
        self.now += cycles;
        self.pipe.pc = address;
        self.pipe.next = address.wrapping_add(4);
        self.pipe.needed = 0;
        self.pipe.waited = 0;
        self.pipe.waited_fetch = 0;
        self.pipe.after_store = 0;
        self.pipe.delayed = false;
        self.pipe.fault = Fault::None;
        self.pipe.stage = Stage::Refill;
        self.pipe.is_waiting = false;
        self.scratch.ahead = 0;
        self.scratch.limit = 0;
    }

    /// Finds what is remembered about the state again, after something that it depends on has changed.
    pub(crate) fn refresh(&mut self) {
        let mode = self.cop0.mode();
        let wide = self.cop0.has_wide_addresses(mode);
        if wide != self.scratch.space.wide {
            self.forget_pages();
        }
        let kseg0_cached = self.cop0.is_kseg0_cached();
        self.scratch.space =
            Space { mode, wide, error_level: self.cop0.status & status::ERL != 0, kseg0_cached };
        self.scratch.wide = wide || mode == Mode::Kernel;
        self.scratch.reversed = mode == Mode::User && self.cop0.status & status::RE != 0;
        let no_watch = self.cop0.watch_lo & 3 == 0 || self.cop0.status & status::EXL != 0;
        let is_direct = mode == Mode::Kernel
            && kseg0_cached
            && no_watch
            && !self.scratch.probing
            && !self.scratch.careful;
        self.scratch.direct = if is_direct { SEGMENT } else { 0 };
        let user_direct = !self.scratch.space.error_level
            && !self.scratch.reversed
            && no_watch
            && !self.scratch.probing
            && !self.scratch.careful;
        self.scratch.user_direct = if !user_direct {
            0
        } else if wide {
            1 << 40
        } else {
            1 << 31
        };
        // What `Vr4300::can_remember_line` asks for, in Kernel mode, where the order of bytes is never reversed.
        let no_fault = self.pipe.fault == Fault::None;
        let fetches_direct = no_fault
            && mode == Mode::Kernel
            && kseg0_cached
            && !self.scratch.careful
            && self.cop0.status & status::ITS == 0;
        self.scratch.fetch_direct = if fetches_direct { SEGMENT >> 2 } else { 0 };
        // The user's segment is mapped in every mode, but with ERL (5.2.4).
        self.scratch.fetches_user = self.cop0.status & status::ERL == 0 && self.can_remember_line();
        self.scratch.fetch_line = u64::MAX;
        self.refresh_user_fetch();
        self.scratch.limit = 0;
        let fr = self.has_wide_floats();
        if self.needs_cache.fr != fr {
            self.needs_cache.fr = fr;
            self.needs_cache.words = [0; 4096];
            self.needs_cache.needs = [0; 4096];
        }
    }

    /// Forgets the translations that are remembered.
    pub(crate) fn forget_pages(&mut self) {
        self.scratch.pages_epoch = self.scratch.pages_epoch.wrapping_add(1);
        if self.scratch.pages_epoch == 0 {
            self.scratch.pages_epoch = 1;
            self.needs_cache.pages = [Remembered::default(); PAGES];
        }
    }

    /// Where a translation is remembered.
    pub(crate) const fn remembered(&mut self, address: u64) -> &mut Remembered {
        &mut self.needs_cache.pages[(address >> 12) as usize & (PAGES - 1)]
    }

    /// Runs until `until`, or the bus's stop if that is earlier. [The crate's page](crate#where-a-run-stops) says what
    /// that means exactly.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.scratch.limit = 0;
        while self.now < self.scratch.limit || self.attend(bus, until) {
            self.step(bus);
        }
    }

    /// Until when the processor may use the bus.
    #[inline]
    pub(crate) fn stop<B: Bus>(&self, bus: &B) -> u64 {
        self.scratch.until.min(bus.stop_at().max(self.scratch.used_at))
    }

    /// Does everything that has to be done before the current instruction starts. Whether it can start: if not, the
    /// processor has reached its stop.
    #[inline(never)]
    pub(crate) fn attend<B: Bus>(&mut self, bus: &mut B, until: u64) -> bool {
        self.scratch.until = until;
        loop {
            let stop = self.stop(bus);
            let due = self.buffer.due();
            if due <= self.now && due < stop {
                self.issue(bus, due);
                continue;
            }
            if self.now >= stop {
                // At the bus's own stop, it can let the processor go on
                if stop < self.scratch.until && bus.pass_stop(self.waits_until().is_some()) {
                    continue;
                }
                return false;
            }
            if self.is_stopped {
                // There is nothing to do until a reset, and there may be none.
                if stop != u64::MAX {
                    self.now = stop;
                }
                return false;
            }
            match self.pipe.stage {
                Stage::Start => {}
                Stage::Data => return true,
                Stage::Refill | Stage::Fetch => {
                    self.resume_fetch(bus);
                    continue;
                }
            }
            let pins = u32::from(bus.interrupts() & 0x1F) << 10;
            // Effects for a loop that waits ([`crate::wait`]). One that turns interrupts off and on changes the pins by itself
            let is_other = if self.scratch.watch.uses_bus {
                bus.raised() != self.scratch.bus_raised
            } else {
                pins != self.cop0.pins
            };
            if is_other || self.now >= self.cop0.timer_at {
                self.scratch.effects += 1;
            }
            self.cop0.pins = pins;
            self.cop0.tick(self.now);
            if self.cop0.is_waiting() {
                self.land(self.instructions);
                self.cop0.tick(self.now);
            }
            if self.has_nmi {
                self.take_nmi();
                continue;
            }
            if self.pipe.fault != Fault::None && self.pipe.fault_at == self.instructions {
                self.raise_fault();
                continue;
            }
            if self.cop0.has_interrupt() {
                self.interrupt(bus);
                continue;
            }
            let follows = self.scratch.watch.steps.is_some();
            if follows {
                self.follow();
            }
            let must_look = self.scratch.careful
                || follows
                || self.cop0.is_waiting()
                || self.pipe.fault != Fault::None;
            self.scratch.limit =
                if must_look { 0 } else { stop.min(self.cop0.timer_at).min(self.buffer.due()) };
            return true;
        }
    }

    /// Writes what MTC0 and DMTC0 have written, and what is due before this instruction, to its registers.
    fn land(&mut self, instruction: u64) {
        // The older one comes first, if both are due.
        let [a, b] = self.cop0.waiting;
        for at in if a.due <= b.due { [0, 1] } else { [1, 0] } {
            let cop0::Waiting { due, value, register } = self.cop0.waiting[at];
            if due != 0 && due <= instruction {
                self.cop0.waiting[at] = cop0::Waiting::default();
                let number = usize::from(register);
                if matches!(
                    number,
                    cop0::register::WIRED | cop0::register::COUNT | cop0::register::COMPARE
                ) {
                    self.scratch.effects += 1;
                }
                self.set_system_internal(number, value);
            }
        }
    }

    /// Writes all of it. An exception's own changes come after those of the instructions before it.
    fn land_all(&mut self) {
        if self.cop0.is_waiting() {
            self.land(u64::MAX);
        }
    }

    /// Takes an NMI (6.4.6).
    fn take_nmi(&mut self) {
        self.scratch.effects += 1;
        self.has_nmi = false;
        self.land_all();
        self.cop0.error_epc = self.resumed_at();
        self.cop0.soft_reset();
        self.go_to(RESET, timing::EXCEPTION + timing::REFILL);
        self.refresh();
    }

    /// Raises the exception of the current instruction's fetch.
    fn raise_fault(&mut self) {
        self.scratch.bad_address = self.address(self.pipe.pc, 0);
        match self.pipe.fault {
            Fault::None => {}
            Fault::Address => self.raise(Exception::Address(Cause::Load)),
            Fault::Miss => self.raise(Exception::Miss(Cause::Load)),
            Fault::Invalid => self.raise(Exception::Invalid(Cause::Load)),
            Fault::Bus => self.raise(Exception::FetchBus),
            Fault::Unfetched => {
                self.pipe.fault = Fault::None;
                self.pipe.stage = Stage::Refill;
                self.refresh();
            }
        }
    }

    /// Takes an interrupt, or the current instruction's own exception, as each of these comes first (table 6-5).
    ///
    /// **Table 6-5 also puts a bus error before an interrupt.** 4.7.6 has it after a cache miss, and that after an
    /// interrupt. This is how it is here: an instruction that is interrupted has not used the bus.
    fn interrupt<B: Bus>(&mut self, bus: &mut B) {
        self.scratch.effects += 1;
        let before =
            (self.registers.clone(), self.cop0.clone(), self.cop1.clone(), self.pipe.clone());
        self.scratch.probing = true;
        self.refresh();
        // The limit is now 0. So if it needs more cycles in EX, these only pass, and the interrupt is looked at again after them.
        let outcome = if self.begin() {
            let mut flow = self.flow();
            self.execute(bus, &mut flow)
        } else {
            Err(Halt::Paused)
        };
        let time = (self.pipe.needed, self.pipe.waited, self.pipe.waited_fetch);
        self.scratch.probing = false;
        self.scratch.ahead = 0;
        if let Err(Halt::Raised(exception)) = outcome
            && exception != Exception::Interrupt
        {
            self.refresh();
            self.raise(exception);
            return;
        }
        (self.registers, self.cop0, self.cop1, self.pipe) = before;
        self.refresh();
        if outcome == Err(Halt::Paused) {
            (self.pipe.needed, self.pipe.waited, self.pipe.waited_fetch) = time;
        } else {
            self.raise(Exception::Interrupt);
        }
    }

    /// Takes an exception of the current instruction (figures 6-14 and 6-15).
    #[cold]
    pub(crate) fn raise(&mut self, exception: Exception) {
        if !matches!(exception, Exception::Interrupt) {
            std::thread_local! { static N: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
            let n = N.with(|n| {
                n.set(n.get() + 1);
                n.get()
            });
            if n <= 12 {
                eprintln!(
                    "EXC {n} now {} ins {} {exception:?} pc {:x} word {:08x} delayed {} status {:x} bad {:x} ra {:x} sp {:x}",
                    self.now,
                    self.instructions,
                    self.pipe.pc,
                    self.pipe.word,
                    self.pipe.delayed,
                    self.cop0.status,
                    self.cop0.bad_vaddr,
                    self.registers.general[31],
                    self.registers.general[29]
                );
            }
        }
        if let Some(steps) = &mut self.scratch.watch.steps {
            // What an exception changes is not followed
            steps.fail();
        }
        self.land_all();
        let (address, resumed_at) = (self.scratch.bad_address, self.resumed_at());
        let cop0 = &mut self.cop0;
        match exception {
            Exception::Miss(_) | Exception::Invalid(_) | Exception::Modified => {
                cop0.bad_vaddr = address;
                cop0.keep_page(address);
            }
            // EntryHi, Context and XContext are undefined then (6.4.7). Here they stay as they are.
            Exception::Address(_) => cop0.bad_vaddr = address,
            // A bus error does not name an address (6.3.2).
            _ => {}
        }
        // CE is undefined after other exceptions (6.3.6), and that it is 0 is a guess.
        let unit = if let Exception::Unusable(unit) = exception { u32::from(unit) } else { 0 };
        cop0.cause = cop0.cause & !0x3000_007C | unit << 28 | exception.code() << 2;
        let mut offset = 0x180;
        if cop0.status & status::EXL == 0 {
            if matches!(exception, Exception::Miss(_)) {
                offset = if cop0.has_wide_addresses(Space::owner(address)) { 0x80 } else { 0 };
            }
            cop0.cause = cop0.cause & !cop0::CAUSE_BD | u32::from(self.pipe.delayed) << 31;
            cop0.epc = resumed_at;
            cop0.status |= status::EXL;
        }
        let base = VECTORS[usize::from(self.cop0.status & status::BEV != 0)];
        self.go_to(base + offset, timing::EXCEPTION + timing::REFILL);
        self.refresh();
    }

    /// What the current instruction raises in EX, if it does. It is what [`Vr4300::execute`] would find before anything else.
    #[inline]
    pub(crate) fn raises_early(&self) -> Option<Exception> {
        let i = Instruction(self.pipe.word);
        let op = i.opcode();
        if self.scratch.wide {
            if instruction::PLAIN_OR_WIDE_OPCODE >> op & 1 != 0
                || (op == 0 && instruction::PLAIN_OR_WIDE_SPECIAL >> i.function() & 1 != 0)
            {
                return None;
            }
        } else if instruction::PLAIN_OPCODE >> op & 1 != 0
            || (op == 0 && instruction::PLAIN_SPECIAL >> i.function() & 1 != 0)
        {
            return None;
        }
        self.raises_early_slow(i)
    }

    #[inline(never)]
    fn raises_early_slow(&self, i: Instruction) -> Option<Exception> {
        match i.kind() {
            Kind::Plain => None,
            Kind::Wide => (!self.scratch.wide).then_some(Exception::Reserved),
            Kind::Reserved => Some(Exception::Reserved),
            Kind::Syscall => Some(Exception::Syscall),
            Kind::Break => Some(Exception::Break),
            Kind::Coprocessor(unit, _) if !self.is_usable(unit) => Some(Exception::Unusable(unit)),
            Kind::Coprocessor(_, Existence::Always) => None,
            Kind::Coprocessor(_, Existence::Wide) => {
                (!self.scratch.wide).then_some(Exception::Reserved)
            }
            Kind::Coprocessor(_, Existence::Never) => Some(Exception::Reserved),
        }
    }

    /// Whether a coprocessor can be used. CP0 always can in Kernel mode (6.3.5).
    #[inline]
    pub(crate) const fn is_usable(&self, unit: u8) -> bool {
        self.cop0.status >> (28 + unit as u32) & 1 != 0
            || unit == 0 && matches!(self.scratch.space.mode, Mode::Kernel)
    }

    /// Starts the current instruction's EX. Whether it can go on: if not, time has passed, and everything has to be looked at
    /// before it starts again.
    #[inline(always)]
    pub(crate) fn begin(&mut self) -> bool {
        self.pipe.needed | self.pipe.waited == 0 || self.begin_late()
    }

    /// The same when EX has already begun, or may have to wait for the instruction before.
    fn begin_late(&mut self) -> bool {
        if self.pipe.stage == Stage::Data {
            // This is done, and `waited` is already that of the next instruction.
            return true;
        }
        let needed = std::mem::take(&mut self.pipe.needed);
        if needed != 0 && needed & self.needs_now() != 0 {
            // The interlock starts when DC is done, and needs one cycle. RF can wait at the same time.
            let fetch = self.pipe.waited_fetch;
            self.pipe.waited = fetch.saturating_sub(1);
            self.pipe.waited_fetch = 0;
            if fetch == 0 {
                self.now += 1;
                if self.now >= self.scratch.limit {
                    return false;
                }
            }
        }
        self.scratch.ahead = self.pipe.waited;
        self.pipe.waited = 0;
        self.pipe.waited_fetch = 0;
        true
    }

    /// What the current instruction needs at the start of its EX, as [`Instruction::needs`] gives it. It is kept for the
    /// word and current FR mode, so that it is found only once while the word stays in the instruction cache.
    #[inline(always)]
    fn needs_now(&mut self) -> Needs {
        let (at, word) = ((self.pipe.pc >> 2 & 4095) as usize, self.pipe.word);
        if self.needs_cache.words[at] != word {
            self.needs_cache.words[at] = word;
            self.needs_cache.needs[at] = Instruction(word).needs(self.needs_cache.fr);
        }
        self.needs_cache.needs[at]
    }

    /// Whether there are 32 floating point registers of 64 bits (FR in Status).
    #[inline(always)]
    pub(crate) const fn has_wide_floats(&self) -> bool {
        self.cop0.status & status::FR != 0
    }

    /// The current instruction needs this many cycles in EX. It comes before anything that the instruction changes.
    #[inline]
    pub(crate) const fn spend(&mut self, cycles: u64) -> Outcome {
        let more = (cycles - 1).saturating_sub(self.scratch.ahead);
        if more != 0 {
            self.now += more;
            if self.now >= self.scratch.limit {
                // It has had all of its cycles when it starts again.
                self.pipe.waited = cycles - 1;
                return Err(Halt::Paused);
            }
        }
        Ok(())
    }

    /// DC stands still.
    #[inline]
    pub(crate) const fn stall(&mut self, cycles: u64) {
        self.now += cycles;
        self.pipe.waited += cycles;
    }

    /// Where the program goes on if the current instruction does not change that.
    #[inline(always)]
    pub(crate) const fn flow(&self) -> Flow {
        Flow { after: self.pipe.next.wrapping_add(4), flags: 0 }
    }

    /// Runs the current instruction, and fetches the one after the next.
    #[inline(always)]
    pub(crate) fn step<B: Bus>(&mut self, bus: &mut B) {
        debug_assert!(self.buffer.due() > self.now, "a write has not been made");
        if !self.begin() {
            return;
        }
        let mut flow = self.flow();
        let outcome = self.execute(bus, &mut flow);
        self.scratch.ahead = 0;
        match outcome {
            Ok(()) => self.advance(bus, flow),
            Err(halt) => self.end(halt),
        }
    }

    /// The end of a step that ended as usual: the next instruction becomes the current one, and the one after it is fetched.
    #[inline(always)]
    pub(crate) fn advance<B: Bus>(&mut self, bus: &mut B, flow: Flow) {
        self.pipe.delayed = flow.flags & 1 != 0;
        self.pipe.pc = self.pipe.next;
        self.pipe.next = flow.after;
        self.pipe.word = self.pipe.next_word;
        self.now += 1;
        self.instructions += 1;
        // The same line as before, without a call.
        if flow.after.rotate_right(2) >> 3 == self.scratch.fetch_line {
            self.pipe.next_word = self.code.word(flow.after);
        } else {
            match self.fetch_other(bus, flow.after) {
                Some(word) => self.pipe.next_word = word,
                None => self.pipe.stage = Stage::Fetch,
            }
        }
        if flow.flags > 1 {
            self.branched_back();
        }
    }

    /// Ends a step that did not end as usual.
    #[cold]
    pub(crate) fn end(&mut self, halt: Halt) {
        match halt {
            Halt::Raised(exception) => self.raise(exception),
            Halt::Paused => self.scratch.limit = 0,
            Halt::Returned => {
                let address = self.scratch.target;
                self.instructions += 1;
                self.go_to(address, timing::RETURN);
            }
        }
    }

    /// Goes on with a fetch that has not been done. After a jump out of the pipeline, the current instruction comes first, and the next one
    /// a cycle later.
    pub(crate) fn resume_fetch<B: Bus>(&mut self, bus: &mut B) {
        if self.pipe.stage == Stage::Refill {
            let Some(word) = self.fetch_current(bus, self.pipe.pc) else { return };
            self.pipe.word = word;
            self.now += 1;
            self.pipe.waited = 0;
            self.pipe.waited_fetch = 0;
            self.pipe.stage = Stage::Fetch;
        }
        // Everything is looked at between the two, so that how a run is cut makes no difference.
        else if let Some(word) = self.fetch(bus, self.pipe.next) {
            self.pipe.next_word = word;
            self.pipe.stage = Stage::Start;
        }
    }

    /// Whether the line that instructions come from may be remembered.
    pub(crate) const fn can_remember_line(&self) -> bool {
        !self.scratch.reversed && !self.scratch.careful && self.cop0.status & status::ITS == 0
    }

    /// Writes the result of an instruction to a general register.
    #[inline(always)]
    pub(crate) const fn set(&mut self, number: usize, value: u64) {
        self.registers.general[number] = value;
        self.registers.general[0] = 0;
    }

    /// A general register's value.
    #[inline(always)]
    pub(crate) const fn get(&self, number: usize) -> u64 {
        self.registers.general[number]
    }

    /// Finds what is not in a state again. Nothing that was remembered is true after loading one.
    pub(crate) fn rebuild(&mut self) {
        let watch = Watch::new(self.scratch.watch.passes);
        let counts = self.scratch.watch.counts;
        self.scratch = Scratch { careful: self.scratch.careful, watch, ..Scratch::default() };
        self.scratch.watch.counts = counts;
        self.needs_cache = NeedsCache::default();
        self.refresh();
    }
}
