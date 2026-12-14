//! Cartridges: the formats of their files, and what they have on the parallel bus (PI): ROM, SRAM and FlashRAM.
//! What they have on the joybus (EEPROM and the clock) is `n64-pif`'s. It knows no console and no PI timing.
//!
//! **No game is recognised.** What a game saves to comes from its accesses and the player's choice, and is kept
//! with the save. `docs/hw/cartridges.md` has the design, what each rule rests on, and what is a guess.
//!
//! **Time** is in the RCP's cycles since power-on (62.5 MHz, 16 ns each). A reset does not set it back.
//!
//! **What the console does with it:**
//! 1. [`Rom::from_file`] and [`Cart::new`], then [`Cart::load_battery`] with what was kept.
//! 2. [`setup`] says what is on both buses. [`Cart::power_on`] gets one half of it, and the PIF the other.
//! 3. [`Cart::read`] and [`Cart::write`] for each stretch of data on the PI bus, from 08000000h up.
//!    [`open_bus`] is for where no cartridge and no other device is.
//! 4. [`Cart::battery`] when [`Cart::battery_changes`] is another number than before, and at the end.
#![forbid(unsafe_code)]

mod flash;
mod rom;
mod save;

use std::sync::Arc;

use forge_state::{StateIo, Stateful};

use flash::Flash;
pub use flash::FlashChip;
pub use rom::{Homebrew, Order, Rom, RomError};
pub use save::{Chip, EepromFound, EepromSetup, Parallel, SaveKind, Setup, listed, setup};

/// Where saves are on the bus, and where ROM starts (n64brew, `Memory_map` and `Parallel_Interface`).
const SAVES: u32 = 0x0800_0000;
const ROM: u32 = 0x1000_0000;
/// SRAM of 256 Kbit (n64brew, `ROM_Header`, its homebrew section).
const SRAM: usize = 0x8000;
/// How much of the bus FlashRAM takes: its memory, and the register above it on chips that count words. What
/// is further up is not known, and is no part of it here (a guess).
const FLASH_AREA: u32 = 0x2_0000;
/// Where FlashRAM's register for commands is, in the area for saves (n64brew, `Flash`). It has 4 bytes.
const REGISTER: u64 = 0x1_0000;

/// How often a game did something whose result is ambiguous or a guess, since power-on. **It is for finding out how
/// often that happens, from outside.** It is in no state and in no battery data. Reads and writes are counted
/// when their first bytes are moved ([`Cart::read`] with an offset of 0), so cutting one into pieces does not count it twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Reads of the saves before it was known what is there ([`Parallel::Auto`]): they gave FFh.
    pub unknown_reads: u64,
    /// The same with [`Parallel::Quiet`]: they gave open bus.
    pub quiet_reads: u64,
    /// The same with [`Parallel::Nothing`].
    pub nothing_reads: u64,
    /// Writes with [`Parallel::Nothing`], which did nothing.
    pub nothing_writes: u64,
    /// Times that a write showed SRAM.
    pub found_sram: u64,
    /// Of these, the times that the write's first piece was all 0. It can also be a FlashRAM game that clears the status before any command.
    pub found_sram_by_zero: u64,
    /// Times that a command showed FlashRAM.
    pub found_flash: u64,
    /// Of these, the times that SRAM had been found before.
    pub sram_became_flash: u64,
    /// Reads in the area for saves, outside of the chip.
    pub outside_reads: u64,
    /// Writes there, which did nothing. SRAM with banks would show here.
    pub outside_writes: u64,
    /// The lowest address of these reads and writes, or 0 without any.
    pub outside_lowest: u32,
    /// The highest one.
    pub outside_highest: u32,
    /// Reads past the end of the ROM.
    pub rom_reads_past_end: u64,
    /// Writes to the ROM, which do nothing.
    pub rom_writes: u64,
    /// FlashRAM commands that are none of the eight, also while FlashRAM is the player's choice.
    pub flash_unknown: u64,
    /// Erase or program commands that were ignored: without a setup, or while the chip was busy.
    pub flash_ignored: u64,
    /// Reads of FlashRAM's memory while it was busy.
    pub flash_reads_while_busy: u64,
    /// Pages that were programmed, but not erased before.
    pub flash_not_erased: u64,
}

/// What a game can reach at an address.
enum Place {
    /// The saves, with the offset in their area.
    Saves(u32),
    /// The ROM, with the offset in it.
    Rom(u32),
    /// Nothing of a cartridge.
    Nothing,
}

const fn place(address: u32) -> Place {
    match address {
        SAVES..ROM => Place::Saves(address - SAVES),
        ROM.. => Place::Rom(address - ROM),
        _ => Place::Nothing,
    }
}

/// What the PI reads where nothing answers: the low 16 bits of the last address on the bus, again and again (n64brew,
/// `Parallel_Interface`). The data starts with the high byte, as the address is even.
pub fn open_bus(latched: u32, data: &mut [u8]) {
    let bytes = (latched as u16 & !1).to_be_bytes();
    for (byte, n) in data.iter_mut().zip(0_usize..) {
        *byte = bytes[n & 1];
    }
}

/// A cartridge on the parallel bus.
///
/// Two are equal when their [`Counts`], their battery counter and their ROM are too. To compare what a game can see,
/// compare their saved states.
#[derive(Clone, Debug, PartialEq)]
pub struct Cart {
    rom: Arc<Rom>,
    choice: Option<SaveKind>,
    parallel: Parallel,
    found: Option<Chip>,
    sram: Box<[u8; SRAM]>,
    sram_written: bool,
    flash: Flash,
    /// The bytes written so far where FlashRAM's register would be, while it is not known if it has one.
    command: u32,
    changes: u64,
    counts: Counts,
}

impl Cart {
    /// A cartridge with empty saves, which is off.
    #[must_use]
    pub fn new(rom: Arc<Rom>) -> Self {
        Self {
            rom,
            choice: None,
            parallel: Parallel::Auto,
            found: None,
            sram: vec![0xFF; SRAM].into_boxed_slice().try_into().unwrap(),
            sram_written: false,
            flash: Flash::new(),
            command: 0,
            changes: 0,
            counts: Counts::default(),
        }
    }

    /// The game's data.
    #[must_use]
    pub const fn rom(&self) -> &Arc<Rom> {
        &self.rom
    }

    /// Turns it on at time 0, with what [`setup`] says, and with the FlashRAM chip that it has if it has one. What is kept
    /// when it is off stays.
    pub fn power_on(&mut self, parallel: Parallel, flash: FlashChip) {
        self.parallel = parallel;
        self.flash.power_on(flash);
        self.command = 0;
        self.counts = Counts::default();
    }

    /// Reads from the bus. All of `data` is filled, also where nothing answers.
    ///
    /// **`latched` is the address that the PI put on the bus last, and `offset` is how many bytes were moved since.** Who
    /// calls this changes `latched`, and sets `offset` back to 0, whenever the PI puts an address on the bus: at
    /// the start of each DMA and direct access, and at each page of the PI's settings within a DMA. Nothing is
    /// latched here. A direct access has an offset of 0 and 4 bytes.
    ///
    /// **What was latched once can be moved in any pieces:** the data and the state come out the same, as long as the
    /// pieces are in order and their time is on the same side of [`Cart::next_change`].
    ///
    /// Past the end of the ROM, nothing answers. It is a guess that the ROM is not there again, and that a burst goes on from
    /// one page to the next. A file that ends inside 16 bits has a 0 for the missing byte (a guess).
    pub fn read(&mut self, at: u64, latched: u32, offset: u32, data: &mut [u8]) {
        let latched = latched & !1;
        match place(latched) {
            Place::Rom(start) => self.read_rom(latched, start, offset, data),
            Place::Saves(start) => self.read_saves(at, latched, start, offset, data),
            Place::Nothing => open_bus_from(latched, offset, data),
        }
    }

    fn read_rom(&mut self, latched: u32, start: u32, offset: u32, data: &mut [u8]) {
        let rom = self.rom.data();
        let end = rom.len().next_multiple_of(2);
        let start = (start as usize).saturating_add(offset as usize);
        let here = rom.get(start..).unwrap_or_default();
        let whole = here.len().min(data.len());
        data[..whole].copy_from_slice(&here[..whole]);
        if whole == data.len() {
            return;
        }
        if offset == 0 {
            self.counts.rom_reads_past_end += 1;
        }
        let in_rom = end.saturating_sub(start).min(data.len());
        data[whole..in_rom].fill(0);
        open_bus_from(latched, offset.wrapping_add(in_rom as u32), &mut data[in_rom..]);
    }

    fn read_saves(&mut self, at: u64, latched: u32, start: u32, offset: u32, data: &mut [u8]) {
        let first = offset == 0;
        match self.chip() {
            Some(Chip::Flash) if start < FLASH_AREA => {
                self.flash.read(at, start, offset, data, &mut self.counts);
            }
            Some(Chip::Sram) => {
                let from = (start as usize).saturating_add(offset as usize);
                let here = self.sram.get(from..).unwrap_or_default();
                let count = here.len().min(data.len());
                data[..count].copy_from_slice(&here[..count]);
                // The chip ends here: what is above it is a guess.
                let rest = &mut data[count..];
                if !rest.is_empty() {
                    open_bus_from(latched, offset.wrapping_add(count as u32), rest);
                    if first {
                        self.outside(latched, false);
                    }
                }
            }
            Some(Chip::Flash) => {
                open_bus_from(latched, offset, data);
                if first {
                    self.outside(latched, false);
                }
            }
            None => {
                let count = u64::from(first);
                match self.parallel {
                    Parallel::Auto => {
                        self.counts.unknown_reads += count;
                        data.fill(0xFF);
                        return;
                    }
                    Parallel::Quiet => self.counts.quiet_reads += count,
                    Parallel::Nothing | Parallel::Fixed(_) => self.counts.nothing_reads += count,
                }
                open_bus_from(latched, offset, data);
            }
        }
    }

    /// Writes to the bus, in the same way as [`Cart::read`]. A write to the ROM does nothing (n64brew,
    /// `Parallel_Interface`).
    pub fn write(&mut self, at: u64, latched: u32, offset: u32, data: &[u8]) {
        let latched = latched & !1;
        let start = match place(latched) {
            Place::Saves(start) => start,
            Place::Rom(_) => {
                self.counts.rom_writes += u64::from(offset == 0);
                return;
            }
            Place::Nothing => return,
        };
        // FlashRAM's register can be the first sign of that chip, so what goes there is taken by itself. What comes before and
        // after it is written before and after it, as when the write comes in pieces.
        let from = u64::from(start) + u64::from(offset);
        let cut = |place: u64| place.saturating_sub(from).min(data.len() as u64) as usize;
        let (first, last) = (cut(REGISTER), cut(REGISTER + 4));
        for part in [0..first, first..last, last..data.len()] {
            if !part.is_empty() {
                let next = offset.wrapping_add(part.start as u32);
                self.write_saves(at, latched, start, next, &data[part]);
            }
        }
    }

    /// A write that is all in FlashRAM's register, or all outside of it.
    fn write_saves(&mut self, at: u64, latched: u32, start: u32, offset: u32, data: &[u8]) {
        let from = u64::from(start) + u64::from(offset);
        let first = offset == 0;
        let open = matches!(self.parallel, Parallel::Auto | Parallel::Quiet);
        if open && self.found != Some(Chip::Flash) && (REGISTER..REGISTER + 4).contains(&from) {
            for &byte in data {
                self.command = self.command << 8 | u32::from(byte);
            }
            if from + data.len() as u64 == REGISTER + 4 && flash::is_command(self.command) {
                self.find_flash();
                self.write_flash(at, REGISTER as u32, 0, &self.command.to_be_bytes());
            } else if first && self.found.is_some() {
                self.outside(latched, true);
            }
            return;
        }
        match self.chip() {
            Some(Chip::Flash) if start < FLASH_AREA => self.write_flash(at, start, offset, data),
            Some(Chip::Sram) => self.write_sram(latched, start, offset, data),
            None if open && from < SRAM as u64 => {
                self.found = Some(Chip::Sram);
                self.counts.found_sram += 1;
                self.counts.found_sram_by_zero += u64::from(data.iter().all(|&b| b == 0));
                self.changes += 1;
                self.write_sram(latched, start, offset, data);
            }
            None if !open => self.counts.nothing_writes += u64::from(first),
            None | Some(Chip::Flash) => {
                if first {
                    self.outside(latched, true);
                }
            }
        }
    }

    fn write_flash(&mut self, at: u64, address: u32, offset: u32, data: &[u8]) {
        if self.flash.write(at, address, offset, data, &mut self.counts) {
            self.changes += 1;
        }
    }

    /// Writes beyond the chip do nothing, so that they cannot overwrite a save.
    fn write_sram(&mut self, latched: u32, start: u32, offset: u32, data: &[u8]) {
        let from = (start as usize).saturating_add(offset as usize);
        let here = self.sram.get_mut(from..).unwrap_or_default();
        let count = here.len().min(data.len());
        here[..count].copy_from_slice(&data[..count]);
        if count > 0 {
            self.sram_written = true;
            self.changes += 1;
        }
        if count < data.len() && offset == 0 {
            self.outside(latched, true);
        }
    }

    /// SRAM that was found before keeps its data, but is no longer seen.
    fn find_flash(&mut self) {
        self.counts.sram_became_flash += u64::from(self.found == Some(Chip::Sram));
        self.counts.found_flash += 1;
        self.found = Some(Chip::Flash);
        self.changes += 1;
    }

    fn outside(&mut self, address: u32, write: bool) {
        let counts = &mut self.counts;
        if counts.outside_reads + counts.outside_writes == 0 {
            counts.outside_lowest = address;
        }
        if write {
            counts.outside_writes += 1;
        } else {
            counts.outside_reads += 1;
        }
        counts.outside_lowest = counts.outside_lowest.min(address);
        counts.outside_highest = counts.outside_highest.max(address);
    }

    /// When what a read gives could next change without another access: when FlashRAM is no longer busy, or
    /// `u64::MAX`. It is for passing waits.
    #[must_use]
    pub fn next_change(&self, at: u64) -> u64 {
        if self.chip() == Some(Chip::Flash) { self.flash.next_change(at) } else { u64::MAX }
    }

    /// The chip that answers now, if one does.
    #[must_use]
    pub const fn chip(&self) -> Option<Chip> {
        match self.parallel {
            Parallel::Auto | Parallel::Quiet => self.found,
            Parallel::Nothing => None,
            Parallel::Fixed(chip) => Some(chip),
        }
    }

    /// The chip that was found from what the game did. It is kept with the save.
    #[must_use]
    pub const fn found(&self) -> Option<Chip> {
        self.found
    }

    /// Whether the game wrote to the chip that was found. FlashRAM is written to when something is erased or programmed.
    #[must_use]
    pub fn found_was_written(&self) -> bool {
        match self.found {
            Some(Chip::Sram) => self.sram_written,
            Some(Chip::Flash) => self.flash.written(),
            None => false,
        }
    }

    /// What the player chose, if anything. It wins over everything else.
    #[must_use]
    pub const fn choice(&self) -> Option<SaveKind> {
        self.choice
    }

    /// Sets the player's choice. It is kept with the save, and [`setup`] uses it the next time that the console is turned on.
    /// No memory is lost: each chip keeps its own.
    pub fn set_choice(&mut self, choice: Option<SaveKind>) {
        self.changes += u64::from(choice != self.choice);
        self.choice = choice;
    }

    /// How often something ambiguous or a guess happened since power-on.
    #[must_use]
    pub const fn counts(&self) -> &Counts {
        &self.counts
    }

    /// **Everything that is kept when the console is off:** the player's choice, the chip that was found, and the memory of
    /// each chip that was ever written to, also of one that is no longer in use.
    #[must_use]
    pub fn battery(&self) -> Vec<u8> {
        let mut kept = Kept {
            choice: self.choice,
            found: self.found,
            sram_written: self.sram_written,
            sram: if self.sram_written { self.sram.to_vec() } else { Vec::new() },
            flash_written: self.flash.written(),
            flash: if self.flash.written() { self.flash.memory().to_vec() } else { Vec::new() },
        };
        let mut io = StateIo::save();
        kept.section(&mut io);
        io.into_bytes()
    }

    /// Takes what [`Cart::battery`] gave, also from older builds. Memory that is shorter than the chip is filled up as an
    /// empty one is (FFh). Call it before [`setup`].
    ///
    /// # Errors
    /// It is damaged, from a newer build, or has more than a chip holds. **Then nothing changed. Keep that
    /// file, and do not write over it.**
    pub fn load_battery(&mut self, data: &[u8]) -> Result<(), String> {
        let tags = forge_state::check(data)?;
        if tags != [*Kept::TAG] {
            return Err("this is not a cartridge's save".into());
        }
        let mut io = StateIo::load(data.to_vec());
        let mut kept = Kept::default();
        kept.section(&mut io);
        if let Some(why) = io.failed() {
            return Err(format!("the save cannot be read: {why}"));
        }
        if kept.sram.len() > SRAM || kept.flash.len() > flash::SIZE {
            return Err("the save has more than the cartridge holds".into());
        }
        self.choice = kept.choice;
        self.found = kept.found;
        self.sram.fill(0xFF);
        self.sram[..kept.sram.len()].copy_from_slice(&kept.sram);
        self.sram_written = kept.sram_written;
        self.flash.restore(&kept.flash, kept.flash_written);
        self.changes += 1;
        Ok(())
    }

    /// A number that is another one when [`Cart::battery`] could be. Loading a state also changes it.
    #[must_use]
    pub const fn battery_changes(&self) -> u64 {
        self.changes
    }
}

/// [`open_bus`] from this many bytes after the address on.
fn open_bus_from(latched: u32, offset: u32, data: &mut [u8]) {
    if offset & 1 == 0 {
        open_bus(latched, data);
    } else if let Some((first, rest)) = data.split_first_mut() {
        *first = latched as u8 & !1;
        open_bus(latched, rest);
    }
}

/// What is in the battery data.
#[derive(Debug, Default)]
struct Kept {
    choice: Option<SaveKind>,
    found: Option<Chip>,
    sram_written: bool,
    sram: Vec<u8>,
    flash_written: bool,
    flash: Vec<u8>,
}

impl Kept {
    const TAG: &[u8; 4] = b"CSAV";

    fn section(&mut self, io: &mut StateIo) {
        io.section(*Self::TAG, 1, |io, _| {
            io.io(&mut self.choice);
            io.io(&mut self.found);
            io.io(&mut self.sram_written);
            io.blob(&mut self.sram);
            io.io(&mut self.flash_written);
            io.blob(&mut self.flash);
        });
    }
}

impl Stateful for Cart {
    /// All that a game can see or change. The ROM, the player's choice, the counts and the battery's counter are not in it.
    /// **A state has the saves in it, so the app first keeps a copy of [`Cart::battery`].**
    fn state(&mut self, io: &mut StateIo) {
        let Self {
            rom: _,
            choice: _,
            parallel,
            found,
            sram,
            sram_written,
            flash,
            command,
            changes,
            counts: _,
        } = self;
        io.section(*b"CART", 1, |io, _| {
            io.io(parallel);
            io.io(found);
            io.io(sram);
            io.io(sram_written);
            io.io(flash);
            io.io(command);
        });
        if io.loading() {
            *changes += 1;
        }
    }
}
