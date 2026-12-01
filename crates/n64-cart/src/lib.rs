//! Cartridges: the formats of their files, and what they have on the parallel bus (PI): ROM, SRAM and FlashRAM.
//! What they have on the joybus (EEPROM and the clock) is `n64-pif`'s. It knows no console and no PI timing.
//!
//! **No game is recognised.** What a game saves to comes from its accesses and the player's choice, and is kept
//! with the save.
//!
//! **Time** is in the RCP's cycles since power-on (62.5 MHz, 16 ns each).
//!
//! **What the console does with it:**
//! 1. [`Rom::from_file`] and [`Cart::new`], then [`Cart::load_battery`] with what was kept.
//! 2. [`setup`] says what is on both buses. [`Cart::power_on`] gets one half of it, and the PIF the other.
//! 3. [`Cart::read`] and [`Cart::write`] for each stretch of data on the PI bus.
//! 4. [`Cart::battery`] when [`Cart::battery_changes`] is another number than before, and at the end.
#![forbid(unsafe_code)]
#![allow(unused_variables, missing_docs)]

use std::sync::Arc;

use forge_state::{StateIo, Stateful};

/// A game's data, in the console's own byte order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rom {}

/// Why a file is not a game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomError(pub String);

/// The order that a file had its bytes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The console's own (`.z64`).
    Big,
    /// Each 16 bits are the other way round (`.v64`).
    Halves,
    /// Each 32 bits are the other way round (`.n64`).
    Words,
}

/// What homebrew says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Homebrew {
    /// What it saves to. `None` when the value is not one that this crate knows or has.
    pub save: Option<SaveKind>,
    /// It uses the clock.
    pub clock: bool,
    /// It runs on any region's console.
    pub any_region: bool,
    /// What each port should have, as the format's own bytes.
    pub ports: [u8; 4],
}

impl Rom {
    pub fn from_file(file: Vec<u8>) -> Result<Self, RomError> {
        unimplemented!()
    }
    /// All of the game's data, in the console's byte order. The game's id is made from this.
    pub fn data(&self) -> &[u8] {
        unimplemented!()
    }
    pub fn order(&self) -> Order {
        unimplemented!()
    }
    /// The first bytes did not say the order, so it is a guess.
    pub fn order_is_a_guess(&self) -> bool {
        unimplemented!()
    }
    /// The game's own boot code (IPL3), 4,032 bytes.
    pub fn boot_code(&self) -> &[u8] {
        unimplemented!()
    }
    /// The PI's settings for the cartridge, as its first four bytes have them (`n64-pif` takes them).
    pub fn first_bytes(&self) -> [u8; 4] {
        unimplemented!()
    }
    pub fn title(&self) -> String {
        unimplemented!()
    }
    pub fn homebrew(&self) -> Option<Homebrew> {
        unimplemented!()
    }
}

/// What a cartridge saves to, for the player's setting. No choice means that it is found out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    None,
    Eeprom4k,
    Eeprom16k,
    Sram,
    Flash,
}

/// What is on the parallel bus where saves are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Parallel {
    /// Not known yet: it looks like an empty chip, and what the game does shows which one.
    #[default]
    Unknown,
    /// Nothing answers, until the game writes there.
    Quiet,
    /// Nothing, as the player or the game's header says.
    None,
    Sram,
    Flash,
}

/// Which EEPROM is on the joybus. The console gives it to `n64-pif`, whose `Eeprom` has the same four.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EepromSetup {
    #[default]
    Unknown,
    None,
    K4,
    K16,
}

/// What was found out about the EEPROM, as `n64-pif` says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EepromFound {
    pub kind: EepromSetup,
    /// The game wrote to it.
    pub written: bool,
}

/// What is on both buses when the console is turned on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Setup {
    /// For [`Cart::power_on`].
    pub parallel: Parallel,
    /// For `n64-pif`.
    pub eeprom: EepromSetup,
}

/// Puts together the player's choice, what homebrew says, and what was found before.
pub fn setup(choice: Option<SaveKind>, cart: &Cart, eeprom: EepromFound) -> Setup {
    unimplemented!()
}

/// A cartridge on the parallel bus.
#[derive(Clone, Debug, PartialEq)]
pub struct Cart {}

impl Cart {
    pub fn new(rom: Arc<Rom>) -> Self {
        unimplemented!()
    }
    pub fn rom(&self) -> &Arc<Rom> {
        unimplemented!()
    }
    /// Turns it on. What is kept by the battery stays. The time starts at 0 again.
    pub fn power_on(&mut self, parallel: Parallel) {}

    /// Reads from the bus. **`latched` is the address that the PI put on the bus last, and `offset` is how many
    /// bytes were already moved since then.** Direct I/O has an offset of 0 and 4 bytes. A DMA latches an address at
    /// its start and at each page of the PI's settings, and can move the data of a page in several calls.
    /// All of `data` is filled, also where nothing answers.
    pub fn read(&mut self, at: u64, latched: u32, offset: u32, data: &mut [u8]) {}
    /// Writes to the bus, in the same way.
    pub fn write(&mut self, at: u64, latched: u32, offset: u32, data: &[u8]) {}
    /// When what a read gives could next change without an access, or `u64::MAX`. For passing waits.
    pub fn next_change(&self, at: u64) -> u64 {
        u64::MAX
    }

    /// What is on the bus now.
    pub fn parallel(&self) -> Parallel {
        unimplemented!()
    }
    /// What the battery or the chip keeps, with what was found out about it.
    pub fn battery(&self) -> Vec<u8> {
        unimplemented!()
    }
    /// Takes what [`Cart::battery`] gave. When it fails, nothing changed.
    pub fn load_battery(&mut self, data: &[u8]) -> Result<(), String> {
        unimplemented!()
    }
    /// A number that changes when [`Cart::battery`] has changed.
    pub fn battery_changes(&self) -> u64 {
        unimplemented!()
    }
}

impl Stateful for Cart {
    fn state(&mut self, io: &mut StateIo) {}
}

/// What the PI reads where nothing answers: the low half of the address that is on the bus, again and again.
pub fn open_bus(latched: u32, data: &mut [u8]) {}
