//! The registers of CP0: what they hold, which bits a program can write, and what Status means (5.4, 6.3).

use crate::space::Mode;
use crate::timing;

/// Status: the exception level, the error level and the other bits that something here uses (6.3.5).
pub mod status {
    /// Interrupts are enabled.
    pub const IE: u32 = 1;
    /// The exception level.
    pub const EXL: u32 = 1 << 1;
    /// The error level.
    pub const ERL: u32 = 1 << 2;
    /// 64-bit addresses in User mode.
    pub const UX: u32 = 1 << 5;
    /// 64-bit addresses in Supervisor mode.
    pub const SX: u32 = 1 << 6;
    /// 64-bit addresses in Kernel mode.
    pub const KX: u32 = 1 << 7;
    /// CP0's condition, which only software writes.
    pub const CH: u32 = 1 << 18;
    /// A soft reset or an NMI has occurred.
    pub const SR: u32 = 1 << 20;
    /// The TLB has shut down.
    pub const TS: u32 = 1 << 21;
    /// The vectors are at their addresses for starting up.
    pub const BEV: u32 = 1 << 22;
    /// Instruction trace.
    pub const ITS: u32 = 1 << 24;
    /// The order of bytes is reversed in User mode.
    pub const RE: u32 = 1 << 25;
    /// There are 32 floating point registers of 64 bits.
    pub const FR: u32 = 1 << 26;
    /// Low power.
    pub const RP: u32 = 1 << 27;
    /// What a program can write: all but TS, which is read-only, and the two bits that are 0 (figures 6-5 and 6-6).
    pub const WRITABLE: u32 = !(1 << 19 | TS | 1 << 23);
}

/// The numbers of CP0's registers (table 1-2).
#[allow(missing_docs)]
pub mod register {
    pub const INDEX: usize = 0;
    pub const RANDOM: usize = 1;
    pub const ENTRY_LO0: usize = 2;
    pub const ENTRY_LO1: usize = 3;
    pub const CONTEXT: usize = 4;
    pub const PAGE_MASK: usize = 5;
    pub const WIRED: usize = 6;
    pub const BAD_VADDR: usize = 8;
    pub const COUNT: usize = 9;
    pub const ENTRY_HI: usize = 10;
    pub const COMPARE: usize = 11;
    pub const STATUS: usize = 12;
    pub const CAUSE: usize = 13;
    pub const EPC: usize = 14;
    pub const PRID: usize = 15;
    pub const CONFIG: usize = 16;
    pub const LL_ADDR: usize = 17;
    pub const WATCH_LO: usize = 18;
    pub const WATCH_HI: usize = 19;
    pub const XCONTEXT: usize = 20;
    pub const PARITY_ERROR: usize = 26;
    pub const CACHE_ERROR: usize = 27;
    pub const TAG_LO: usize = 28;
    pub const TAG_HI: usize = 29;
    pub const ERROR_EPC: usize = 30;
}

/// PRId: the processor is a VR4300 (5.4.5), implementation 0Bh and revision 10h. **The revision was measured on one console, the owner's**
/// (US, NTSC: n64-bench/console/m1-2026-12-01.txt, read by our program `tools/console/m1.c`); other consoles may have others.
pub const PRID: u32 = 0x0B10;

/// The bits of Config that never change: EC, which says that PClock is 1.5 times MasterClock (as they are in this
/// console), and those that are fixed (figure 5-16).
const CONFIG_FIXED: u32 = 0x7006_6460;
/// The bits of Config that a program can write: EP, BE, CU and K0. **BE (the order of bytes of memory) and EP (how
/// fast the processor sends data) are kept and do nothing else here.** The manual allows no change of them once the program
/// has stored anything, and does not say how the rest of this console would answer.
const CONFIG_WRITABLE: u32 = 0x0F00_800F;
/// BE, which a cold reset sets.
const CONFIG_BE: u32 = 1 << 15;

/// The bits of Cause that a program can write: IP1 and IP0 (6.3.6).
const CAUSE_SOFTWARE: u32 = 0x300;
/// IP7, the timer's interrupt.
const CAUSE_TIMER: u32 = 1 << 15;
/// An exception was in a branch delay slot.
pub const CAUSE_BD: u32 = 1 << 31;

/// How many cycles Count takes to come back to the same value (6.3.3).
const ROUND: u64 = 1 << 33;

/// A value that MTC0 or DMTC0 wrote, and that is not in its register yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waiting {
    /// Before which instruction it will be there, as they are counted. 0 if there is none.
    pub due: u64,
    /// The value.
    pub value: u64,
    /// The register.
    pub register: u8,
}

/// CP0's registers. Those that are made from others when they are read are not here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cop0 {
    /// Status.
    pub status: u32,
    /// Cause, without IP6 to IP2.
    pub cause: u32,
    /// IP6 to IP2 as they are in Cause, as the bus last had them.
    pub pins: u32,
    /// Config's bits that can be written.
    pub config: u32,
    /// EntryHi.
    pub entry_hi: u64,
    /// EntryLo0 and EntryLo1.
    pub entry_lo: [u32; 2],
    /// PageMask.
    pub page_mask: u32,
    /// Index.
    pub index: u32,
    /// Wired.
    pub wired: u32,
    /// Bit 5 of Random, which can be written and does nothing (5.4.2).
    pub random_bit: u32,
    /// How many instructions had ended when Random was last 31.
    pub random_from: u64,
    /// Context.
    pub context: u64,
    /// XContext.
    pub xcontext: u64,
    /// BadVAddr.
    pub bad_vaddr: u64,
    /// What is added to half the number of cycles to get Count.
    pub count_base: u32,
    /// Compare.
    pub compare: u32,
    /// The next cycle at which Count is the same as Compare.
    pub timer_at: u64,
    /// EPC.
    pub epc: u64,
    /// ErrorEPC.
    pub error_epc: u64,
    /// LLAddr.
    pub ll_addr: u32,
    /// WatchLo.
    pub watch_lo: u32,
    /// WatchHi.
    pub watch_hi: u32,
    /// PErr.
    pub parity_error: u32,
    /// TagLo.
    pub tag_lo: u32,
    /// What MTC0 and DMTC0 wrote last. Two can wait at the same time.
    pub waiting: [Waiting; 2],
}

impl Cop0 {
    /// Which mode the processor is in (5.2.1 to 5.2.4). **KSU = 3 is not defined, and User mode is a guess.**
    #[must_use]
    pub const fn mode(&self) -> Mode {
        match (self.status & (status::EXL | status::ERL), self.status >> 3 & 3) {
            (0, 0) => Mode::Kernel,
            (0, 1) => Mode::Supervisor,
            (0, _) => Mode::User,
            _ => Mode::Kernel,
        }
    }

    /// Whether addresses have 64 bits in a mode (6.3.5).
    #[must_use]
    pub const fn has_wide_addresses(&self, mode: Mode) -> bool {
        let bit = match mode {
            Mode::Kernel => status::KX,
            Mode::Supervisor => status::SX,
            Mode::User => status::UX,
        };
        self.status & bit != 0
    }

    /// Whether kseg0 is cached (K0 in Config, 5.4.6).
    #[must_use]
    pub const fn is_kseg0_cached(&self) -> bool {
        self.config & 7 != 2
    }

    /// The address space that EntryHi names.
    #[must_use]
    pub const fn asid(&self) -> u8 {
        self.entry_hi as u8
    }

    /// Count, which goes up with every second cycle (6.3.3). **That these are the even ones, also after Count was written, is a guess.**
    #[must_use]
    pub const fn count(&self, now: u64) -> u32 {
        ((now >> 1) as u32).wrapping_add(self.count_base)
    }

    /// Random: it goes down with each instruction, from 31 to Wired, and starts again (5.4.2). Only the low 5 bits of
    /// Wired count (5.4.4).
    #[must_use]
    pub const fn random(&self, instructions: u64) -> u32 {
        let values = 32 - (self.wired & 31) as u64;
        31 - (instructions.wrapping_sub(self.random_from) % values) as u32
    }

    /// Finds when Count and Compare are next the same, as one of them has changed. **When they are the same at once, that counts:** 6.3.4
    /// says that IP7 is set "when" they are equal. That it also does so right after a write is a guess.
    fn find_timer(&mut self, now: u64) {
        let ahead = self.compare.wrapping_sub(self.count(now));
        self.timer_at = if ahead == 0 { now } else { ((now >> 1) + ahead as u64) << 1 };
    }

    /// Sets the timer's interrupt if Count and Compare have been the same since the last time (6.3.4).
    #[inline]
    pub fn tick(&mut self, now: u64) {
        if now >= self.timer_at {
            self.cause |= CAUSE_TIMER;
            // The next time from the start of the count that matched, and not from a write in the middle of it.
            let matched = self.timer_at & !1;
            self.timer_at = matched + ((now - matched) / ROUND + 1) * ROUND;
        }
    }

    /// Whether an interrupt is pending and nothing keeps it away (6.3.5).
    #[inline]
    #[must_use]
    pub const fn has_interrupt(&self) -> bool {
        self.status & (status::IE | status::EXL | status::ERL) == status::IE
            && (self.cause | self.pins) & self.status & 0xFF00 != 0
    }

    /// The doubleword that stores (`store`) or loads have to raise a Watch exception for, if there is one. It is
    /// never raised with EXL set (6.4.17).
    #[inline]
    #[must_use]
    pub const fn watches(&self, physical: u32, store: bool) -> bool {
        let wanted = if store { 1 } else { 2 };
        self.watch_lo & wanted != 0
            && self.status & status::EXL == 0
            && (self.watch_lo ^ physical) & !7 == 0
    }

    /// What DMFC0 reads. MFC0 takes its low 32 bits, with their sign.
    ///
    /// DMFC0 of a 32-bit register is undefined, and **that its sign is extended is a guess.** So is
    /// that registers that do not exist read as 0.
    #[must_use]
    pub const fn read(&self, number: usize, now: u64, instructions: u64) -> u64 {
        let word = match number {
            register::INDEX => self.index,
            register::RANDOM => self.random(instructions) | self.random_bit,
            register::ENTRY_LO0 => self.entry_lo[0],
            register::ENTRY_LO1 => self.entry_lo[1],
            register::CONTEXT => return self.context,
            register::PAGE_MASK => self.page_mask,
            register::WIRED => self.wired,
            register::BAD_VADDR => return self.bad_vaddr,
            register::COUNT => self.count(now),
            register::ENTRY_HI => return self.entry_hi,
            register::COMPARE => self.compare,
            register::STATUS => self.status,
            register::CAUSE => self.cause | self.pins,
            register::EPC => return self.epc,
            register::PRID => PRID,
            register::CONFIG => self.config | CONFIG_FIXED,
            register::LL_ADDR => self.ll_addr,
            register::WATCH_LO => self.watch_lo,
            register::WATCH_HI => self.watch_hi,
            register::XCONTEXT => return self.xcontext,
            register::PARITY_ERROR => self.parity_error,
            register::TAG_LO => self.tag_lo,
            register::ERROR_EPC => return self.error_epc,
            _ => 0,
        };
        word as i32 as u64
    }

    /// Writes a register, with the bits that a program can write. `value` has 64 bits: MTC0 gives the sign of its
    /// low 32. **That this is what MTC0 writes to a 64-bit register is a guess.**
    pub fn write(&mut self, number: usize, value: u64, now: u64, instructions: u64) {
        let word = value as u32;
        match number {
            register::INDEX => self.index = word & 0x8000_003F,
            register::RANDOM => self.random_bit = word & 0x20,
            register::ENTRY_LO0 => self.entry_lo[0] = word & 0x03FF_FFFF,
            register::ENTRY_LO1 => self.entry_lo[1] = word & 0x03FF_FFFF,
            // The other bits are the hardware's (6.3.1).
            register::CONTEXT => self.context = value & !0x7F_FFFF | self.context & 0x7F_FFF0,
            register::PAGE_MASK => self.page_mask = word & 0x01FF_E000,
            register::WIRED => {
                self.wired = word & 0x3F;
                // Random goes back to 31 (5.4.4).
                self.random_from = instructions;
            }
            register::COUNT => {
                self.count_base = word.wrapping_sub((now >> 1) as u32);
                self.find_timer(now);
            }
            register::ENTRY_HI => self.entry_hi = value & 0xC000_00FF_FFFF_E0FF,
            register::COMPARE => {
                self.compare = word;
                // This also ends the interrupt. 6.4.18 and 14.4 say that clearing IP7 in Cause does too, but 6.3.6
                // says that only IP1 and IP0 can be written.
                self.cause &= !CAUSE_TIMER;
                self.find_timer(now);
            }
            register::STATUS => {
                self.status = word & status::WRITABLE | self.status & !status::WRITABLE;
            }
            register::CAUSE => {
                self.cause = word & CAUSE_SOFTWARE | self.cause & !CAUSE_SOFTWARE;
            }
            register::EPC => self.epc = value,
            register::CONFIG => self.config = word & CONFIG_WRITABLE,
            register::LL_ADDR => self.ll_addr = word,
            register::WATCH_LO => self.watch_lo = word & !4,
            register::WATCH_HI => self.watch_hi = word & 0xF,
            register::XCONTEXT => {
                self.xcontext = value & !0x1_FFFF_FFFF | self.xcontext & 0x1_FFFF_FFF0;
            }
            register::PARITY_ERROR => self.parity_error = word & 0xFF,
            register::TAG_LO => self.tag_lo = word & 0x0FFF_FFC0,
            register::ERROR_EPC => self.error_epc = value,
            // BadVAddr, PRId and CacheErr are read-only. TagHi has no bits.
            _ => {}
        }
    }

    /// Keeps what MTC0 or DMTC0 wrote until it is there ([`timing::CP0_WRITE`]). `instructions` is this instruction's own number.
    pub const fn write_later(&mut self, number: usize, value: u64, instructions: u64) {
        let due = instructions + 1 + timing::CP0_WRITE;
        // The one before it is in the other place, and is due before this place is needed again.
        self.waiting[(instructions & 1) as usize] = Waiting { due, value, register: number as u8 };
    }

    /// Whether something waits.
    #[inline]
    #[must_use]
    pub const fn is_waiting(&self) -> bool {
        self.waiting[0].due | self.waiting[1].due != 0
    }

    /// Keeps the address that could not be translated, as all TLB exceptions do (6.4.8).
    pub const fn keep_page(&mut self, address: u64) {
        self.context = self.context & !0x7F_FFFF | (address >> 13 & 0x7_FFFF) << 4;
        self.xcontext = self.xcontext & !0x1_FFFF_FFFF
            | (address >> 62) << 31
            | (address >> 13 & 0x7FF_FFFF) << 4;
        self.entry_hi = address & 0xC000_00FF_FFFF_E000 | self.entry_hi & 0xFF;
    }

    /// What a cold reset sets. Everything else is undefined, and stays as it is here (6.4.4).
    pub const fn cold_reset(&mut self, instructions: u64) {
        self.status &= !(status::TS | status::SR | status::RP);
        self.status |= status::ERL | status::BEV;
        self.config = self.config & !0x0F00_0000 | CONFIG_BE;
        self.wired = 0;
        self.random_from = instructions;
    }

    /// What a soft reset sets, and an NMI too, but for RP (6.4.5 and 6.4.6).
    pub const fn soft_reset(&mut self) {
        self.status &= !status::TS;
        self.status |= status::ERL | status::SR | status::BEV;
    }
}
