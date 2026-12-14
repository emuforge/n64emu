//! Controllers, and what is plugged into them: the Controller Pak and the Rumble Pak.
//!
//! The commands are from n64brew's Joybus Protocol page. The paks are from its pages about them, as far as these describe
//! the hardware.

use forge_state::{StateIo, Stateful, state_struct};

use crate::{Counts, Reply};

/// A controller's buttons and stick, as the player holds them now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    /// [`Pad::A`] and the others, together. Other bits are ignored.
    pub buttons: u16,
    /// The stick: to the right is positive. A real one does not reach -128 and 127.
    pub x: i8,
    /// Up is positive.
    pub y: i8,
}

/// The order of the bits is the one in the picture of a controller's reply on n64brew's Joybus Protocol page. Bit 7 is
/// for L, R and Start together ([`Pad::reset`]), and bit 6 is always 0.
impl Pad {
    /// A.
    pub const A: u16 = 1 << 15;
    /// B.
    pub const B: u16 = 1 << 14;
    /// Z.
    pub const Z: u16 = 1 << 13;
    /// Start.
    pub const START: u16 = 1 << 12;
    /// Up on the cross.
    pub const UP: u16 = 1 << 11;
    /// Down on the cross.
    pub const DOWN: u16 = 1 << 10;
    /// Left on the cross.
    pub const LEFT: u16 = 1 << 9;
    /// Right on the cross.
    pub const RIGHT: u16 = 1 << 8;
    /// L.
    pub const L: u16 = 1 << 5;
    /// R.
    pub const R: u16 = 1 << 4;
    /// C up.
    pub const C_UP: u16 = 1 << 3;
    /// C down.
    pub const C_DOWN: u16 = 1 << 2;
    /// C left.
    pub const C_LEFT: u16 = 1 << 1;
    /// C right.
    pub const C_RIGHT: u16 = 1;

    const RST: u16 = 1 << 7;
    const ALL: u16 = !(Self::RST | 1 << 6);
    const TOGETHER: u16 = Self::L | Self::R | Self::START;

    /// L, R and Start are pressed. The controller then says that instead of Start, and the stick's place is
    /// its new centre.
    #[must_use]
    pub const fn reset(self) -> bool {
        self.buttons & Self::TOGETHER == Self::TOGETHER
    }
}

/// The checksum of an address, which is in its low 5 bits. It covers the upper 11.
///
/// n64brew has a value for each of the 11 bits. **They are those of a CRC of 5 bits** with the polynomial
/// x^5 + x^4 + x^2 + 1, the highest bit first, which is used here. A test compares them.
#[must_use]
pub const fn address_checksum(address: u16) -> u8 {
    let mut crc: u8 = 0;
    let mut bit = 16;
    while bit > 5 {
        bit -= 1;
        crc = (crc << 1) ^ (((address >> bit) & 1) as u8 * 0x20);
        if crc & 0x20 != 0 {
            crc ^= 0x35;
        }
    }
    crc & 0x1F
}

/// The checksum of a pak's data: a CRC of 8 bits that starts at 0, with the polynomial 85h (x^8 + x^7 + x^2 + 1), the highest
/// bit first (n64brew, Joybus Protocol).
#[must_use]
pub const fn data_checksum(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    let mut n = 0;
    while n < data.len() {
        crc ^= data[n];
        let mut bit = 0;
        while bit < 8 {
            crc = (crc << 1) ^ ((crc >> 7) * 0x85);
            bit += 1;
        }
        n += 1;
    }
    crc
}

/// What is plugged into a controller. Other paks, such as the Transfer Pak, can be added to it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Pak {
    /// Nothing.
    #[default]
    None,
    /// A Controller Pak.
    Memory(MemoryPak),
    /// A Rumble Pak.
    Rumble(RumblePak),
}

impl Pak {
    const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    fn read(&self, address: u16, data: &mut [u8; 32]) {
        match self {
            Self::None => data.fill(0),
            Self::Memory(pak) => pak.read(address, data),
            Self::Rumble(pak) => data.fill(pak.read(address)),
        }
    }

    fn write(&mut self, address: u16, data: &[u8; 32]) {
        match self {
            Self::None => {}
            Self::Memory(pak) => pak.write(address, data),
            Self::Rumble(pak) => pak.write(address, data[31]),
        }
    }
}

impl Stateful for Pak {
    fn state(&mut self, io: &mut StateIo) {
        let mut kind: u8 = match self {
            Self::None => 0,
            Self::Memory(_) => 1,
            Self::Rumble(_) => 2,
        };
        io.io(&mut kind);
        if io.loading() {
            *self = match kind {
                0 => Self::None,
                1 => Self::Memory(MemoryPak::default()),
                2 => Self::Rumble(RumblePak::default()),
                _ => {
                    io.fail("a value is not one of Pak");
                    Self::None
                }
            };
        }
        match self {
            Self::None => {}
            Self::Memory(pak) => io.io(pak),
            Self::Rumble(pak) => io.io(pak),
        }
    }
}

/// A Controller Pak, with 32 KB. Its upper half, from 8000h, ignores writes and reads as 0: the top address line turns its
/// chip off (n64brew, Controller Pak, "Operation" and the first map).
///
/// **Paks with banks are not here:** that page has their map next to what the SDK does, and does not say which
/// of the two it is from.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryPak {
    data: Box<[u8; Self::SIZE]>,
    changes: u64,
}

impl MemoryPak {
    /// How many bytes it has.
    pub const SIZE: usize = 0x8000;

    /// One with this data. What is missing is 0, which is also what a new one has (a guess: **it is not formatted,**
    /// and games can offer to do that).
    ///
    /// # Errors
    /// There is more data than it holds. Keep that file, and do not write over it.
    pub fn new(data: &[u8]) -> Result<Self, String> {
        let mut pak = Self::default();
        pak.data
            .get_mut(..data.len())
            .ok_or_else(|| {
                format!("a Controller Pak has 32768 bytes, and this has {}", data.len())
            })?
            .copy_from_slice(data);
        Ok(pak)
    }

    /// All of its data, which the battery keeps.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data[..]
    }

    /// A number that is another one when the data could have changed. Loading a state also changes it.
    #[must_use]
    pub const fn changes(&self) -> u64 {
        self.changes
    }

    fn read(&self, address: u16, data: &mut [u8; 32]) {
        let from = usize::from(address);
        match self.data.get(from..from + 32) {
            Some(cells) => data.copy_from_slice(cells),
            None => data.fill(0),
        }
    }

    fn write(&mut self, address: u16, data: &[u8; 32]) {
        let from = usize::from(address);
        if let Some(cells) = self.data.get_mut(from..from + 32) {
            cells.copy_from_slice(data);
            self.changes += 1;
        }
    }
}

impl Default for MemoryPak {
    fn default() -> Self {
        Self { data: vec![0; Self::SIZE].into_boxed_slice().try_into().unwrap(), changes: 0 }
    }
}

impl Stateful for MemoryPak {
    fn state(&mut self, io: &mut StateIo) {
        let Self { data, changes: _ } = self;
        io.io(data);
    }
}

/// A Rumble Pak.
///
/// **n64brew's pages disagree on its motor, and no allowed source decides.** Here it is at C000h to FFFFh, and the identification
/// is at 8000h to BFFFh, as on the Rumble Pak's own page: that one has more detail, and its chip has both address lines
/// that tell the two apart. The Joybus Protocol page has the motor at 8000h to BFFFh. These are guesses:
/// the last of the 32 bytes is the one that counts, the motor needs the pak to be unlocked and stops when it is
/// locked, it reads as 1 or 0, and there is nothing below 8000h.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RumblePak {
    unlocked: bool,
    motor: bool,
}
state_struct!(RumblePak { unlocked, motor });

impl RumblePak {
    const fn read(&self, address: u16) -> u8 {
        match address >> 14 {
            2 => self.unlocked as u8 * 0x80,
            3 => self.motor as u8,
            _ => 0,
        }
    }

    const fn write(&mut self, address: u16, value: u8) {
        match address >> 14 {
            2 => {
                self.unlocked = value == 0x80;
                self.motor &= self.unlocked;
            }
            3 => self.motor = self.unlocked && value & 1 != 0,
            _ => {}
        }
    }
}

/// A port, with the controller and its pak.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Port {
    pub plugged: bool,
    pub pak: Pak,
    /// The pak is new, and no command has asked what is there since.
    fresh: bool,
    /// The last command for the pak had a bad address checksum, and that was not reported yet.
    bad_address: bool,
    /// The stick's place that counts as its centre.
    centre: (Axis, Axis),
    /// The stick's place when a game last asked.
    last: (Axis, Axis),
}
state_struct!(Port { plugged, pak, fresh, bad_address, centre, last });

/// One direction of the stick.
type Axis = i8;

impl Port {
    /// The controller gets power, or loses it.
    pub fn power_on(&mut self) {
        let pak = std::mem::take(&mut self.pak);
        *self = Self { plugged: self.plugged, ..Self::default() };
        self.insert(match pak {
            Pak::Rumble(_) => Pak::Rumble(RumblePak::default()),
            pak => pak,
        });
    }

    /// Puts a pak in, and gives back the one that was there.
    pub fn insert(&mut self, pak: Pak) -> Pak {
        // n64brew only says it of a pak that is put in. A guess: it is the same when the controller gets power.
        self.fresh = !pak.is_none();
        std::mem::replace(&mut self.pak, pak)
    }

    pub const fn rumbles(&self) -> bool {
        matches!(&self.pak, Pak::Rumble(pak) if self.plugged && pak.motor)
    }

    /// Tells what uses the paks' data that it is another one now.
    pub const fn replaced(&mut self) {
        if let Pak::Memory(pak) = &mut self.pak {
            pak.changes += 1;
        }
    }

    /// Answers a command. `pad` is called only for command 01h.
    pub fn answer(&mut self, sent: &[u8], counts: &mut Counts, pad: impl FnOnce() -> Pad) -> Reply {
        if !self.plugged {
            return Reply::NoDevice;
        }
        let mut reply = [0; 33];
        match *sent {
            [command @ (0x00 | 0xFF), ..] => {
                if command == 0xFF {
                    // The stick's place is its new centre. **A guess:** it is the place from the last time that the
                    // game asked, so that no one is asked for a pad that the game did not ask for.
                    self.centre = self.last;
                }
                let status = match (self.pak.is_none(), self.fresh) {
                    (true, _) => 2,
                    (false, true) => 3,
                    (false, false) => 1,
                };
                // A guess: the checksum error is reported once.
                reply[..3].copy_from_slice(&[5, 0, status | u8::from(self.bad_address) << 2]);
                self.fresh = false;
                self.bad_address = false;
                Reply::new(&reply[..3])
            }
            [0x01, ..] => Reply::new(&self.report(pad())),
            [0x02, high, low, ..] => {
                let address = u16::from_be_bytes([high, low]);
                let mut data = [0; 32];
                let works = self.reaches_pak(address, counts);
                if works {
                    self.pak.read(address & !0x1F, &mut data);
                }
                reply[..32].copy_from_slice(&data);
                reply[32] = data_checksum(&data) ^ if works { 0 } else { 0xFF };
                Reply::new(&reply)
            }
            [0x03, high, low, ref data @ ..] if data.len() >= 32 => {
                let address = u16::from_be_bytes([high, low]);
                let mut block = [0; 32];
                block.copy_from_slice(&data[..32]);
                let works = self.reaches_pak(address, counts);
                if works {
                    self.pak.write(address & !0x1F, &block);
                }
                Reply::new(&[data_checksum(&block) ^ if works { 0 } else { 0xFF }])
            }
            // A command that it does not have, or one that is too short (a guess).
            _ => Reply::Silent,
        }
    }

    /// Whether a command reaches the pak: it is there, was announced, and the address has the right checksum.
    fn reaches_pak(&mut self, address: u16, counts: &mut Counts) -> bool {
        // A guess: it stays until it is reported, or until a command has a good address.
        self.bad_address = address_checksum(address) != address as u8 & 0x1F;
        counts.bad_addresses += u64::from(self.bad_address);
        counts.paks_before_info += u64::from(self.fresh);
        !self.pak.is_none() && !self.fresh && !self.bad_address
    }

    /// The four bytes about the buttons and the stick.
    const fn report(&mut self, pad: Pad) -> [u8; 4] {
        let mut buttons = pad.buttons & Pad::ALL;
        self.last = (pad.x, pad.y);
        if pad.reset() {
            buttons = buttons & !Pad::START | Pad::RST;
            self.centre = self.last;
        }
        // A guess: the stick's value stops at its limits.
        let x = pad.x.saturating_sub(self.centre.0);
        let y = pad.y.saturating_sub(self.centre.1);
        let [high, low] = buttons.to_be_bytes();
        [high, low, x as u8, y as u8]
    }
}
