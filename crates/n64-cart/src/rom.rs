//! A game's file: the three byte orders, and the few fields of its header that are used.
//!
//! What each field rests on is in `docs/hw/cartridges.md`. **No field is used to recognise a game.**

use std::fmt;

use crate::SaveKind;

/// The smallest file that can start: the header, and the boot code up to 1000h (n64brew, PIF-NUS).
const SMALLEST: usize = 0x1000;
/// The first four bytes of all known commercial games (n64brew, `ROM_Header`). The last three are the PI's settings,
/// as n64brew's `Parallel_Interface` says too.
const USUAL: [u8; 4] = [0x80, 0x37, 0x12, 0x40];

/// The order that a file had its bytes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The console's own (often `.z64`).
    Big,
    /// The two bytes of each 16 bits are the other way round (often `.v64`).
    Halves,
    /// The four bytes of each 32 bits are the other way round (often `.n64`).
    Words,
}

impl Order {
    /// The bytes of one word, from this order to the console's, or back: each one is its own opposite.
    const fn turn(self, w: [u8; 4]) -> [u8; 4] {
        match self {
            Self::Big => w,
            Self::Halves => [w[1], w[0], w[3], w[2]],
            Self::Words => [w[3], w[2], w[1], w[0]],
        }
    }
}

/// Why a file is not a game, in words for the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomError(pub String);

impl fmt::Display for RomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RomError {}

/// What a homebrew game says of itself, in the "Advanced Homebrew ROM Header". **It is homebrew's own convention,**
/// and n64brew's section about it names no other origin. It says what its developer declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Homebrew {
    /// What it saves to. `None` when it names a kind that this crate does not have: 768K or 1M of SRAM, or
    /// a number that is not known.
    pub save: Option<SaveKind>,
    /// The kind as the header has it, 0 to 15.
    pub save_number: u8,
    /// It uses the clock on the joybus.
    pub clock: bool,
    /// It runs on any region's console.
    pub any_region: bool,
    /// The Expansion Pak: 0 for not said, 1 for not used, 2 for recommended, and 3 for needed.
    pub expansion_pak: u8,
    /// What the four ports should have, as the header's own numbers. 0 is not said.
    pub ports: [u8; 4],
}

/// A game's data, in the console's own byte order.
#[derive(Clone, PartialEq, Eq)]
pub struct Rom {
    data: Vec<u8>,
    order: Order,
    guessed: bool,
}

impl fmt::Debug for Rom {
    /// Says how large it is, and not all of its bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rom")
            .field("bytes", &self.data.len())
            .field("order", &self.order)
            .field("guessed", &self.guessed)
            .finish()
    }
}

/// Finds the byte order, and says whether it is a guess.
///
/// The usual first bytes say it. Others are allowed, as they are PI settings, and n64brew's page says to take such a
/// file as [`Order::Big`]. **A guess goes further:** when the file fits another order and not that one, it is
/// the other. To fit, its first byte is 80h, as in all known commercial games, and the boot address (8h, n64brew's PIF-NUS)
/// is in the 8 MB of memory, through the cache.
fn find_order(file: &[u8]) -> (Order, bool) {
    let word = |at: usize| [file[at], file[at + 1], file[at + 2], file[at + 3]];
    let all = [Order::Big, Order::Halves, Order::Words];
    if let Some(&order) = all.iter().find(|o| o.turn(word(0)) == USUAL) {
        return (order, false);
    }
    let fits = |order: Order| {
        let boot = u32::from_be_bytes(order.turn(word(8)));
        order.turn(word(0))[0] == 0x80 && (0x8000_0000..0x8080_0000).contains(&boot)
    };
    // One that fits the console's own order is taken for it, also when it fits another.
    (all.into_iter().find(|&o| fits(o)).unwrap_or(Order::Big), true)
}

impl Rom {
    /// Reads a game's file in any of the three byte orders. It can have any size from 4 KB. ZIPs are opened before this.
    ///
    /// When a file in another order ends inside a word, the word is filled up with zeros before it is turned
    /// (a guess). [`Order::Big`] data stays as it is.
    ///
    /// # Errors
    /// The file is too small to have boot code.
    pub fn from_file(mut file: Vec<u8>) -> Result<Self, RomError> {
        if file.len() < SMALLEST {
            return Err(RomError(format!(
                "this is not a Nintendo 64 game: it has {} bytes, and the smallest has {SMALLEST}",
                file.len()
            )));
        }
        let (order, guessed) = find_order(&file);
        if order != Order::Big {
            file.resize(file.len().next_multiple_of(4), 0);
            for word in file.as_chunks_mut::<4>().0 {
                *word = order.turn(*word);
            }
        }
        Ok(Self { data: file, order, guessed })
    }

    /// **All of the game's data, in the console's byte order, whatever the file's was.** The game's id is made
    /// from this.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The order that the file had.
    #[must_use]
    pub const fn order(&self) -> Order {
        self.order
    }

    /// The first bytes are not the usual ones, so [`Rom::order`] is a guess.
    #[must_use]
    pub const fn order_is_a_guess(&self) -> bool {
        self.guessed
    }

    /// The first four bytes. The last three are the PI's settings, which `n64-pif` takes apart.
    #[must_use]
    pub fn first_bytes(&self) -> [u8; 4] {
        [self.data[0], self.data[1], self.data[2], self.data[3]]
    }

    /// The byte at 3Eh. In the owner's files it goes with the region in the file's name (`docs/hw/cartridges.md` has
    /// the counts). `n64-pif`'s `Region::auto` takes it.
    #[must_use]
    pub fn region_letter(&self) -> u8 {
        self.data[0x3E]
    }

    /// What a homebrew game says of itself, if it has that header: "ED" at 3Ch.
    #[must_use]
    pub fn homebrew(&self) -> Option<Homebrew> {
        if &self.data[0x3C..0x3E] != b"ED" {
            return None;
        }
        let flags = self.data[0x3F];
        let save = match flags >> 4 {
            0 => Some(SaveKind::Nothing),
            1 => Some(SaveKind::Eeprom4k),
            2 => Some(SaveKind::Eeprom16k),
            3 => Some(SaveKind::Sram),
            5 => Some(SaveKind::Flash),
            _ => None,
        };
        Some(Homebrew {
            save,
            save_number: flags >> 4,
            clock: flags & 1 != 0,
            any_region: flags & 2 != 0,
            expansion_pak: flags >> 2 & 3,
            ports: [self.data[0x34], self.data[0x35], self.data[0x36], self.data[0x37]],
        })
    }
}
