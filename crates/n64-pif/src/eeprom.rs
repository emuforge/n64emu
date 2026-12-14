//! The cartridge's EEPROM, from n64brew's Joybus Protocol page.

use forge_state::{state_enum, state_struct};

use crate::{Counts, Reply};

/// How long it is busy with a write: 6 ms, in cycles. The page says that it can take up to that.
pub const BUSY_CYCLES: u64 = 375_000;
/// Blocks of 8 bytes in one of 4K.
const SMALL: u8 = 64;
/// How many bytes one of 16K has.
pub const SIZE: usize = 2048;

/// Which EEPROM the cartridge has, when it is turned on (`n64-cart`'s `EepromSetup`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Eeprom {
    /// Not known. It answers like one of 4K, and becomes one of 16K when the game uses a block above 63. **What
    /// the game can see of that** is in `n64-cart`'s `setup`.
    #[default]
    Auto,
    /// None.
    Nothing,
    /// 4K: blocks above 63 are the first 64 again.
    K4,
    /// 16K.
    K16,
}
state_enum!(Eeprom { Auto, Nothing, K4, K16 });

/// What was found out about it, for `n64-cart`'s `EepromFound`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EepromFound {
    /// The game read or wrote a block. Asking what is there does not count.
    pub used: bool,
    /// It used a block above 63, and the EEPROM was not set to 4K.
    pub large: bool,
    /// It wrote a block.
    pub written: bool,
}
state_struct!(EepromFound { used, large, written });

/// The chip, with its memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    kind: Eeprom,
    pub found: EepromFound,
    /// One of 4K has the first 512 bytes, so that becoming larger loses nothing.
    pub memory: Box<[u8; SIZE]>,
    busy_until: u64,
}
state_struct!(Chip { kind, found, memory, busy_until });

impl Chip {
    /// An empty one. That it has FFh in it is a guess.
    pub fn new() -> Self {
        Self {
            kind: Eeprom::Auto,
            found: EepromFound::default(),
            memory: vec![0xFF; SIZE].into_boxed_slice().try_into().unwrap(),
            busy_until: 0,
        }
    }

    pub const fn power_on(&mut self, kind: Eeprom) {
        self.kind = kind;
        self.busy_until = 0;
    }

    pub fn is_there(&self) -> bool {
        self.kind != Eeprom::Nothing
    }

    const fn is_large(&self) -> bool {
        matches!(self.kind, Eeprom::K16) || matches!(self.kind, Eeprom::Auto) && self.found.large
    }

    /// Answers a command. The second value says that what has to be kept changed.
    pub fn answer(&mut self, at: u64, sent: &[u8], counts: &mut Counts) -> (Reply, bool) {
        let busy = at < self.busy_until;
        let before = self.found;
        match *sent {
            [0x00 | 0xFF, ..] => {
                if self.kind == Eeprom::Auto && !self.found.used {
                    counts.eeprom_asked_unknown += 1;
                }
                let kind = if self.is_large() { 0xC0 } else { 0x80 };
                (Reply::new(&[0, kind, u8::from(busy) << 7]), false)
            }
            [0x04, block, ..] => {
                // A guess: one that is busy gives what is being written.
                counts.eeprom_read_while_busy += u64::from(busy);
                let from = self.block(block, counts);
                (Reply::new(&self.memory[from..from + 8]), self.found != before)
            }
            [0x05, block, ref data @ ..] if data.len() >= 8 => {
                if busy {
                    counts.eeprom_write_while_busy += 1;
                    return (Reply::new(&[0x80]), false);
                }
                let from = self.block(block, counts);
                self.memory[from..from + 8].copy_from_slice(&data[..8]);
                self.found.written = true;
                self.busy_until = at.saturating_add(BUSY_CYCLES);
                (Reply::new(&[0]), true)
            }
            _ => (Reply::Silent, false),
        }
    }

    /// Where a block is in the memory. This also shows which chip it is.
    fn block(&mut self, block: u8, counts: &mut Counts) -> usize {
        self.found.used = true;
        if block >= SMALL && self.kind != Eeprom::K4 {
            counts.eeprom_grew += u64::from(!self.is_large());
            self.found.large = true;
        }
        let block = if self.is_large() { block } else { block % SMALL };
        usize::from(block) * 8
    }
}
