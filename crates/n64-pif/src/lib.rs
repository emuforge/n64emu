//! The PIF: its RAM, the joybus with controllers and their paks, the cartridge's EEPROM and clock, the security
//! chip (CIC), and the state in which a game's own boot code begins. **There is no program of the PIF's or the
//! CIC's here:** what they do from outside is our own code, and the rest is not known.
//!
//! It knows no console and no SI timing. The player's time is given to it, and it never asks the computer's clock.
//!
//! **Time** is in the RCP's cycles since power-on (62.5 MHz, 16 ns each). A reset does not set it back.
//!
//! **What the console does with it:**
//! 1. [`Pif::power_on`], and [`boot::begin`] for the state of everything else.
//! 2. The four kinds of access that the SI has. [`Pif::read_block`] also says how long the PIF takes before it answers.
//! 3. [`Pif::next_event`] is one of the times at which the processor has to stop. Then [`Pif::event`] until it gives nothing.
//!    Each access and each call about the reset button can change that time.
#![forbid(unsafe_code)]
#![allow(unused_variables, missing_docs)]

use forge_state::{StateIo, Stateful};

/// A controller's buttons and stick, as they are now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    /// [`Pad::A`] and the others.
    pub buttons: u16,
    /// To the right is positive.
    pub x: i8,
    /// Up is positive.
    pub y: i8,
}

/// What comes from outside while the console runs. It is asked only when a game asks, so that input can be given
/// for each time that a game reads it.
pub trait Outside {
    /// The controller in port 0 to 3.
    fn pad(&mut self, port: usize) -> Pad;
}

impl Outside for [Pad; 4] {
    fn pad(&mut self, port: usize) -> Pad {
        self.get(port).copied().unwrap_or_default()
    }
}

/// The player's date and time of day: seconds since the start of 1970, **in local time.**
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime(pub i64);

/// Which EEPROM the cartridge has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Eeprom {
    /// Not known yet. It looks like an empty one of 4K, and becomes the one that the game uses.
    #[default]
    Unknown,
    None,
    K4,
    K16,
}

/// What can be plugged into a controller.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Pak {
    #[default]
    None,
    Memory(MemoryPak),
    Rumble(RumblePak),
}

/// A Controller Pak.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryPak {}
impl MemoryPak {
    /// 1 to 64 banks of 32 KB. The maker's own has one. What `data` lacks is 0, and what is too much is refused.
    pub fn new(banks: u8, data: &[u8]) -> Result<Self, String> {
        unimplemented!()
    }
    pub fn data(&self) -> &[u8] {
        unimplemented!()
    }
    /// A number that changes when its data has changed.
    pub fn changes(&self) -> u64 {
        unimplemented!()
    }
}

/// A Rumble Pak.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RumblePak {}

/// What is the same from power-on to power-off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerOn {
    pub cic: boot::Cic,
    pub eeprom: Eeprom,
    /// The cartridge has a clock, or it is not known. It answers only when a game asks for it.
    pub clock: bool,
    pub time: LocalTime,
}

/// What a 64-byte read gave.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct Block {
    pub data: [u8; 64],
    /// How many cycles the PIF takes on the joybus before it answers. The SI's own time comes on top.
    pub wait: u64,
}

/// What the PIF does to the processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The reset button was pressed: the interrupt pin (Int2) is active from now on.
    ResetWarning,
    /// The processor gets an NMI, and the boot begins again ([`boot::begin`] with a reset). The pin is inactive again.
    Nmi,
    /// The processor stops until the console is turned off.
    Freeze,
}

/// The PIF, and all that is on its joybus.
#[derive(Clone, Debug, PartialEq)]
pub struct Pif {}

impl Pif {
    /// A console that is off, with nothing plugged in.
    pub fn new() -> Self {
        unimplemented!()
    }
    /// Turns it on at time 0. What is plugged in, and what batteries keep, stays.
    pub fn power_on(&mut self, start: PowerOn) {}

    /// The SI reads a word. Of the address, bits 10 to 2 count.
    pub fn read_word(&mut self, at: u64, address: u32) -> u32 {
        unimplemented!()
    }
    /// The SI writes a word.
    pub fn write_word(&mut self, at: u64, address: u32, value: u32) {}
    /// The SI writes 64 bytes.
    pub fn write_block(&mut self, at: u64, address: u32, data: &[u8; 64]) {}
    /// The SI reads 64 bytes. **The joybus runs first.** It is called once for each read, when it is asked for.
    pub fn read_block(&mut self, at: u64, address: u32, outside: &mut impl Outside) -> Block {
        unimplemented!()
    }

    /// The reset button is pressed or let go.
    pub fn reset_button(&mut self, at: u64, pressed: bool) {}
    /// When [`Pif::event`] next has something, or `u64::MAX`. It can be too early, and never too late.
    pub fn next_event(&self) -> u64 {
        u64::MAX
    }
    /// What happens at or before this time, one at a time.
    #[must_use]
    pub fn event(&mut self, at: u64) -> Option<Event> {
        None
    }
    /// The interrupt pin (Int2).
    pub fn warns_of_reset(&self) -> bool {
        false
    }

    /// Plugs a controller into a port, or takes it out. Its pak stays with the port.
    pub fn plug(&mut self, port: usize, plugged: bool) {}
    /// Puts a pak in, and gives back the one that was there, so that its data can be kept.
    pub fn insert(&mut self, port: usize, pak: Pak) -> Pak {
        unimplemented!()
    }
    pub fn pak(&self, port: usize) -> Option<&Pak> {
        None
    }
    /// The motor of the port's Rumble Pak runs.
    pub fn rumbles(&self, port: usize) -> bool {
        false
    }

    /// Which EEPROM it is now, and whether the game wrote to it.
    pub fn eeprom(&self) -> (Eeprom, bool) {
        unimplemented!()
    }
    /// What the cartridge keeps: the EEPROM with what was found out about it, and the clock. Paks are kept apart.
    pub fn battery(&self) -> Vec<u8> {
        unimplemented!()
    }
    /// Takes what [`Pif::battery`] gave, before [`Pif::power_on`]. When it fails, nothing changed.
    pub fn load_battery(&mut self, data: &[u8]) -> Result<(), String> {
        unimplemented!()
    }
    /// A number that changes when [`Pif::battery`] has changed.
    pub fn battery_changes(&self) -> u64 {
        unimplemented!()
    }
    /// Challenges that the game sent to a 6105 or 7105. **The answer is not known, so they are not answered.**
    pub fn unanswered_challenges(&self) -> u64 {
        0
    }
}

impl Default for Pif {
    fn default() -> Self {
        Self::new()
    }
}

impl Stateful for Pif {
    fn state(&mut self, io: &mut StateIo) {}
}

/// How a game starts.
pub mod boot {
    /// The security chips that differ for a game's boot code.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Cic {
        /// 6101. Its boot code has the same seed as 6102's.
        X1,
        /// 6102 and 7101.
        #[default]
        X2,
        /// 7102, with the same seed too.
        E2,
        /// 6103 and 7103.
        X3,
        /// 6105 and 7105.
        X5,
        /// 6106 and 7106.
        X6,
    }

    /// The console's own region.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Region {
        #[default]
        Ntsc,
        Pal,
        Mpal,
    }

    /// The PI's settings for domain 1.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct PiSettings {
        pub latency: u8,
        pub pulse: u8,
        pub page: u8,
        pub release: u8,
    }

    /// The state in which the game's boot code (IPL3) begins. **What is not known is in `docs/hw/controllers-and-pif.md`,**
    /// and is 0 here.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Begin {
        /// Where the processor starts.
        pub pc: u64,
        /// Its 32 registers. `known` has a bit for each one that a source gives.
        pub registers: [u64; 32],
        pub known: u32,
        pub pi: PiSettings,
        /// The boot code is copied from this offset in the cartridge, to the same offset in the RSP's DMEM, up to 1000h.
        pub boot_code: usize,
    }

    /// The state for one chip and region, after power-on or a reset.
    pub fn begin(cic: Cic, region: Region, reset: bool, first_bytes: [u8; 4]) -> Begin {
        unimplemented!()
    }
}
