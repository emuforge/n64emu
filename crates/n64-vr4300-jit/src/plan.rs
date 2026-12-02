//! **What a unit is made of:** which instructions are compiled, and the blocks of a hot region of code, found from the words that the
//! instruction cache has.
//!
//! A unit is made for a **window** of 4 KB of physical memory in kseg0 (`WINDOW`), from one place in it (its root): the blocks that can be
//! reached from there by falling through, by branches and jumps whose targets are known when compiling, and by the return from a call
//! (the instruction after a JAL's delay slot), as far as the cache has their lines. Blocks of a unit jump to each other directly, so a
//! loop, or a function with the functions that it calls in the same window, runs without leaving compiled code.
//!
//! **A block** is a sequence of instructions that are compiled, from a place where code can start (its start) up to a branch or jump and
//! its delay slot, up to the start of another block, or up to an instruction that is not compiled. Its cycles are fixed when compiling,
//! but for what its first instruction waits for (see `build`). An instruction that is not compiled is left to the interpreter: the unit
//! exits there ([`Target::Interpret`]).
//!
//! **What its code fetches:** an instruction that is not a branch fetches the word two places after it from the block's own words, so the
//! lines of these words are checked when the block starts (`Block::lines`). A branch and its delay slot fetch where the program goes
//! from the cache when they run, as the interpreter does, so that their targets can be anywhere.

use std::collections::{BTreeSet, HashMap};

use n64_jit::Source;
use n64_vr4300::recompile::{Instruction, KSEG0_BASE};

/// How large a window is, in bytes: a unit's code is in one.
pub const WINDOW: u32 = 0x1000;
/// How many words a window has.
pub const WINDOW_WORDS: usize = WINDOW as usize / 4;
/// **The word that stands for one that the cache does not have** in a [`Source`]: opcode 19 (COP3), which does not exist (1.4.5), so it is
/// never compiled. A real instruction with this word is not compiled either, so both are left to the interpreter in the same way.
pub const NOT_CACHED: u32 = 0x4C0F_FFFF;
/// How many instructions a block has at most.
pub const LONGEST_BLOCK: usize = 64;
/// How many instructions a unit has at most: more makes compiling slow, and units from other places compile the same code again (768 until
/// milestone 3: Mario's second run took 131 G user cycles with 96, against 138 to 141 G with 768, and compiled 13.9 s at its start against 16).
pub const LARGEST_UNIT: usize = 96;

/// What is done with an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Integer arithmetic, logic, a shift, HI and LO, or SYNC.
    Alu,
    /// A load from the data cache: bytes, and whether its sign is extended.
    Load(u8, bool),
    /// A store to the data cache of so many bytes.
    Store(u8),
    /// A branch or a jump.
    Branch,
    /// It is not compiled: the interpreter runs it.
    Interpret,
}

/// What an instruction is for compiled code. **In Kernel mode only,** where 64-bit instructions exist.
#[must_use]
pub const fn classify(word: u32) -> Op {
    let i = Instruction(word);
    match i.opcode() {
        0x00 => match i.function() {
            0x00 | 0x02 | 0x03 | 0x04 | 0x06 | 0x07 | 0x0F => Op::Alu,
            0x08 | 0x09 => Op::Branch,
            0x10..=0x14 | 0x16 | 0x17 => Op::Alu,
            0x20..=0x27 | 0x2A..=0x2F => Op::Alu,
            0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => Op::Alu,
            _ => Op::Interpret,
        },
        0x01 => match i.rt() {
            0x00..=0x03 | 0x10..=0x13 => Op::Branch,
            _ => Op::Interpret,
        },
        0x02..=0x07 | 0x14..=0x17 => Op::Branch,
        0x08..=0x0F | 0x18 | 0x19 => Op::Alu,
        0x20 => Op::Load(1, true),
        0x21 => Op::Load(2, true),
        0x23 => Op::Load(4, true),
        0x24 => Op::Load(1, false),
        0x25 => Op::Load(2, false),
        0x27 => Op::Load(4, false),
        0x37 => Op::Load(8, false),
        0x28 => Op::Store(1),
        0x29 => Op::Store(2),
        0x2B => Op::Store(4),
        0x3F => Op::Store(8),
        _ => Op::Interpret,
    }
}

/// Whether an instruction uses the data cache when it is compiled: it waits after a store to it (4.6.7).
#[must_use]
pub const fn uses_data(word: u32) -> bool {
    matches!(classify(word), Op::Load(..) | Op::Store(_))
}

/// The kinds of instructions that are not compiled, for the counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Floating point arithmetic, moves and branches of CP1.
    Float,
    /// MULT to DDIVU.
    MultiplyDivide,
    /// LWC1, LDC1, SWC1 and SDC1.
    FloatMemory,
    /// CP0: MFC0, MTC0, the TLB's instructions, ERET.
    System,
    /// CACHE.
    Cache,
    /// LWL, LWR, LDL, LDR, SWL, SWR, SDL, SDR, LL, LLD, SC and SCD.
    PartialMemory,
    /// SYSCALL, BREAK and traps.
    Trap,
    /// Anything else (reserved instructions, CP2).
    Other,
    /// An instruction that is compiled, but the words that it fetches are not in the cache (or not in the window), so the interpreter
    /// runs it, with its miss.
    Fetch,
}

impl Kind {
    /// All of them, in the order of their numbers.
    pub const ALL: [Self; 9] = [
        Self::Float,
        Self::MultiplyDivide,
        Self::FloatMemory,
        Self::System,
        Self::Cache,
        Self::PartialMemory,
        Self::Trap,
        Self::Other,
        Self::Fetch,
    ];

    /// Its name in the counters.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::MultiplyDivide => "mult_div",
            Self::FloatMemory => "float_memory",
            Self::System => "cop0",
            Self::Cache => "cache",
            Self::PartialMemory => "partial_memory",
            Self::Trap => "trap",
            Self::Other => "other",
            Self::Fetch => "fetch",
        }
    }

    /// The kind of an instruction that is not compiled.
    #[must_use]
    pub const fn of(word: u32) -> Self {
        let i = Instruction(word);
        if !matches!(classify(word), Op::Interpret) {
            return Self::Fetch;
        }
        match i.opcode() {
            0x00 => match i.function() {
                0x18..=0x1F => Self::MultiplyDivide,
                0x0C | 0x0D | 0x30..=0x36 => Self::Trap,
                _ => Self::Other,
            },
            0x01 => Self::Trap,
            0x10 => Self::System,
            0x11 => Self::Float,
            0x2F => Self::Cache,
            0x31 | 0x35 | 0x39 | 0x3D => Self::FloatMemory,
            0x1A | 0x1B | 0x22 | 0x26 | 0x2A | 0x2C | 0x2D | 0x2E | 0x30 | 0x34 | 0x38 | 0x3C => {
                Self::PartialMemory
            }
            _ => Self::Other,
        }
    }
}

/// Whether a compiled branch or jump is always taken: jumps, and branches whose condition cannot be false, such as BEQ of a register with
/// itself.
#[must_use]
pub const fn is_unconditional(word: u32) -> bool {
    let i = Instruction(word);
    match i.opcode() {
        0x00 | 0x02 | 0x03 => true,
        0x04 | 0x14 => i.rs() == i.rt(),
        0x06 | 0x16 => i.rs() == 0,
        0x01 => i.rs() == 0 && i.rt() & 1 == 1,
        _ => false,
    }
}

/// Whether a branch links: where the program goes back to after the call, after its delay slot, is a place where code starts.
#[must_use]
pub const fn links(word: u32) -> bool {
    let i = Instruction(word);
    match i.opcode() {
        0x00 => i.function() == 0x09,
        0x01 => i.rt() & 0x10 != 0,
        0x03 => true,
        _ => false,
    }
}

/// Where a compiled branch or jump goes when it is taken, if that is known when compiling (all but JR and JALR), from its own address.
#[must_use]
pub const fn static_target(word: u32, pc: u64) -> Option<u64> {
    let i = Instruction(word);
    let slot = pc.wrapping_add(4);
    match i.opcode() {
        0x00 => None,
        0x02 | 0x03 => Some(i.jump(slot)),
        _ => Some(i.branch(slot)),
    }
}

/// Where a run goes on when a block ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Another block of the unit, by its number.
    Block(usize),
    /// An instruction of the window that is not compiled, or whose words the cache did not have: the interpreter runs it.
    Interpret,
    /// Outside of the unit, or not known when compiling: the dispatcher looks for it.
    Outside,
}

/// How a block ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It falls through to the instruction after its last one.
    Fall(Target),
    /// Its last instructions are a branch or jump and its delay slot. The slot is compiled, or the unit exits there for the interpreter.
    Branch {
        /// Whether the slot is compiled; if not, the interpreter's step runs it from compiled code.
        slot: bool,
        /// Where it goes when taken, if known when compiling.
        taken: Option<Target>,
        /// Where it goes when not taken, for one that can be not taken.
        not_taken: Option<Target>,
    },
    /// **The instruction after its last one is not compiled:** compiled code calls the interpreter's own step for it (and for its delay
    /// slot, if it is a branch), and goes on where that left the processor.
    Step {
        /// Whether it is a branch, so that its delay slot is stepped too.
        branch: bool,
        /// Where a branch goes when taken, if known when compiling.
        taken: Option<Target>,
        /// The instruction after it, or after the delay slot of a branch.
        not_taken: Target,
    },
}

/// A block of a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The index of its first word in the window.
    pub start: usize,
    /// How many instructions it runs in compiled code: with the delay slot for one that ends with a branch whose slot is compiled, and
    /// without it when the slot is stepped, or the instructions that [`End::Step`] steps.
    pub length: usize,
    /// How it ends.
    pub end: End,
    /// The lines of the window (`index / 8`) whose words its code uses, besides the first two words, which the processor has fetched
    /// already and which its code compares.
    pub lines: Vec<usize>,
    /// For a block that ends with a compiled branch and slot: whether the words that they fetch (where the program goes, and the word
    /// after it, on each way the branch can go) are known from the source, so that its code takes them from there, with their lines
    /// among `lines`. Otherwise, as for JR, they are fetched from the cache's arrays when it runs.
    pub fetches_known: bool,
}

/// A unit's plan: its blocks, the first being its root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    /// The physical address of the window.
    pub window: u32,
    /// The window's words, with [`NOT_CACHED`] for those that the cache did not have.
    pub words: Vec<u32>,
    /// The blocks: those of the roots first, in their order, then the others by the order of their starts.
    pub blocks: Vec<Block>,
    /// Where each start is, by its index in the window.
    pub by_start: HashMap<usize, usize>,
}

/// The key of a place in kseg0: the physical address, with whether addresses have 64 bits in bit 32, and bit 33 set.
#[must_use]
pub const fn key(physical: u32, wide: bool) -> u64 {
    physical as u64 | (wide as u64) << 32 | 1 << 33
}

/// The physical address and the address mode of a key.
#[must_use]
pub const fn from_key(key: u64) -> (u32, bool) {
    (key as u32, key >> 32 & 1 != 0)
}

/// The address in kseg0 of a physical address.
#[must_use]
pub const fn kseg0(physical: u32) -> u64 {
    KSEG0_BASE.wrapping_add(physical as u64)
}

/// What a scan of the window found for one start.
struct Scan {
    length: usize,
    end: End,
    /// Places where code starts that the scan found, in the window.
    next: Vec<usize>,
}

impl Scan {
    /// Whether a block runs anything: compiled instructions, or a step of the interpreter.
    const fn runs(&self) -> bool {
        self.length != 0 || matches!(self.end, End::Step { .. })
    }
}

/// Whether an instruction that is not compiled is a branch: its delay slot is stepped with it.
const fn is_stepped_branch(word: u32) -> bool {
    let i = Instruction(word);
    matches!(classify(word), Op::Branch) || (i.opcode() & 0x3C == 0x10 && i.rs() == 8)
}

impl Unit {
    /// **The plan of a unit** whose roots are at `roots` (indexes in the window), from the window's words. `None` if nothing at any root
    /// can be compiled. A root that cannot is left out.
    #[must_use]
    pub fn new(window: u32, words: Vec<u32>, roots: &[usize]) -> Option<Self> {
        let mut plan = Self { window, words, blocks: Vec::new(), by_start: HashMap::new() };
        let roots: Vec<usize> = roots
            .iter()
            .copied()
            .filter(|&root| root < WINDOW_WORDS && plan.scan(root, &BTreeSet::new()).runs())
            .collect();
        if roots.is_empty() {
            return None;
        }
        // All places where code starts, as far as the unit may be large.
        let mut starts: BTreeSet<usize> = roots.iter().copied().collect();
        let mut work = roots.clone();
        work.reverse();
        let mut size = 0;
        while let Some(start) = work.pop() {
            let scan = plan.scan(start, &BTreeSet::new());
            size += scan.length;
            for next in scan.next {
                if size < LARGEST_UNIT
                    && plan.scan(next, &BTreeSet::new()).runs()
                    && starts.insert(next)
                {
                    work.push(next);
                }
            }
        }
        // The blocks, each up to the next start. The roots' are first.
        let mut order: Vec<usize> = roots.clone();
        order.extend(starts.iter().copied().filter(|start| !roots.contains(start)));
        for (number, &start) in order.iter().enumerate() {
            plan.by_start.insert(start, number);
        }
        for &start in &order {
            let scan = plan.scan(start, &starts);
            plan.blocks.push(Block {
                start,
                length: scan.length,
                end: scan.end,
                lines: Vec::new(),
                fetches_known: false,
            });
        }
        // Where each ends, now that the blocks are known.
        let resolved: Vec<End> = plan.blocks.iter().map(|block| plan.resolve(block)).collect();
        for (block, end) in plan.blocks.iter_mut().zip(resolved) {
            block.end = end;
        }
        for number in 0..plan.blocks.len() {
            let (lines, fetches_known) = plan.lines(&plan.blocks[number]);
            plan.blocks[number].lines = lines;
            plan.blocks[number].fetches_known = fetches_known;
        }
        Some(plan)
    }

    /// The word at an index, or [`NOT_CACHED`] outside of the window.
    #[must_use]
    pub fn word(&self, index: usize) -> u32 {
        self.words.get(index).copied().unwrap_or(NOT_CACHED)
    }

    /// The address in kseg0 of an index of the window.
    #[must_use]
    pub const fn address(&self, index: usize) -> u64 {
        kseg0(self.window + 4 * index as u32)
    }

    /// The index in the window of an address in kseg0, if it is in it.
    #[must_use]
    pub const fn index(&self, address: u64) -> Option<usize> {
        let offset = address.wrapping_sub(self.address(0));
        if offset < WINDOW as u64 && offset & 3 == 0 { Some(offset as usize / 4) } else { None }
    }

    /// Whether the word at an index is one that compiled code can fetch from the block's words.
    fn fetchable(&self, index: usize) -> bool {
        self.word(index) != NOT_CACHED
    }

    /// Whether an instruction can be the first or next of a block: it is compiled, and what it fetches is known.
    fn can_run(&self, index: usize) -> bool {
        match classify(self.word(index)) {
            Op::Interpret => false,
            // Its delay slot is fetched already; where it goes is fetched when it runs.
            Op::Branch => self.fetchable(index + 1),
            // It fetches the word two places after it.
            _ => self.fetchable(index + 1) && self.fetchable(index + 2),
        }
    }

    /// Scans from a start up to the end of its block, which is also at any of `starts`.
    fn scan(&self, start: usize, starts: &BTreeSet<usize>) -> Scan {
        let mut next = Vec::new();
        let mut at = start;
        loop {
            if at > start && starts.contains(&at) && !self.is_slot(at, start) {
                return Scan { length: at - start, end: End::Fall(Target::Interpret), next };
            }
            if at >= WINDOW_WORDS || !self.can_run(at) {
                // Not compiled, or what it fetches is not known: the interpreter's step runs it from compiled code, if its word and the
                // next one, which the processor has fetched before it, are known. The program goes on after it, or after a branch's slot.
                let word = self.word(at);
                if at + 1 < WINDOW_WORDS && word != NOT_CACHED && self.word(at + 1) != NOT_CACHED {
                    let branch = is_stepped_branch(word);
                    if branch {
                        next.extend(
                            static_target(word, self.address(at)).and_then(|t| self.index(t)),
                        );
                        next.push(at + 2);
                    } else {
                        next.push(at + 1);
                    }
                    let end = End::Step { branch, taken: None, not_taken: Target::Interpret };
                    return Scan { length: at - start, end, next };
                }
                return Scan { length: at - start, end: End::Fall(Target::Interpret), next };
            }
            let word = self.word(at);
            if classify(word) == Op::Branch {
                // A slot that is not compiled is stepped; one that is a branch too, as the interpreter does it.
                let slot = at + 1;
                let slot_runs = classify(self.word(slot)) != Op::Branch
                    && classify(self.word(slot)) != Op::Interpret;
                let target = static_target(word, self.address(at)).and_then(|t| self.index(t));
                next.extend(target);
                if !is_unconditional(word) || links(word) {
                    next.push(at + 2);
                }
                let length = if slot_runs { at + 2 - start } else { at + 1 - start };
                return Scan {
                    length,
                    end: End::Branch { slot: slot_runs, taken: None, not_taken: None },
                    next,
                };
            }
            at += 1;
            if at - start >= LONGEST_BLOCK {
                next.push(at);
                return Scan { length: at - start, end: End::Fall(Target::Interpret), next };
            }
        }
    }

    /// Whether an index is the delay slot of a branch of the block that starts at `start`.
    fn is_slot(&self, index: usize, start: usize) -> bool {
        index > start && classify(self.word(index - 1)) == Op::Branch
    }

    /// Where a run goes on at an index of the window.
    fn target_at(&self, index: usize) -> Target {
        match self.by_start.get(&index) {
            Some(&block) => Target::Block(block),
            None if index < WINDOW_WORDS => Target::Interpret,
            None => Target::Outside,
        }
    }

    /// Where a run goes on at an address.
    fn target_of(&self, address: u64) -> Target {
        match self.index(address) {
            Some(index) => self.target_at(index),
            None => Target::Outside,
        }
    }

    /// How a block ends, with its targets.
    fn resolve(&self, block: &Block) -> End {
        let last = block.start + block.length;
        match block.end {
            End::Fall(_) => End::Fall(self.target_at(last)),
            End::Branch { slot, .. } => {
                let at = if slot { last - 2 } else { last - 1 };
                let word = self.word(at);
                let taken = static_target(word, self.address(at)).map(|t| self.target_of(t));
                let not_taken = (!is_unconditional(word)).then(|| self.target_at(at + 2));
                End::Branch { slot, taken, not_taken }
            }
            End::Step { branch: false, .. } => {
                End::Step { branch: false, taken: None, not_taken: self.target_at(last + 1) }
            }
            End::Step { branch: true, .. } => {
                let word = self.word(last);
                let taken = static_target(word, self.address(last)).map(|t| self.target_of(t));
                End::Step { branch: true, taken, not_taken: self.target_at(last + 2) }
            }
        }
    }

    /// The lines whose words a block's code uses: those of its own words from the third on, and the two after it when it falls through.
    fn lines(&self, block: &Block) -> (Vec<usize>, bool) {
        // The last word that one of its instructions but a branch and a delay slot fetches.
        let last = match block.end {
            End::Fall(_) | End::Step { .. } => block.start + block.length + 1,
            End::Branch { slot: true, .. } => block.start + block.length - 1,
            End::Branch { slot: false, .. } => block.start + block.length,
        };
        let mut lines: Vec<usize> =
            (block.start + 2..=last).filter(|&at| at < WINDOW_WORDS).map(|at| at / 8).collect();
        // What a branch and its slot fetch: known from the source if each way's two words are.
        let afters = self.afters(block);
        let known = afters.as_ref().is_some_and(|afters| {
            afters
                .iter()
                .all(|&at| at + 1 < WINDOW_WORDS && self.fetchable(at) && self.fetchable(at + 1))
        });
        if known {
            for at in afters.unwrap_or_default() {
                lines.extend([at / 8, (at + 1) / 8]);
            }
        }
        lines.sort_unstable();
        lines.dedup();
        (lines, known)
    }

    /// Where the program can go after the delay slot of a block's compiled branch, as indexes of the window, if all are known when
    /// compiling and in the window: the target, and after the slot for a branch that can be not taken. `None` for JR and JALR, and targets
    /// outside of the window.
    #[must_use]
    pub fn afters(&self, block: &Block) -> Option<Vec<usize>> {
        let End::Branch { slot: true, .. } = block.end else { return None };
        let at = block.start + block.length - 2;
        let word = self.word(at);
        let mut afters = vec![self.index(static_target(word, self.address(at))?)?];
        if !is_unconditional(word) {
            afters.push(at + 2);
        }
        Some(afters)
    }

    /// **The source of a unit,** as the code cache keeps it: the window's words, with [`NOT_CACHED`] for all lines that the unit does not
    /// use, so that two units made from the same words of the same lines are the same. The root is its address.
    #[must_use]
    pub fn source(&self, wide: bool) -> Source {
        let mut used = [false; WINDOW_WORDS / 8];
        for block in &self.blocks {
            for &line in &block.lines {
                used[line] = true;
            }
            for at in block.start..(block.start + block.length + 2).min(WINDOW_WORDS) {
                used[at / 8] = true;
            }
        }
        let words: Box<[u32]> = self
            .words
            .iter()
            .enumerate()
            .map(|(at, &word)| if used[at / 8] { word } else { NOT_CACHED })
            .collect();
        Source {
            space: 0,
            address: u64::from(self.window) + 4 * self.blocks[0].start as u64,
            mode: u32::from(wide),
            words,
        }
    }
}
