//! What is found ahead from IMEM: what each instruction is, and how long no instruction can
//! reach anything outside. It is not in a state, and no result depends on it. The second is only
//! for [`Rsp::run_to_counted`](crate::Rsp::run_to_counted), and is not found otherwise.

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
    }

    /// Any of IMEM may have changed.
    pub(crate) fn forget(&mut self) {
        self.decoded.fill(Instruction::default());
        self.stale = true;
    }

    /// How often [`Cache::look_ahead`] had something to do.
    pub(crate) fn times_found(&self) -> u64 {
        self.found
    }

    /// How many instructions run at least, from this one on, before one that can be seen. [`Cache::look_ahead`]
    /// has to be up to date. When it is not, it is 0.
    ///
    /// `next` is the address after this one, which is elsewhere in a delay slot.
    pub(crate) fn quiet(&self, pc: u16, next: u16) -> u16 {
        let index = usize::from(pc >> 2) % COUNT;
        let here = self.quiet[index];
        if self.stale || here == 0 {
            0
        } else if usize::from(next >> 2) % COUNT == (index + 1) % COUNT {
            here
        } else {
            // A delay slot. A jump in it makes `next` a delay slot too, so then nothing more is known.
            1 + if self.decoded[index].has(BRANCH) {
                0
            } else {
                self.quiet[usize::from(next >> 2) % COUNT].min(NEVER - 1)
            }
        }
    }

    /// Finds `quiet` for all of IMEM, when that has changed. It is the shortest way to an
    /// instruction that can be seen, over all ways that the program could take. The ways are:
    ///
    /// - to the next instruction, from each one;
    /// - from the instruction after a branch or a jump to where that goes, as it is in the delay slot;
    /// - from the one after a jump to an address in a register to anywhere. So it has a 1 at most;
    /// - a branch or a jump right after another one counts as seen, as the ways are others there.
    pub(crate) fn look_ahead(&mut self, imem: &Memory) {
        if !self.stale {
            return;
        }
        self.stale = false;
        self.found += 1;
        for index in 0..COUNT {
            self.fetch(imem, (index * 4) as u16);
        }
        // The delay slots that lead to each instruction, as a list for each: the first, and the
        // next one after each slot.
        const END: u16 = u16::MAX;
        let mut first = [END; COUNT];
        let mut more = [END; COUNT];
        // What was found, with the smallest first.
        let mut queue = [0u16; COUNT];
        let mut end = 0;
        self.quiet.fill(NEVER);
        // First those that are seen.
        for index in 0..COUNT {
            let instruction = &self.decoded[index];
            let before = &self.decoded[(index + COUNT - 1) % COUNT];
            if is_seen(instruction) || instruction.has(BRANCH) && before.has(BRANCH) {
                self.quiet[index] = 0;
                queue[end] = index as u16;
                end += 1;
            }
        }
        // Then those after jumps to a register, which have a 1. All that the first ones lead to have
        // that at least, so they can come after these.
        for index in 0..COUNT {
            let instruction = &self.decoded[index];
            let slot = (index + 1) % COUNT;
            let target = match instruction.op {
                Op::J | Op::Jal => instruction.word as usize % COUNT,
                Op::Jr | Op::Jalr => {
                    if self.quiet[slot] == NEVER {
                        self.quiet[slot] = 1;
                        queue[end] = slot as u16;
                        end += 1;
                    }
                    continue;
                }
                Op::Break => continue,
                _ if instruction.has(BRANCH) => {
                    (slot + (instruction.word & 0xffff) as usize) % COUNT
                }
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
            let next = self.quiet[index] + 1;
            let mut reach = |from: usize| {
                if self.quiet[from] == NEVER {
                    self.quiet[from] = next;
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
}
