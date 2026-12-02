//! The serial interface (SI): its registers, and how long its accesses take. The PIF is [`crate::parts::Pif`].
//!
//! **Source:** n64brew's Serial Interface page, and its Memory map for direct accesses. It does not say how fast the
//! bus is: [`SI_BIT`] and [`SI_HEAD`] are guesses.

use forge_state::{state_enum, state_struct};

use crate::{
    time::NEVER,
    timing::{SI_BIT, SI_HEAD},
};

/// How long it takes to move a word and a block, without what the PIF does before it answers.
pub(crate) const WORD: u64 = (SI_HEAD + 32) * SI_BIT;
pub(crate) const PIF_BLOCK: u64 = (SI_HEAD + 512) * SI_BIT;

/// What is on the bus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Job {
    #[default]
    None,
    /// A word goes to the PIF.
    WriteWord,
    /// A word comes from the PIF, which the register for it asked for.
    ReadWord,
    /// 64 bytes go to the PIF.
    WriteBlock,
    /// 64 bytes come from the PIF. They are here already, and go to the memory at the end.
    ReadBlock,
}
state_enum!(Job { None, WriteWord, ReadWord, WriteBlock, ReadBlock });

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Si {
    pub(crate) memory: u32,
    /// The PIF's address, of the last access.
    pub(crate) address: u32,
    /// The word of the last access.
    pub(crate) word: u32,
    /// Two requests came at the same time. Only turning the console off clears it.
    error: bool,
    pub(crate) job: Job,
    /// What the job does to the PIF is done.
    pub(crate) done: bool,
    until: u64,
    pub(crate) block: [u8; 64],
}
state_struct!(Si { memory, address, word, error, job, done, until, block });

impl Default for Si {
    fn default() -> Self {
        Self {
            memory: 0,
            address: 0,
            word: 0,
            error: false,
            job: Job::None,
            done: false,
            until: NEVER,
            block: [0; 64],
        }
    }
}

impl Si {
    /// When the job ends.
    pub(crate) fn next(&self) -> u64 {
        self.until
    }

    pub(crate) fn busy(&self) -> bool {
        self.job != Job::None
    }

    /// Whether another one can begin. **A direct write that comes during one is lost,** and so is a DMA, which sets the error.
    pub(crate) fn can_start(&mut self, dma: bool) -> bool {
        self.error |= dma && self.busy();
        !self.busy()
    }

    pub(crate) fn start(&mut self, job: Job, until: u64) {
        (self.job, self.until, self.done) = (job, until, false);
    }

    /// The job is over. After a block, the address is the last word's (the page says so for a read, and it is a guess for a write).
    pub(crate) fn end(&mut self) {
        if matches!(self.job, Job::ReadBlock | Job::WriteBlock) {
            self.memory = self.memory.wrapping_add(60) & 0xFF_FFFF;
        }
        (self.job, self.until) = (Job::None, NEVER);
    }

    /// Reads a register. `interrupt` is the MI's.
    pub(crate) fn read(&self, register: u32, interrupt: bool) -> u32 {
        match register {
            0 => self.memory,
            // **Guess:** both have the address of the last access. The page only has it for the first one
            1 | 4 => self.address,
            2 | 5 => self.word,
            6 => {
                // The states of the SI's machines are not known, so these bits are 0
                u32::from(interrupt) << 12
                    | u32::from(self.error) << 3
                    | u32::from(self.job == Job::WriteWord) << 1
                    | u32::from(self.busy())
            }
            _ => 0,
        }
    }

    pub(crate) fn is_sane(&self, now: u64) -> bool {
        self.memory <= 0xFF_FFFF
            && self.address & !0x7FC == 0
            && if self.busy() {
                (now..=now + (1 << 32)).contains(&self.until)
            } else {
                self.until == NEVER
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_dma_during_another_job_sets_the_error_and_it_stays() {
        let mut si = Si::default();
        assert!(si.can_start(true));
        si.start(Job::WriteWord, 100);
        assert_eq!(si.read(6, false), 0b11);
        assert!(!si.can_start(false));
        assert_eq!(si.read(6, false), 0b11);
        assert!(!si.can_start(true));
        si.end();
        assert_eq!(si.read(6, true), 1 << 12 | 1 << 3);
        assert_eq!(si.next(), NEVER);
    }

    #[test]
    fn the_address_is_the_last_word_s_after_a_block_and_stays_after_a_word() {
        let mut si = Si { memory: 0x1000, ..Si::default() };
        si.start(Job::WriteWord, 1);
        si.end();
        assert_eq!(si.read(0, false), 0x1000);
        si.start(Job::ReadBlock, 1);
        assert_eq!(si.read(6, false), 1);
        si.end();
        assert_eq!(si.read(0, false), 0x103C);
    }
}
