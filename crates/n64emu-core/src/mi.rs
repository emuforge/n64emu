//! The MIPS interface (MI): interrupts, and how the processor's accesses reach the memory.
//!
//! **Source:** n64brew's MIPS Interface page. What is a guess is named.

use forge_state::state_struct;

/// The interrupts, as they are in MI_INTERRUPT and MI_MASK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Interrupt {
    Sp = 1,
    Si = 2,
    Ai = 4,
    Vi = 8,
    Pi = 16,
    Dp = 32,
}

/// What most consoles say of their chips' versions.
const VERSION: u32 = 0x0202_0102;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mi {
    /// How many bytes a repeated write has, minus one.
    count: u8,
    /// The next write to the memory is repeated.
    pub(crate) repeat: bool,
    /// The processor sees the ninth bits.
    pub(crate) ebus: bool,
    /// 32 bits always go through the upper half of the bus.
    pub(crate) upper: bool,
    interrupts: u8,
    mask: u8,
    /// The 64 bits that the last write to a chip's register had on the bus, for one of the guesses ([`crate::OddRegisterWrites`]).
    pub(crate) last: u64,
}
state_struct!(Mi { count, repeat, ebus, upper, interrupts, mask, last });

impl Mi {
    /// Sets how many bytes a repeated write has, minus one, as a write of MI_MODE with its bit 8 does (our own start).
    pub(crate) fn set_count(&mut self, count: u32) {
        self.count = (count & 0x7F) as u8;
    }

    pub(crate) fn set(&mut self, interrupt: Interrupt, on: bool) {
        if on {
            self.interrupts |= interrupt as u8;
        } else {
            self.interrupts &= !(interrupt as u8);
        }
    }

    pub(crate) fn has(&self, interrupt: Interrupt) -> bool {
        self.interrupts & interrupt as u8 != 0
    }

    /// The line to the processor.
    pub(crate) fn line(&self) -> bool {
        self.interrupts & self.mask != 0
    }

    /// The interrupts, as MI_INTERRUPT has them.
    pub(crate) const fn interrupts(&self) -> u8 {
        self.interrupts
    }

    /// Which ones reach the processor, as MI_MASK has them.
    pub(crate) const fn mask(&self) -> u8 {
        self.mask
    }

    /// Accesses to the memory are the usual ones.
    pub(crate) fn plain(&self) -> bool {
        !(self.repeat || self.ebus || self.upper)
    }

    pub(crate) fn read(&self, register: u32) -> u32 {
        match register {
            0 => {
                u32::from(self.upper) << 9
                    | u32::from(self.ebus) << 8
                    | u32::from(self.repeat) << 7
                    | u32::from(self.count)
            }
            1 => VERSION,
            2 => self.interrupts.into(),
            _ => self.mask.into(),
        }
    }

    pub(crate) fn write(&mut self, register: u32, value: u32) {
        // Setting and clearing at the same time changes nothing
        let choose = |now: bool, clear: u32, set: u32| match (value >> clear & 1, value >> set & 1)
        {
            (1, 0) => false,
            (0, 1) => true,
            _ => now,
        };
        match register {
            0 => {
                // **Only a write that sets the repeat mode changes its count.** n64brew's table has the count as written by every write. Our
                // program 2 on the owner's console (record `m2-2026-12-01`) read 0Fh after writing only 400h and 200h, which is
                // what the boot code had left, and n64emu reads the same with this rule.
                if value & 1 << 8 != 0 {
                    self.count = (value & 0x7F) as u8;
                }
                self.repeat = choose(self.repeat, 7, 8);
                self.ebus = choose(self.ebus, 9, 10);
                self.upper = choose(self.upper, 12, 13);
                if value & 1 << 11 != 0 {
                    self.set(Interrupt::Dp, false);
                }
            }
            3 => {
                for bit in 0..6 {
                    let on = choose(self.mask >> bit & 1 != 0, bit * 2, bit * 2 + 1);
                    self.mask = self.mask & !(1 << bit) | u8::from(on) << bit;
                }
            }
            _ => {}
        }
    }

    /// Which bytes a repeated write to this address changes, from the first to the last one, and how many
    /// pieces of 8 bytes the RI sends. The mode ends. **The RI loses a carry from bit 2 to bit 3,** so a write that
    /// begins in the middle of 8 bytes can end too early, and then can be empty.
    pub(crate) fn repeated(&mut self, address: u32) -> (std::ops::RangeInclusive<u32>, u32) {
        self.repeat = false;
        let count = u32::from(self.count);
        let last = count & 0x78 | (count + address) & 7;
        (address..=(address & !7) + last, (count >> 3) + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mask_lets_an_interrupt_through_that_is_already_there() {
        let mut mi = Mi::default();
        mi.set(Interrupt::Vi, true);
        assert!(!mi.line());
        mi.write(3, 1 << 7);
        assert!(mi.line());
        assert_eq!([mi.read(2), mi.read(3)], [8, 8]);
        // Both at once change nothing
        mi.write(3, 3 << 6);
        assert!(mi.line());
        mi.write(3, 1 << 6);
        assert!(!mi.line() && mi.has(Interrupt::Vi));
    }

    #[test]
    fn each_interrupt_has_its_own_bits_in_the_mask() {
        for bit in 0..6 {
            let mut mi = Mi::default();
            mi.write(3, 2 << (bit * 2));
            assert_eq!(mi.read(3), 1 << bit);
            mi.write(3, 1 << (bit * 2));
            assert_eq!(mi.read(3), 0);
        }
    }

    #[test]
    fn the_modes_are_set_cleared_and_read_in_their_own_bits() {
        let mut mi = Mi::default();
        mi.write(0, 0x10F);
        assert_eq!(mi.read(0), 0x8F);
        mi.write(0, 1 << 10 | 1 << 13);
        assert_eq!(mi.read(0), 0x38F);
        mi.write(0, 1 << 7 | 1 << 9 | 1 << 12);
        assert!(mi.plain());
        mi.set(Interrupt::Dp, true);
        mi.write(0, 1 << 11);
        assert!(!mi.has(Interrupt::Dp));
    }

    /// As on the owner's console (record `m2-2026-12-01`)
    #[test]
    fn only_a_write_that_sets_the_repeat_mode_changes_its_count() {
        let mut mi = Mi::default();
        mi.write(0, 0x100 | 15);
        mi.write(0, 0x80);
        for value in [0x400, 0x200, 0x7F] {
            mi.write(0, value);
            assert_eq!(mi.read(0) & 0x7F, 15);
        }
    }

    #[test]
    fn a_repeated_write_loses_the_carry_at_8_bytes_and_ends_the_mode() {
        let mut mi = Mi::default();
        let mut range = |count: u32, address| {
            mi.write(0, 0x100 | count);
            mi.repeated(address)
        };
        assert_eq!(range(127, 0x100), (0x100..=0x17F, 16));
        assert_eq!(range(15, 0x100), (0x100..=0x10F, 2));
        assert_eq!(range(3, 0x104), (0x104..=0x107, 1));
        // 16 bytes from 4 on would end at 13h, and end at 0Bh
        assert_eq!(range(15, 0x104), (0x104..=0x10B, 2));
        // 8 bytes from 4 on would end at 0Bh, and end before they begin
        assert!(range(7, 0x104).0.is_empty());
        assert!(!mi.repeat);
    }
}
