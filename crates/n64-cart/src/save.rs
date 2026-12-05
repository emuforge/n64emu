//! What a cartridge saves to. `docs/hw/cartridges.md` has the whole design.

use forge_state::{state_enum, state_struct};

use crate::Cart;

/// What a cartridge saves to: the player's setting, or what a homebrew game declares.
///
/// SRAM of 768K is not here: **no source that is allowed says where its banks are.** Neither is 1M of SRAM,
/// which homebrew can declare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SaveKind {
    /// Nothing.
    #[default]
    Nothing,
    /// EEPROM of 4 Kbit (512 bytes), on the joybus.
    Eeprom4k,
    /// EEPROM of 16 Kbit (2 KB), on the joybus.
    Eeprom16k,
    /// SRAM of 256 Kbit (32 KB).
    Sram,
    /// FlashRAM of 1 Mbit (128 KB).
    Flash,
}
state_enum!(SaveKind { Nothing, Eeprom4k, Eeprom16k, Sram, Flash });

/// A chip for saves on the parallel bus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chip {
    /// SRAM of 32 KB.
    #[default]
    Sram,
    /// FlashRAM of 128 KB.
    Flash,
}
state_enum!(Chip { Sram, Flash });

/// What is on the parallel bus for saves, when the console is turned on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Parallel {
    /// The chip that was found. Before one is, reads give FFh, as an empty chip of either kind does. What the
    /// game does can still change it.
    #[default]
    Auto,
    /// Nothing answers until the game writes there. Then it is as in [`Parallel::Auto`].
    Quiet,
    /// Nothing, whatever the game does.
    Nothing,
    /// This chip, whatever the game does.
    Fixed(Chip),
}

impl forge_state::Stateful for Parallel {
    fn state(&mut self, io: &mut forge_state::StateIo) {
        let mut number: u8 = match self {
            Self::Auto => 0,
            Self::Quiet => 1,
            Self::Nothing => 2,
            Self::Fixed(Chip::Sram) => 3,
            Self::Fixed(Chip::Flash) => 4,
        };
        io.io(&mut number);
        if io.loading() {
            match number {
                0 => *self = Self::Auto,
                1 => *self = Self::Quiet,
                2 => *self = Self::Nothing,
                3 => *self = Self::Fixed(Chip::Sram),
                4 => *self = Self::Fixed(Chip::Flash),
                _ => io.fail("a value is not one of Parallel"),
            }
        }
    }
}

/// Which EEPROM is on the joybus. The console gives it to `n64-pif`, whose `Eeprom` has the same four.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EepromSetup {
    /// It answers like one of 4K, and becomes one of 16K when the game uses a block above 63.
    #[default]
    Auto,
    /// None.
    Nothing,
    /// One of 4K, whatever the game does.
    K4,
    /// One of 16K.
    K16,
}
state_enum!(EepromSetup { Auto, Nothing, K4, K16 });

/// What `n64-pif` found out about the EEPROM (its `Pif::eeprom_found`). The default is that the game never used one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EepromFound {
    /// The game read or wrote a block. Asking what is there does not count.
    pub used: bool,
    /// It used a block above 63, so it has 16K.
    pub large: bool,
    /// It wrote a block.
    pub written: bool,
}
state_struct!(EepromFound { used, large, written });

/// What is on both buses when the console is turned on.
///
/// **It is an input, like the buttons.** A movie or a test has to fix it, as it can change what a game does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Setup {
    /// For [`Cart::power_on`].
    pub parallel: Parallel,
    /// For `n64-pif`'s `Pif::power_on`.
    pub eeprom: EepromSetup,
}

/// Says what is on both buses, from the player's choice ([`Cart::set_choice`]), then from what a homebrew game
/// declares, and then from what was found and kept with the save.
///
/// **What is found this way is not how the console behaves:** there, the cartridge has its chips from the start. Without a
/// choice or a declaration, a game could see this:
///
/// - **An EEPROM that its cartridge does not have,** of 4K, until a chip on the parallel bus was written to and the
///   console was turned on again. A game that checks that there is none can notice, and so can one that uses any that it finds.
/// - **4K where its cartridge has 16K,** until it used a block above 63. A game that looks for 16K can take that for a
///   missing or wrong chip, and never use it. **The player's choice is the way out.**
/// - **16K where its cartridge has 4K,** if it uses a block above 63 and expects to find one of the first 64 there.
/// - **An empty chip on the parallel bus that its cartridge does not have:** FFh instead of the address. With the first write,
///   it is SRAM. Only a game that looks there can notice.
/// - **FFh in SRAM that was never written.** A real chip has whatever is in it, so a game cannot rely on either.
/// - **A chip on the parallel bus that was not seen at first,** when the game wrote to its EEPROM in an earlier run and
///   to that chip only now: before this write, it read the address there.
/// - **SRAM that turns into FlashRAM,** when a FlashRAM command comes after another write. What was written
///   is kept, and is no longer seen.
#[must_use]
pub fn setup(cart: &Cart, eeprom: EepromFound) -> Setup {
    let declared = || cart.rom().homebrew().and_then(|h| h.save);
    if let Some(kind) = cart.choice().or_else(declared).or_else(|| listed(cart.rom())) {
        return match kind {
            SaveKind::Nothing => {
                Setup { parallel: Parallel::Nothing, eeprom: EepromSetup::Nothing }
            }
            SaveKind::Eeprom4k => Setup { parallel: Parallel::Nothing, eeprom: EepromSetup::K4 },
            SaveKind::Eeprom16k => Setup { parallel: Parallel::Nothing, eeprom: EepromSetup::K16 },
            SaveKind::Sram => {
                Setup { parallel: Parallel::Fixed(Chip::Sram), eeprom: EepromSetup::Nothing }
            }
            SaveKind::Flash => {
                Setup { parallel: Parallel::Fixed(Chip::Flash), eeprom: EepromSetup::Nothing }
            }
        };
    }
    // What was found stays, on each bus. The other bus is empty only when nothing was found there and this
    // one was written to: to read is too little to take a chip away from a game.
    Setup {
        parallel: if cart.found().is_none() && eeprom.written {
            Parallel::Quiet
        } else {
            Parallel::Auto
        },
        eeprom: if eeprom.large {
            EepromSetup::K16
        } else if !eeprom.used && cart.found_was_written() {
            EepromSetup::Nothing
        } else {
            EepromSetup::Auto
        },
    }
}

/// The list of what cartridges save to (`data/save-types.tsv`, with its source).
const LISTED: &str = include_str!("../data/save-types.tsv");

/// **What a commercial cartridge saves to, from a public list,** by the first three letters of its game code, or `None` when it is not
/// in the list. The player's choice and a homebrew game's own header come first.
#[must_use]
pub fn listed(rom: &crate::Rom) -> Option<SaveKind> {
    let code = rom.data().get(0x3B..0x3E)?;
    LISTED.lines().filter(|line| !line.starts_with('#')).find_map(|line| {
        let (game, kind) = line.split_once('\t')?;
        (game.as_bytes() == code).then_some(())?;
        match kind {
            "eeprom4k" => Some(SaveKind::Eeprom4k),
            "eeprom16k" => Some(SaveKind::Eeprom16k),
            "sram" => Some(SaveKind::Sram),
            "flash" => Some(SaveKind::Flash),
            _ => None,
        }
    })
}
