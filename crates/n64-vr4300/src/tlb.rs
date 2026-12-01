//! The TLB, with its 32 entries, and the micro-TLB for instructions (5.1, 5.3, 5.4.9 to 5.4.11, 1.5.1).

use crate::space::KSEG0;

/// The bits of an address that are compared when addresses have 64 bits: the region and the rest of VPN2 (5.4.9).
const COMPARED_WIDE: u64 = 0xC000_00FF_FFFF_E000;
/// The same when they have 32 bits.
const COMPARED: u64 = 0xFFFF_E000;

/// One entry, which maps two pages next to each other (figure 5-9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// PageMask: the bits of the address that are not compared.
    pub mask: u32,
    /// EntryHi, without the bits in the mask.
    pub high: u64,
    /// EntryLo0 and EntryLo1, without their G.
    pub low: [u32; 2],
    /// Whether it is for all address spaces.
    pub global: bool,
}

/// A page that was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// The physical address of the byte that was looked for.
    pub physical: u32,
    /// Whether the caches are used for it (table 5-6).
    pub cached: bool,
    /// V: whether it can be used.
    pub valid: bool,
    /// D: whether it can be written to.
    pub dirty: bool,
}

/// What was found in the TLB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// No entry.
    Nothing,
    /// One entry, by its number.
    One(usize),
    /// More than one: the TLB shuts down (5.1).
    Several,
}

/// An entry of the micro-TLB. It is for 4 KB, whatever the page's size is (1.5.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Micro {
    /// The address's bits from 12 on, and 1 more. 0 if there is none.
    pub page: u64,
    /// The physical address of these 4 KB.
    pub physical: u32,
    /// Whether the cache is used for them.
    pub cached: bool,
}

/// The TLB and the micro-TLB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tlb {
    /// The entries.
    pub entries: [Entry; 32],
    /// The micro-TLB. The one that was used last comes first.
    pub micro: [Micro; 2],
}

impl Default for Tlb {
    /// What the TLB has when the console is turned on is undefined (5.4.3). **Here, each entry is for an address of its own in kseg0.**
    /// These are never looked for, so no address finds one, or more than one.
    fn default() -> Self {
        let mut entries = [Entry::default(); 32];
        for (number, entry) in entries.iter_mut().enumerate() {
            entry.high = (KSEG0 | (number as u64) << 13) & 0xC000_00FF_FFFF_E000;
        }
        Self { entries, micro: [Micro::default(); 2] }
    }
}

impl Entry {
    /// Whether it is for this address in this address space.
    const fn matches(&self, address: u64, asid: u8, wide: bool) -> bool {
        let compared = if wide { COMPARED_WIDE } else { COMPARED };
        (address ^ self.high) & compared & !(self.mask as u64) == 0
            && (self.global || self.high as u8 == asid)
    }

    /// The page that an address is in. **With a mask that is not in table 5-7, what it gives is undefined.** So is it when the frame's
    /// number has bits inside of the page: these are left out here, which is a guess.
    const fn page(&self, address: u64) -> Page {
        let offset = (self.mask | 0x1FFF) >> 1;
        let odd = address as u32 & (offset + 1) != 0;
        let low = self.low[odd as usize];
        let frame = low << 6 & 0xFFFF_F000;
        Page {
            physical: frame & !offset | address as u32 & offset,
            cached: low >> 3 & 7 != 2,
            valid: low & 2 != 0,
            dirty: low & 4 != 0,
        }
    }
}

impl Tlb {
    /// Looks for an address in an address space. An entry counts whether it is valid or not (5.4.9).
    #[must_use]
    pub fn find(&self, address: u64, asid: u8, wide: bool) -> Found {
        let mut matching = 0u32;
        for (number, entry) in self.entries.iter().enumerate() {
            matching |= u32::from(entry.matches(address, asid, wide)) << number;
        }
        match matching.count_ones() {
            0 => Found::Nothing,
            1 => Found::One(matching.trailing_zeros() as usize),
            _ => Found::Several,
        }
    }

    /// The page that an address is in, by the number of its entry.
    #[must_use]
    pub const fn page(&self, number: usize, address: u64) -> Page {
        self.entries[number & 31].page(address)
    }

    /// Writes an entry (TLBWI and TLBWR, 16.6). G is only set when both EntryLo have it.
    ///
    /// **That this empties the micro-TLB is a guess:** 1.5.1 says that each of its entries is part of one of the TLB's, and no
    /// program can change it.
    pub fn write(&mut self, number: usize, mask: u32, high: u64, low: [u32; 2]) {
        self.entries[number & 31] = Entry {
            mask,
            high: high & !(mask as u64),
            low: [low[0] & !1, low[1] & !1],
            global: low[0] & low[1] & 1 != 0,
        };
        self.forget();
    }

    /// Empties the micro-TLB.
    pub fn forget(&mut self) {
        self.micro = [Micro::default(); 2];
    }

    /// Looks for an address in the micro-TLB. It becomes the one that was used last.
    pub fn find_micro(&mut self, address: u64) -> Option<(u32, bool)> {
        let page = (address >> 12) + 1;
        if self.micro[1].page == page {
            self.micro.swap(0, 1);
        }
        let Micro { page: found, physical, cached } = self.micro[0];
        (found == page).then_some((physical | address as u32 & 0xFFF, cached))
    }

    /// Puts an address in the micro-TLB, in place of the one that was not used for longer.
    pub fn fill_micro(&mut self, address: u64, physical: u32, cached: bool) {
        self.micro[1] = self.micro[0];
        self.micro[0] = Micro { page: (address >> 12) + 1, physical: physical & !0xFFF, cached };
    }
}
