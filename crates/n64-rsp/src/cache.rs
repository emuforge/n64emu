//! What is found ahead from IMEM: what each instruction is, and for each place in the program, how many
//! instructions come at least before one that does something of a kind. It is not in a state, and no
//! result depends on it, but the times that the console asks for do.

use crate::decode::{BRANCH, Instruction, Op, decode};
use crate::transfer::Memory;

/// Instructions in IMEM.
const COUNT: usize = 1024;
/// For instructions from which nothing outside is ever reached.
const NEVER: u16 = u16::MAX;

/// What is known of IMEM. All of it can be forgotten at any time.
#[derive(Clone)]
pub(crate) struct Cache {
    decoded: Box<[Instruction; COUNT]>,
    /// For each instruction, how many others come before one that can be seen from outside.
    quiet: Box<[u16; COUNT]>,
    /// The same, before BREAK or MTC0 to SP_STATUS, which can set the interrupt.
    halt: Box<[u16; COUNT]>,
    /// The same, before MTC0 to the RDP's registers.
    dpc: Box<[u16; COUNT]>,
    /// The same, before MTC0 to SP_DMA_RD_LEN, which can start a DMA into IMEM.
    dma: Box<[u16; COUNT]>,
    /// How much later than a write to the RDP's registers, and than the start of a DMA, the console needs to know of them
    /// ([`Bus::dpc_write_slack`](crate::Bus::dpc_write_slack) and [`Bus::dma_start_slack`](crate::Bus::dma_start_slack)).
    pub(crate) dpc_slack: u64,
    pub(crate) dma_slack: u64,
    /// For each instruction, how many instructions come before a jump to an address in a register (JR or JALR) when the program goes on
    /// straight from it, with no other branch, jump or BREAK in between, and `u16::MAX` without one. Our own.
    jump: Box<[u16; COUNT]>,
    /// The scalar registers that those instructions in between may write.
    jump_writes: Box<[u32; COUNT]>,
    /// What [`Cache::signal_cycles`] needs of each instruction, found from the tables and the slack in one place.
    ahead: Box<[Ahead; COUNT]>,
    /// A hash of IMEM, while it is known.
    hash: Option<u64>,
    /// For developers: how often each kind of instruction was the bound of [`Rsp::next_signal`](crate::Rsp::next_signal) at a stop.
    pub(crate) bounds: [u64; 6],
    /// Whether IMEM changed after `quiet` was found.
    stale: bool,
    /// How often `quiet` was found.
    found: u64,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            decoded: Box::new([Instruction::default(); COUNT]),
            quiet: Box::new([0; COUNT]),
            halt: Box::new([0; COUNT]),
            jump: Box::new([NEVER; COUNT]),
            hash: None,
            ahead: Box::new([Ahead::default(); COUNT]),
            jump_writes: Box::new([0; COUNT]),
            dpc: Box::new([0; COUNT]),
            dma: Box::new([0; COUNT]),
            dpc_slack: 0,
            dma_slack: 0,
            bounds: [0; 6],
            stale: true,
            found: 0,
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
#[derive(Clone, Copy, Debug, Default)]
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
    /// The instruction at an address.
    #[inline(always)]
    pub(crate) fn fetch(&mut self, imem: &Memory, pc: u16) -> Instruction {
        let index = usize::from(pc >> 2) % COUNT;
        let slot = &mut self.decoded[index];
        if slot.op == Op::Stale {
            *slot = decode(word(imem, index));
        }
        *slot
    }

    /// The word at this address of IMEM may have changed.
    pub(crate) fn changed(&mut self, address: usize) {
        self.decoded[address / 4 % COUNT].op = Op::Stale;
        self.stale = true;
        self.hash = None;
    }

    /// Any of IMEM may have changed.
    pub(crate) fn forget(&mut self) {
        self.decoded.fill(Instruction::default());
        self.stale = true;
        self.hash = None;
    }

    /// A hash of IMEM, found again after it changed.
    pub(crate) fn hash(&mut self, imem: &Memory) -> u64 {
        *self.hash.get_or_insert_with(|| {
            imem.as_chunks::<8>().0.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, word| {
                (hash ^ u64::from_le_bytes(*word))
                    .wrapping_mul(0x0000_0100_0000_01b3)
                    .rotate_left(29)
            })
        })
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
        let table = match kind {
            Kind::Seen => &self.quiet,
            Kind::Halt => &self.halt,
            Kind::Dpc => &self.dpc,
            Kind::Dma => &self.dma,
        };
        let index = usize::from(pc >> 2) % COUNT;
        let here = table[index];
        if self.stale || here == 0 {
            0
        } else if usize::from(next >> 2) % COUNT == (index + 1) % COUNT {
            here
        } else {
            // A delay slot. A jump in it makes `next` a delay slot too, so then nothing more is known.
            1 + if self.decoded[index].has(BRANCH) {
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

    /// Finds both tables for all of IMEM, when that has changed.
    pub(crate) fn look_ahead(&mut self, imem: &Memory) {
        if !self.stale {
            return;
        }
        self.stale = false;
        self.found += 1;
        for index in 0..COUNT {
            self.fetch(imem, (index * 4) as u16);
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
        self.find_ahead();
    }

    /// Sets the slack, and finds [`Cache::ahead`] again if it changed.
    #[inline]
    pub(crate) fn set_slack(&mut self, dpc: u64, dma: u64) {
        if (dpc, dma) != (self.dpc_slack, self.dma_slack) {
            (self.dpc_slack, self.dma_slack) = (dpc, dma);
            if !self.stale {
                self.find_ahead();
            }
        }
    }

    /// Finds [`Cache::ahead`] from the tables and the slack.
    fn find_ahead(&mut self) {
        let slack = [0, self.dpc_slack, self.dma_slack]
            .map(|slack| u32::try_from(slack).unwrap_or(u32::MAX - 1));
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
    }

    /// **At least how many cycles come from `pc` on before a signal,** with the slack, as [`Rsp::next_signal`](crate::Rsp::next_signal)
    /// counts them, or `u32::MAX` for never. Not in a delay slot, and only while [`Cache::is_ready`]. Where the program goes on straight to a
    /// jump to an address in a register that nothing in between writes, it follows the jump to `registers[rs]`, and counts at least
    /// half of the instructions up to there and what the target has. That is never later than counting them together.
    #[inline]
    pub(crate) fn signal_cycles(&self, pc: u16, registers: &[u32; 32]) -> u32 {
        let ahead = &self.ahead[usize::from(pc >> 2) % COUNT];
        if ahead.jump != NEVER && ahead.writes & 1 << ahead.rs == 0 {
            let target = &self.ahead[(registers[usize::from(ahead.rs)] >> 2) as usize % COUNT];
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
        let index = usize::from(pc >> 2) % COUNT;
        let mut quiet = [self.halt[index], self.dpc[index], self.dma[index]];
        let jump = self.jump[index];
        if jump != NEVER {
            let at = (index + usize::from(jump)) % COUNT;
            let rs = (self.decoded[at].word >> 21 & 31) as usize;
            if self.jump_writes[index] & 1 << rs == 0 {
                // Up to the delay slot, what the tables say is on this straight way. After it, they say "anywhere", which is now known.
                let target = (registers[rs] >> 2) as usize % COUNT;
                let through = jump + 2;
                for (quiet, table) in quiet.iter_mut().zip([&self.halt, &self.dpc, &self.dma]) {
                    if *quiet == through {
                        *quiet = table[target].saturating_add(through);
                    }
                }
            }
        }
        quiet
    }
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
