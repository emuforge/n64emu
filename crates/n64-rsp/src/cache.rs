//! What is found ahead from IMEM: what each instruction is, and for each place in the program, how many
//! instructions come at least before one that does something of a kind. It is not in a state, and no
//! result depends on it, but the times that the console asks for do.

use crate::decode::{BRANCH, Instruction, Op, decode};
use crate::transfer::Memory;

/// Instructions in IMEM.
const COUNT: usize = 1024;
/// For instructions from which nothing outside is ever reached.
const NEVER: u16 = u16::MAX;

/// How many contents of IMEM [`Cache::look_ahead`] keeps what it found for.
const KEPT: usize = 128;
/// Size of the open-addressed hash index for [`Kept`]; power of two >= 2 * [`KEPT`].
const INDEX_SIZE: usize = 256;
/// Empty slot marker in the hash index.
const EMPTY: u16 = u16::MAX;

/// Deterministic 64-bit hash of IMEM's 4 KB contents.
fn hash_imem(imem: &Memory) -> u64 {
    const K0: u64 = 0x9e37_79b9_7f4a_7c15;
    const K1: u64 = 0xbf58_476d_1ce4_e5b9;
    const K2: u64 = 0x94d0_49bb_1331_11eb;
    const K3: u64 = 0x517c_c1b7_2722_0a95;
    let (mut h0, mut h1, mut h2, mut h3) = (K0, K1, K2, K3);
    for chunk in imem.as_chunks::<32>().0 {
        let a = u64::from_ne_bytes(chunk[0..8].try_into().unwrap());
        let b = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
        let c = u64::from_ne_bytes(chunk[16..24].try_into().unwrap());
        let d = u64::from_ne_bytes(chunk[24..32].try_into().unwrap());
        h0 = (h0 ^ a).wrapping_mul(K0).rotate_left(27);
        h1 = (h1 ^ b).wrapping_mul(K1).rotate_left(31);
        h2 = (h2 ^ c).wrapping_mul(K2).rotate_left(29);
        h3 = (h3 ^ d).wrapping_mul(K3).rotate_left(23);
    }
    let mut h = h0 ^ h1.rotate_left(13) ^ h2.rotate_left(29) ^ h3.rotate_left(47);
    h ^= h >> 30;
    h = h.wrapping_mul(K1);
    h ^= h >> 27;
    h = h.wrapping_mul(K2);
    h ^ (h >> 31)
}

/// What [`Cache::look_ahead`] found for one content of IMEM.
#[derive(Clone)]
struct Found {
    imem: Box<Memory>,
    hash: u64,
    decoded: Box<[Instruction; COUNT]>,
    quiet: Box<[u16; COUNT]>,
    halt: Box<[u16; COUNT]>,
    dpc: Box<[u16; COUNT]>,
    dma: Box<[u16; COUNT]>,
    jump: Box<[u16; COUNT]>,
    jump_writes: Box<[u32; COUNT]>,
    ahead: Box<[Ahead; COUNT]>,
    /// The slack that `ahead` was found with.
    slack: (u64, u64),
    /// One bit for each instruction: whether it, or one of the two after it, can call the [`Bus`](crate::Bus) ([`Cache::may_call`]).
    may_call: [u64; COUNT / 64],
    /// Monotonic tick of last use, for LRU eviction.
    last_used: u64,
}

impl Found {
    fn empty() -> Self {
        Self {
            imem: vec![0; 4096].into_boxed_slice().try_into().unwrap(),
            hash: 0,
            decoded: vec![Instruction::default(); COUNT].into_boxed_slice().try_into().unwrap(),
            quiet: vec![0; COUNT].into_boxed_slice().try_into().unwrap(),
            halt: vec![0; COUNT].into_boxed_slice().try_into().unwrap(),
            dpc: vec![0; COUNT].into_boxed_slice().try_into().unwrap(),
            dma: vec![0; COUNT].into_boxed_slice().try_into().unwrap(),
            jump: vec![NEVER; COUNT].into_boxed_slice().try_into().unwrap(),
            jump_writes: vec![0; COUNT].into_boxed_slice().try_into().unwrap(),
            ahead: vec![Ahead::default(); COUNT].into_boxed_slice().try_into().unwrap(),
            slack: (0, 0),
            may_call: [0; COUNT / 64],
            last_used: 0,
        }
    }

    /// Recomputes `ahead` from the distance tables and `slack`.
    fn find_ahead(&mut self, dpc_slack: u64, dma_slack: u64) {
        let slack =
            [0, dpc_slack, dma_slack].map(|slack| u32::try_from(slack).unwrap_or(u32::MAX - 1));
        for index in 0..COUNT {
            let quiet = [self.halt[index], self.dpc[index], self.dma[index]];
            let jump = self.jump[index];
            let mut ahead = Ahead {
                cycles: u32::MAX,
                before_jump: u32::MAX,
                writes: self.jump_writes[index],
                jump,
                rs: 0,
            };
            if jump != NEVER {
                ahead.rs =
                    (self.decoded[(index + usize::from(jump)) % COUNT].word >> 21 & 31) as u8;
            }
            for (quiet, slack) in quiet.into_iter().zip(slack) {
                if quiet == NEVER {
                    continue;
                }
                let cycles = (u32::from(quiet) / 2).saturating_add(slack).min(u32::MAX - 1);
                ahead.cycles = ahead.cycles.min(cycles);
                if jump == NEVER || quiet < jump + 2 {
                    ahead.before_jump = ahead.before_jump.min(cycles);
                }
            }
            self.ahead[index] = ahead;
        }
        self.slack = (dpc_slack, dma_slack);
    }

    /// Computes all tables in place for `imem`.
    fn compute(&mut self, imem: &Memory, hash: u64, dpc_slack: u64, dma_slack: u64) {
        *self.imem = *imem;
        self.hash = hash;
        for index in 0..COUNT {
            self.decoded[index] = decode(word(imem, index));
        }
        distances(&self.decoded, is_seen, &mut self.quiet);
        distances(&self.decoded, is_halt, &mut self.halt);
        distances(&self.decoded, is_dpc, &mut self.dpc);
        distances(&self.decoded, is_dma, &mut self.dma);
        // From the end of each straight run backwards, twice around IMEM, so that runs that wrap are found too.
        let (mut jump, mut writes) = (NEVER, 0);
        for step in (0..2 * COUNT).rev() {
            let index = step % COUNT;
            let instruction = &self.decoded[index];
            (jump, writes) = match instruction.op {
                Op::Jr | Op::Jalr => (0, 0),
                _ if instruction.has(BRANCH) => (NEVER, 0),
                _ => (jump.saturating_add(1), writes | scalar_writes(instruction)),
            };
            self.jump[index] = jump;
            self.jump_writes[index] = writes;
        }
        self.may_call = [0; COUNT / 64];
        for (index, instruction) in self.decoded.iter().enumerate() {
            if is_seen(instruction) {
                for at in (0..3).map(|before| (index + COUNT - before) % COUNT) {
                    self.may_call[at / 64] |= 1 << (at % 64);
                }
            }
        }
        self.find_ahead(dpc_slack, dma_slack);
    }
}

/// Hash-indexed LRU pool of IMEM lookahead snapshots.
struct Kept {
    entries: Vec<Found>,
    index: [u16; INDEX_SIZE],
    tick: u64,
}

impl Default for Kept {
    fn default() -> Self {
        Self { entries: Vec::new(), index: [EMPTY; INDEX_SIZE], tick: 0 }
    }
}

impl Kept {
    fn rebuild_index(&mut self) {
        self.index.fill(EMPTY);
        for (idx, entry) in self.entries.iter().enumerate() {
            let mut slot = (entry.hash as usize) & (INDEX_SIZE - 1);
            while self.index[slot] != EMPTY {
                slot = (slot + 1) & (INDEX_SIZE - 1);
            }
            self.index[slot] = idx as u16;
        }
    }

    fn insert_index(&mut self, hash: u64, idx: usize) {
        let mut slot = (hash as usize) & (INDEX_SIZE - 1);
        while self.index[slot] != EMPTY {
            slot = (slot + 1) & (INDEX_SIZE - 1);
        }
        self.index[slot] = idx as u16;
    }

    fn find_exact(&self, hash: u64, imem: &Memory) -> Option<usize> {
        let mut slot = (hash as usize) & (INDEX_SIZE - 1);
        loop {
            let idx = self.index[slot];
            if idx == EMPTY {
                return None;
            }
            let entry = &self.entries[usize::from(idx)];
            if entry.hash == hash && entry.imem[..] == imem[..] {
                return Some(usize::from(idx));
            }
            slot = (slot + 1) & (INDEX_SIZE - 1);
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }
}

/// What is known of IMEM. All of it can be forgotten at any time.
pub(crate) struct Cache {
    /// Active snapshot inside [`Cache::kept`], valid whenever `!self.stale`.
    active: Option<usize>,
    /// Lazy per-word decode buffer used only while `self.stale` is true.
    stale_decoded: Box<[Instruction; COUNT]>,
    stale_valid: [u64; 16],
    /// How much later than a write to the RDP's registers, and than the start of a DMA, the console needs to know of them
    /// ([`Bus::dpc_write_slack`](crate::Bus::dpc_write_slack) and [`Bus::dma_start_slack`](crate::Bus::dma_start_slack)).
    pub(crate) dpc_slack: u64,
    pub(crate) dma_slack: u64,
    /// Whether IMEM changed after `quiet` was found.
    stale: bool,
    /// How often `quiet` was found.
    found: u64,
    /// What was found for other contents of IMEM.
    kept: Kept,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            active: None,
            stale_decoded: vec![Instruction::default(); COUNT]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            stale_valid: [0; 16],
            dpc_slack: 0,
            dma_slack: 0,
            stale: true,
            found: 0,
            kept: Kept::default(),
        }
    }
}

/// Clones only the currently active snapshot (if ready), not the full pool of kept IMEMs.
impl Clone for Cache {
    fn clone(&self) -> Self {
        let mut kept = Kept::default();
        let active = if !self.stale
            && let Some(idx) = self.active
        {
            let entry = self.kept.entries[idx].clone();
            let hash = entry.hash;
            kept.entries.push(entry);
            kept.insert_index(hash, 0);
            kept.tick = 1;
            Some(0)
        } else {
            None
        };
        Self {
            active,
            stale_decoded: vec![Instruction::default(); COUNT]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            stale_valid: [0; 16],
            dpc_slack: self.dpc_slack,
            dma_slack: self.dma_slack,
            stale: self.stale,
            found: self.found,
            kept,
        }
    }
}

/// It says nothing about the state.
impl PartialEq for Cache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl core::fmt::Debug for Cache {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Cache")
    }
}

/// The word of IMEM that an address is in.
fn word(imem: &Memory, index: usize) -> u32 {
    let at = index % COUNT * 4;
    u32::from_be_bytes([imem[at], imem[at + 1], imem[at + 2], imem[at + 3]])
}

/// For one instruction: at least how many cycles come before a signal, with the slack ([`Rsp::next_signal`](crate::Rsp::next_signal)),
/// and what is needed to follow a jump to an address in a register from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Ahead {
    /// The cycles, as the tables say. `u32::MAX` is never.
    cycles: u32,
    /// The same, but only for signals before the jump's target: on the straight way to it, or in its delay slot.
    before_jump: u32,
    /// What may be written before the jump.
    writes: u32,
    /// How many instructions come before the jump, or [`NEVER`].
    jump: u16,
    /// The jump's register.
    rs: u8,
}

/// Which instructions a table is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// What can be seen from outside, or see something outside.
    Seen,
    /// What can set the interrupt: BREAK and MTC0 to SP_STATUS.
    Halt,
    /// MTC0 to the RDP's registers.
    Dpc,
    /// MTC0 to SP_DMA_RD_LEN, as a DMA into IMEM changes the program.
    Dma,
}

/// BREAK and MTC0 to SP_STATUS, which can set the interrupt.
fn is_halt(instruction: &Instruction) -> bool {
    match instruction.op {
        Op::Break => true,
        Op::Mtc0 => instruction.word >> 11 & 15 == 4,
        _ => false,
    }
}

/// MTC0 to the RDP's registers.
fn is_dpc(instruction: &Instruction) -> bool {
    instruction.op == Op::Mtc0 && instruction.word >> 11 & 8 != 0
}

/// MTC0 to SP_DMA_RD_LEN.
fn is_dma(instruction: &Instruction) -> bool {
    instruction.op == Op::Mtc0 && instruction.word >> 11 & 15 == 2
}

/// Whether something outside could see this instruction, or it could see something outside: it can halt,
/// change the status or the interrupt, start a DMA, or use the RDP's registers.
fn is_seen(instruction: &Instruction) -> bool {
    let register = instruction.word >> 11 & 31;
    match instruction.op {
        Op::Break => true,
        Op::Mfc0 => register & 8 != 0,
        Op::Mtc0 => register & 8 != 0 || matches!(register & 7, 2..=4),
        _ => false,
    }
}

impl Cache {
    /// Active snapshot, if any.
    #[inline(always)]
    fn active_entry(&self) -> Option<&Found> {
        self.active.map(|idx| &self.kept.entries[idx])
    }

    /// The instruction at an address.
    #[inline(always)]
    pub(crate) fn fetch(&mut self, imem: &Memory, pc: u16) -> Instruction {
        let index = usize::from(pc >> 2) % COUNT;
        if !self.stale
            && let Some(active) = self.active
        {
            return self.kept.entries[active].decoded[index];
        }
        self.fetch_stale(imem, index)
    }

    /// Whether the instruction at an address or one of the two after it can call the [`Bus`](crate::Bus), as [`is_seen`] says. `true` where it
    /// is not known.
    #[inline(always)]
    pub(crate) fn may_call(&self, pc: u16) -> bool {
        let index = usize::from(pc >> 2) % COUNT;
        self.stale
            || self
                .active_entry()
                .is_none_or(|entry| entry.may_call[index / 64] >> (index % 64) & 1 != 0)
    }

    /// Lazy fetch while IMEM has pending unanalyzed changes.
    #[inline(never)]
    fn fetch_stale(&mut self, imem: &Memory, index: usize) -> Instruction {
        let bit = 1u64 << (index & 63);
        let mask = &mut self.stale_valid[index >> 6];
        let slot = &mut self.stale_decoded[index];
        if *mask & bit == 0 {
            *slot = decode(word(imem, index));
            *mask |= bit;
        }
        *slot
    }

    /// The word at this address of IMEM may have changed.
    pub(crate) fn changed(&mut self, address: usize) {
        if !self.stale {
            self.stale = true;
            self.stale_valid = [0; 16];
        } else {
            let index = address / 4 % COUNT;
            self.stale_valid[index >> 6] &= !(1u64 << (index & 63));
        }
    }

    /// Any of IMEM may have changed.
    pub(crate) fn forget(&mut self) {
        self.stale = true;
        self.stale_valid = [0; 16];
    }

    /// How often [`Cache::look_ahead`] had something to do.
    pub(crate) fn times_found(&self) -> u64 {
        self.found
    }

    /// How many instructions run at least, from this one on, before one of this kind. [`Cache::look_ahead`]
    /// has to be up to date. When it is not, it is 0. `u16::MAX` is never.
    ///
    /// `next` is the address after this one, which is elsewhere in a delay slot.
    pub(crate) fn quiet(&self, kind: Kind, pc: u16, next: u16) -> u16 {
        if self.stale {
            return 0;
        }
        let Some(entry) = self.active_entry() else {
            return 0;
        };
        let table = match kind {
            Kind::Seen => &entry.quiet,
            Kind::Halt => &entry.halt,
            Kind::Dpc => &entry.dpc,
            Kind::Dma => &entry.dma,
        };
        let index = usize::from(pc >> 2) % COUNT;
        let here = table[index];
        if here == 0 {
            0
        } else if usize::from(next >> 2) % COUNT == (index + 1) % COUNT {
            here
        } else {
            // A delay slot. A jump in it makes `next` a delay slot too, so then nothing more is known.
            1 + if entry.decoded[index].has(BRANCH) {
                0
            } else {
                table[usize::from(next >> 2) % COUNT].min(NEVER - 1)
            }
        }
    }

    /// Whether the tables are up to date.
    pub(crate) fn is_ready(&self) -> bool {
        !self.stale
    }

    /// Finds all tables for all of IMEM, when that has changed.
    pub(crate) fn look_ahead(&mut self, imem: &Memory) {
        if !self.stale {
            return;
        }
        self.stale = false;
        self.found += 1;
        let hash = hash_imem(imem);
        if self.find_kept(imem, hash) {
            return;
        }
        let tick = self.kept.next_tick();
        let idx = if self.kept.entries.len() < KEPT {
            let idx = self.kept.entries.len();
            self.kept.entries.push(Found::empty());
            self.kept.entries[idx].compute(imem, hash, self.dpc_slack, self.dma_slack);
            self.kept.entries[idx].last_used = tick;
            self.kept.insert_index(hash, idx);
            idx
        } else {
            let idx = self
                .kept
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used)
                .map_or(0, |(idx, _)| idx);
            self.kept.entries[idx].compute(imem, hash, self.dpc_slack, self.dma_slack);
            self.kept.entries[idx].last_used = tick;
            self.kept.rebuild_index();
            idx
        };
        self.active = Some(idx);
    }

    /// Activates a kept snapshot for `imem` in place if one matches, avoiding copying tables.
    /// **A content that differs from a kept one only in a few words that change no table** (both before and after: no branch,
    /// nothing of the four kinds, and the same scalar registers written, which is all that the tables look at) has the same tables,
    /// with those words decoded again; it updates that snapshot in place.
    fn find_kept(&mut self, imem: &Memory, hash: u64) -> bool {
        if let Some(idx) = self.active
            && self.kept.entries[idx].hash == hash
            && self.kept.entries[idx].imem[..] == imem[..]
        {
            self.activate(idx);
            return true;
        }
        if let Some(idx) = self.kept.find_exact(hash, imem) {
            self.activate(idx);
            return true;
        }
        // Check the currently active snapshot first for small data-only changes, then the rest of the pool.
        let neutral = self
            .active
            .filter(|&idx| neutral_changes(&self.kept.entries[idx], imem))
            .or_else(|| {
                self.kept
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|&(idx, _)| Some(idx) != self.active)
                    .find(|(_, found)| neutral_changes(found, imem))
                    .map(|(idx, _)| idx)
            });
        let Some(idx) = neutral else {
            return false;
        };
        let found = &mut self.kept.entries[idx];
        for (index, (old, new)) in
            found.imem.as_chunks_mut::<4>().0.iter_mut().zip(imem.as_chunks::<4>().0).enumerate()
        {
            if old != new {
                *old = *new;
                found.decoded[index] = decode(u32::from_be_bytes(*new));
            }
        }
        found.hash = hash;
        self.kept.rebuild_index();
        self.activate(idx);
        true
    }

    /// Switches `self.active` to `idx` in place and refreshes `ahead` only if slack changed.
    fn activate(&mut self, idx: usize) {
        let tick = self.kept.next_tick();
        let entry = &mut self.kept.entries[idx];
        entry.last_used = tick;
        if entry.slack != (self.dpc_slack, self.dma_slack) {
            entry.find_ahead(self.dpc_slack, self.dma_slack);
        }
        self.active = Some(idx);
    }

    /// Sets the slack, and finds [`Cache::ahead`] again if it changed.
    #[inline]
    pub(crate) fn set_slack(&mut self, dpc: u64, dma: u64) {
        if (dpc, dma) != (self.dpc_slack, self.dma_slack) {
            (self.dpc_slack, self.dma_slack) = (dpc, dma);
            if !self.stale
                && let Some(idx) = self.active
            {
                self.kept.entries[idx].find_ahead(dpc, dma);
            }
        }
    }

    /// **At least how many cycles come from `pc` on before a signal,** with the slack, as [`Rsp::next_signal`](crate::Rsp::next_signal)
    /// counts them, or `u32::MAX` for never. Not in a delay slot, and only while [`Cache::is_ready`]. Where the program goes on straight to a
    /// jump to an address in a register that nothing in between writes, it follows the jump to `registers[rs]`, and counts at least
    /// half of the instructions up to there and what the target has. That is never later than counting them together.
    #[inline]
    pub(crate) fn signal_cycles(&self, pc: u16, registers: &[u32; 32]) -> u32 {
        let Some(entry) = self.active_entry() else {
            return 0;
        };
        let ahead = &entry.ahead[usize::from(pc >> 2) % COUNT];
        if ahead.jump != NEVER && ahead.writes & 1 << ahead.rs == 0 {
            let target = &entry.ahead[(registers[usize::from(ahead.rs)] >> 2) as usize % COUNT];
            let through = (u32::from(ahead.jump) + 2) / 2;
            ahead.before_jump.min(target.cycles.saturating_add(through))
        } else {
            ahead.cycles
        }
    }

    /// How many instructions run at least from `pc` on before one of these three kinds, with the target of a jump to an address in a
    /// register known where it is certain: when the program goes on straight to such a jump, and nothing in between writes its register.
    /// Then that jump's delay slot does not lead anywhere, but to `registers[rs]`. `[u16::MAX; 3]` is never. Not in a delay slot.
    #[inline]
    pub(crate) fn quiet_signals(&self, pc: u16, registers: &[u32; 32]) -> [u16; 3] {
        let Some(entry) = self.active_entry() else {
            return [0; 3];
        };
        let index = usize::from(pc >> 2) % COUNT;
        let mut quiet = [entry.halt[index], entry.dpc[index], entry.dma[index]];
        let jump = entry.jump[index];
        if jump != NEVER {
            let at = (index + usize::from(jump)) % COUNT;
            let rs = (entry.decoded[at].word >> 21 & 31) as usize;
            if entry.jump_writes[index] & 1 << rs == 0 {
                // Up to the delay slot, what the tables say is on this straight way. After it, they say "anywhere", which is now known.
                let target = (registers[rs] >> 2) as usize % COUNT;
                let through = jump + 2;
                for (quiet, table) in quiet.iter_mut().zip([&entry.halt, &entry.dpc, &entry.dma]) {
                    if *quiet == through {
                        *quiet = table[target].saturating_add(through);
                    }
                }
            }
        }
        quiet
    }
}

/// The most words in which IMEM can differ from a kept content that is taken with them decoded again.
const FEW: usize = 8;
/// The bytes of IMEM that are compared at once before their words are.
const LINE: usize = 64;

/// Whether an instruction changes none of the tables but through the scalar registers that it writes: no branch, jump or BREAK, and none
/// of the kinds of the tables.
fn plain(instruction: &Instruction) -> bool {
    !instruction.has(BRANCH)
        && !is_seen(instruction)
        && !is_halt(instruction)
        && !is_dpc(instruction)
        && !is_dma(instruction)
}

/// Whether IMEM differs from a kept content in a few words at most, and each of them is [`plain`] before and after, with the same
/// [`scalar_writes`]: then all tables are the same.
fn neutral_changes(found: &Found, imem: &Memory) -> bool {
    let mut changes = 0;
    // Most lines are the same, or most are not.
    for (line, (old, new)) in
        found.imem.as_chunks::<LINE>().0.iter().zip(imem.as_chunks::<LINE>().0).enumerate()
    {
        if old == new {
            continue;
        }
        for (n, (old, new)) in old.as_chunks::<4>().0.iter().zip(new.as_chunks::<4>().0).enumerate()
        {
            if old == new {
                continue;
            }
            changes += 1;
            if changes > FEW {
                return false;
            }
            let before = &found.decoded[line * (LINE / 4) + n];
            let after = decode(u32::from_be_bytes(*new));
            if !plain(before) || !plain(&after) || scalar_writes(before) != scalar_writes(&after) {
                return false;
            }
        }
    }
    true
}

/// The scalar registers that an instruction may write: RT and RD for all but those that surely write none. More is fine.
fn scalar_writes(instruction: &Instruction) -> u32 {
    let op = instruction.op as u8;
    let none = matches!(
        instruction.op,
        Op::Stale
            | Op::Nothing
            | Op::Sb
            | Op::Sh
            | Op::Sw
            | Op::Mtc0
            | Op::Mtc2
            | Op::Ctc2
            | Op::Break
    ) || op >= Op::Lbv as u8;
    if none { 0 } else { 1 << (instruction.word >> 16 & 31) | 1 << (instruction.word >> 11 & 31) }
}

/// For each instruction, the shortest way to one that `counts`, over all ways that the program could take. The ways are:
///
/// - to the next instruction, from each one;
/// - from the instruction after a branch or a jump to where that goes, as it is in the delay slot;
/// - from the one after a jump to an address in a register to anywhere. So it has a 1 at most;
/// - a branch or a jump right after another one counts, as the ways are others there.
fn distances(
    decoded: &[Instruction; COUNT],
    counts: fn(&Instruction) -> bool,
    quiet: &mut [u16; COUNT],
) {
    // The delay slots that lead to each instruction, as a list for each: the first, and the
    // next one after each slot.
    const END: u16 = u16::MAX;
    let mut first = [END; COUNT];
    let mut more = [END; COUNT];
    // What was found, with the smallest first.
    let mut queue = [0u16; COUNT];
    let mut end = 0;
    quiet.fill(NEVER);
    // First those that count.
    for index in 0..COUNT {
        let instruction = &decoded[index];
        let before = &decoded[(index + COUNT - 1) % COUNT];
        if counts(instruction) || instruction.has(BRANCH) && before.has(BRANCH) {
            quiet[index] = 0;
            queue[end] = index as u16;
            end += 1;
        }
    }
    // Then those after jumps to a register, which have a 1. All that the first ones lead to have
    // that at least, so they can come after these.
    for (index, instruction) in decoded.iter().enumerate() {
        let slot = (index + 1) % COUNT;
        let target = match instruction.op {
            Op::J | Op::Jal => instruction.word as usize % COUNT,
            Op::Jr | Op::Jalr => {
                if quiet[slot] == NEVER {
                    quiet[slot] = 1;
                    queue[end] = slot as u16;
                    end += 1;
                }
                continue;
            }
            Op::Break => continue,
            _ if instruction.has(BRANCH) => (slot + (instruction.word & 0xffff) as usize) % COUNT,
            _ => continue,
        };
        more[slot] = first[target];
        first[target] = slot as u16;
    }
    // Then, from each one that was found, those that lead to it.
    let mut done = 0;
    while done < end {
        let index = usize::from(queue[done]);
        done += 1;
        let next = quiet[index] + 1;
        let mut reach = |from: usize| {
            if quiet[from] == NEVER {
                quiet[from] = next;
                queue[end] = from as u16;
                end += 1;
            }
        };
        reach((index + COUNT - 1) % COUNT);
        let mut slot = first[index];
        while slot != END {
            reach(usize::from(slot));
            slot = more[usize::from(slot)];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IMEM with words from a simple generator, with some branches, jumps, BREAK and MTC0 among them.
    fn imem(seed: u32) -> Memory {
        let mut imem = [0; 4096];
        let mut x = seed;
        for word in imem.as_chunks_mut::<4>().0 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let value = match x >> 28 {
                0 => 0x1000_0000 | (x >> 8 & 0x3ff_ffff) & 0x03ff_00ff,
                1 => 0x0800_0000 | (x >> 4 & 0x3ff),
                2 => 0x0000_000d,
                3 => 0x4080_0000 | (x >> 4 & 0x001f_7800),
                4 => 0x0000_0008 | (x >> 4 & 0x03e0_0000),
                _ => x >> 4 & 0x03ff_ffff,
            };
            *word = value.to_be_bytes();
        }
        imem
    }

    #[test]
    fn what_is_found_again_for_imem_that_was_seen_before_is_what_is_found_for_it_anew() {
        let (a, b) = (imem(1), imem(2));
        let mut cache = Cache::default();
        cache.set_slack(3, 5);
        for imem in [&a, &b] {
            cache.forget();
            cache.look_ahead(imem);
        }
        cache.set_slack(4, 6);
        cache.forget();
        cache.look_ahead(&a);
        let mut fresh = Cache::default();
        fresh.set_slack(4, 6);
        fresh.look_ahead(&a);
        assert!(same_tables(&cache, &fresh));
        assert_eq!(cache.times_found(), 3);
    }

    /// The tables of two caches are the same.
    fn same_tables(a: &Cache, b: &Cache) -> bool {
        let (Some(a), Some(b)) = (a.active_entry(), b.active_entry()) else {
            return false;
        };
        a.decoded == b.decoded
            && a.quiet == b.quiet
            && a.halt == b.halt
            && a.dpc == b.dpc
            && a.dma == b.dma
            && a.jump == b.jump
            && a.jump_writes == b.jump_writes
            && a.ahead == b.ahead
    }

    #[test]
    fn more_than_sixteen_imems_are_kept_in_the_lookahead_pool() {
        let imems: Vec<Memory> = (10..42u32).map(imem).collect();
        let mut cache = Cache::default();
        for m in &imems {
            cache.forget();
            cache.look_ahead(m);
        }
        assert_eq!(cache.kept.entries.len(), imems.len());
        // Cycling back through all 32 should hit in place without growing or evicting.
        for (i, m) in imems.iter().enumerate() {
            cache.forget();
            cache.look_ahead(m);
            assert_eq!(cache.active, Some(i));
            let mut fresh = Cache::default();
            fresh.look_ahead(m);
            assert!(same_tables(&cache, &fresh));
        }
    }

    #[test]
    fn imem_that_differs_from_one_seen_before_in_a_few_words_has_what_is_found_for_it_anew() {
        let a = imem(3);
        // ADDIU r5, r0, n (no table looks at it but for r5), and ADDIU r6 (another register), and BREAK.
        let words: [u32; 3] = [0x2405_0000, 0x2406_0000, 0x0000_000d];
        for word in words {
            for at in [0x100, 0xec0] {
                let mut b = a;
                b[at..at + 4].copy_from_slice(&0x2405_1234u32.to_be_bytes());
                let mut c = b;
                c[at..at + 4].copy_from_slice(&(word | 7).to_be_bytes());
                let mut cache = Cache::default();
                for imem in [&b, &a, &c] {
                    cache.forget();
                    cache.look_ahead(imem);
                }
                let mut fresh = Cache::default();
                fresh.look_ahead(&c);
                assert!(same_tables(&cache, &fresh), "{word:08x} at {at:x}");
            }
        }
    }
}
