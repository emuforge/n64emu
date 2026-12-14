//! FlashRAM: its commands, its modes, and how long it is busy.
//!
//! **It rests on n64brew's Flash page,** which tells what its authors saw two chips do. That page also has names and IDs of
//! other chips, whose origin it does not say: they are not used. `docs/hw/cartridges.md` lists what is a guess.

use forge_state::{state_enum, state_struct};

use crate::{Counts, open_bus_from};

/// How many bytes it has.
pub const SIZE: usize = 0x2_0000;
const PAGE: usize = 128;
const SECTOR: usize = 128 * PAGE;
/// A burst goes back to the start of its 256 pages at their end.
const BURST: usize = 256 * PAGE;

const READY: u8 = 0x80;
const ERASED: u8 = 0x08;
const PROGRAMMED: u8 = 0x04;
const ERASING: u8 = 0x02;
const PROGRAMMING: u8 = 0x01;

/// Which chip it is. Both were measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlashChip {
    /// MX29L1100, whose addresses count 16-bit words. **That this one is the default is a guess:** the page calls chips with such
    /// addresses the older ones, and a game cannot know a chip that came after it. A game chooses how it
    /// counts by the chip's ID.
    ///
    /// The page says that it can need two writes to change to the status or the ID, and that the first read of the status has 16 bits
    /// of the mode before. When is not clear, so neither happens here: one write is always enough.
    #[default]
    Mx29L1100,
    /// MN63F8MPN, whose addresses count bytes.
    Mn63F8Mpn,
}
state_enum!(FlashChip { Mx29L1100, Mn63F8Mpn });

impl FlashChip {
    /// The type, the manufacturer and the device.
    const fn id(self) -> [u8; 8] {
        match self {
            Self::Mx29L1100 => [0x11, 0x11, 0x80, 0x01, 0x00, 0xC2, 0x00, 0x1E],
            Self::Mn63F8Mpn => [0x11, 0x11, 0x80, 0x01, 0x00, 0x32, 0x00, 0xF1],
        }
    }

    /// How many cycles it takes to program a page. The page gives "about 3.5 ms", and "less than about 300 us".
    #[must_use]
    pub const fn program_cycles(self) -> u64 {
        match self {
            Self::Mx29L1100 => 218_750,
            Self::Mn63F8Mpn => 18_750,
        }
    }

    /// How many cycles it takes to erase. The page gives "about 85 ms" for both, and "less than about" 280 and 300 ms.
    #[must_use]
    pub const fn erase_cycles(self, whole_chip: bool) -> u64 {
        match (self, whole_chip) {
            (Self::Mx29L1100, _) => 5_312_500,
            (Self::Mn63F8Mpn, false) => 17_500_000,
            (Self::Mn63F8Mpn, true) => 18_750_000,
        }
    }

    /// What its success bits are before anything was done, and after the status is cleared.
    const fn cleared(self) -> u8 {
        match self {
            Self::Mx29L1100 => ERASED | PROGRAMMED,
            Self::Mn63F8Mpn => 0,
        }
    }
}

/// What a read gives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Array,
    Status,
    Id,
    Buffer,
}
state_enum!(Mode { Array, Status, Id, Buffer });

/// What an erase command would erase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Erase {
    #[default]
    Nothing,
    Sector,
    Chip,
}
state_enum!(Erase { Nothing, Sector, Chip });

/// Whether this is a command as games write it: one of the eight, with nothing where it has no page. This is what shows
/// that a cartridge has FlashRAM.
pub fn is_command(word: u32) -> bool {
    match word >> 24 {
        0x4B | 0xA5 => word & 0x00FF_FC00 == 0,
        0x3C | 0x78 | 0xB4 | 0xD2 | 0xE1 | 0xF0 => word & 0x00FF_FFFF == 0,
        _ => false,
    }
}

/// The chip, with its memory. Addresses are those of the chip, from 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Flash {
    chip: FlashChip,
    /// Its memory, in the order of the bytes that a game reads. That is the same for every chip.
    memory: Box<[u8; SIZE]>,
    /// A game erased or programmed something.
    written: bool,
    buffer: [u8; PAGE],
    mode: Mode,
    erase: Erase,
    sector: u8,
    /// The success bits, once what is under way is done.
    success: u8,
    /// What is under way until then, as its bit in the status.
    doing: u8,
    busy_until: u64,
    /// Reads give open bus until the next command.
    lost: bool,
    /// The bytes of a command that were written so far.
    command: u32,
}
state_struct!(Flash {
    chip,
    memory,
    written,
    buffer,
    mode,
    erase,
    sector,
    success,
    doing,
    busy_until,
    lost,
    command
});

impl Flash {
    pub fn new() -> Self {
        let chip = FlashChip::default();
        Self {
            chip,
            memory: vec![0xFF; SIZE].into_boxed_slice().try_into().unwrap(),
            written: false,
            buffer: [0xFF; PAGE],
            mode: Mode::Array,
            erase: Erase::Nothing,
            sector: 0,
            success: chip.cleared(),
            doing: 0,
            busy_until: 0,
            lost: false,
            command: 0,
        }
    }

    /// Turns it on, as this chip. Its memory stays.
    pub fn power_on(&mut self, chip: FlashChip) {
        self.chip = chip;
        self.buffer = [0xFF; PAGE];
        self.mode = Mode::Array;
        self.erase = Erase::Nothing;
        self.sector = 0;
        self.success = chip.cleared();
        self.doing = 0;
        self.busy_until = 0;
        self.lost = false;
        self.command = 0;
    }

    pub fn memory(&self) -> &[u8] {
        &self.memory[..]
    }

    pub fn written(&self) -> bool {
        self.written
    }

    /// Puts in what was kept. It is at most as long as the memory.
    pub fn restore(&mut self, kept: &[u8], written: bool) {
        self.memory.fill(0xFF);
        self.memory[..kept.len()].copy_from_slice(kept);
        self.written = written;
    }

    /// When it is no longer busy, if it is.
    pub fn next_change(&self, at: u64) -> u64 {
        if at < self.busy_until { self.busy_until } else { u64::MAX }
    }

    fn status(&self, at: u64) -> u8 {
        if at < self.busy_until { self.doing | self.success } else { READY | self.success }
    }

    /// Where in the memory, or the buffer, a burst starts.
    fn start(&self, address: u32) -> usize {
        match self.chip {
            FlashChip::Mx29L1100 => (address as usize & 0xFFFE) << 1,
            FlashChip::Mn63F8Mpn => address as usize & 0x1_FFFE,
        }
    }

    /// Reads, from this many bytes after the address on. The result is the same however a burst is cut.
    pub fn read(
        &mut self,
        at: u64,
        address: u32,
        offset: u32,
        data: &mut [u8],
        counts: &mut Counts,
    ) {
        let high = address & 0x1_0000 != 0;
        self.lost |= match self.mode {
            Mode::Status => high,
            Mode::Id => high && self.chip == FlashChip::Mn63F8Mpn,
            Mode::Array | Mode::Buffer => false,
        };
        if self.lost {
            open_bus_from(address, offset, data);
            return;
        }
        if offset == 0 && self.mode == Mode::Array && at < self.busy_until {
            counts.flash_reads_while_busy += 1;
        }
        let (start, status, id) = (self.start(address), self.status(at), self.chip.id());
        for (byte, n) in data.iter_mut().zip(0_usize..) {
            let n = (offset as usize).wrapping_add(n);
            *byte = match self.mode {
                Mode::Array => {
                    self.memory[start & !(BURST - 1) | start.wrapping_add(n) & (BURST - 1)]
                }
                // An address above the buffer is in the buffer again: a guess.
                Mode::Buffer => self.buffer[start.wrapping_add(n) & (PAGE - 1)],
                // 16 bits with the status in the low half, again and again.
                Mode::Status => status * (n & 1) as u8,
                Mode::Id => match self.chip {
                    FlashChip::Mx29L1100 => id[n & 7],
                    // After the 8 bytes, the last 16 bits come again and again.
                    FlashChip::Mn63F8Mpn => id[if n < 8 { n } else { 6 + (n & 1) }],
                },
            };
        }
    }

    /// Writes, in the same way. It says whether the memory changed.
    pub fn write(
        &mut self,
        at: u64,
        address: u32,
        offset: u32,
        data: &[u8],
        counts: &mut Counts,
    ) -> bool {
        let mut changed = false;
        for (&byte, n) in data.iter().zip(0_u32..) {
            let n = offset.wrapping_add(n);
            let here = address.wrapping_add(n);
            if here & 0x1_0000 != 0 {
                // The register has 32 bits. The last byte of them starts the command.
                self.command = self.command << 8 | u32::from(byte);
                if here & 3 == 3 {
                    changed |= self.start_command(at, self.command, counts);
                }
                continue;
            }
            match self.mode {
                Mode::Buffer => {
                    let cell = self.start(address).wrapping_add(n as usize) & (PAGE - 1);
                    match self.chip {
                        FlashChip::Mx29L1100 => self.buffer[cell] = byte,
                        // It only clears bits.
                        FlashChip::Mn63F8Mpn => self.buffer[cell] &= byte,
                    }
                }
                // A write clears what the last erase or program left. While one is under way, it does nothing (a guess).
                Mode::Status if at >= self.busy_until => {
                    let clears = match self.chip {
                        // Only a 0 at address 0. The low byte of its 16 bits is the one that is looked at.
                        FlashChip::Mx29L1100 => here & 0xFFFF == 1 && byte == 0,
                        FlashChip::Mn63F8Mpn => true,
                    };
                    if clears {
                        self.success = self.chip.cleared();
                    }
                }
                // A write does nothing (a guess).
                Mode::Status | Mode::Array | Mode::Id => {}
            }
        }
        changed
    }

    /// Runs a command, and says whether the memory changed. **It changes at the start** of an erase or a program
    /// (a guess: the page does not say what a read gives meanwhile). Both always succeed.
    fn start_command(&mut self, at: u64, word: u32, counts: &mut Counts) -> bool {
        let busy = at < self.busy_until;
        let setup = core::mem::take(&mut self.erase);
        let mode = match word >> 24 {
            0x3C => {
                self.erase = Erase::Chip;
                self.mode
            }
            0x4B => {
                self.erase = Erase::Sector;
                self.sector = (word >> 7 & 7) as u8;
                self.mode
            }
            0x78 if busy || setup == Erase::Nothing => {
                // Without a setup, it is ignored. While the chip is busy, that is a guess.
                counts.flash_ignored += 1;
                return false;
            }
            0x78 => {
                let whole = setup == Erase::Chip;
                let start = usize::from(self.sector & 7) * SECTOR;
                let cells = if whole { 0..SIZE } else { start..start + SECTOR };
                self.memory[cells].fill(0xFF);
                return self.begin(at, self.chip.erase_cycles(whole), ERASING, ERASED);
            }
            0xA5 if busy => {
                // A guess.
                counts.flash_ignored += 1;
                return false;
            }
            0xA5 => {
                let start = (word & 0x3FF) as usize * PAGE;
                let cells = &mut self.memory[start..start + PAGE];
                if cells.iter().any(|&c| c != 0xFF) {
                    counts.flash_not_erased += 1;
                }
                // Programming clears bits. What happens to a page that was not erased is not known, and this is a guess.
                for (cell, new) in cells.iter_mut().zip(self.buffer) {
                    *cell &= new;
                }
                self.buffer = [0xFF; PAGE];
                return self.begin(at, self.chip.program_cycles(), PROGRAMMING, PROGRAMMED);
            }
            0xB4 => Mode::Buffer,
            0xD2 => Mode::Status,
            0xE1 => Mode::Id,
            0xF0 => Mode::Array,
            _ => {
                counts.flash_unknown += 1;
                // It is not a command, so it changes nothing.
                self.erase = setup;
                return false;
            }
        };
        self.mode = mode;
        self.lost = false;
        false
    }

    fn begin(&mut self, at: u64, cycles: u64, doing: u8, success: u8) -> bool {
        self.written = true;
        self.mode = Mode::Status;
        self.lost = false;
        self.doing = doing;
        self.success |= success;
        self.busy_until = at.saturating_add(cycles);
        true
    }
}
