//! The main memory's chips with their registers, and who uses the memory when. The bytes themselves are the RDP's
//! ([`crate::parts::Rdp`]).
//!
//! **Sources:** n64brew's pages RDRAM and RDRAM Interface, and the data sheet of NEC's uPD488170L (1995 data book).
//! The times are in [`crate::timing`].

use forge_state::state_struct;

use crate::timing::{
    AFTER_READ, AFTER_WRITE, BURST, BURST_GAP, MISS_CLEAN, MISS_DIRTY, OCTBYTE, READ_HIT, WRITE_HIT,
};

/// A chip has 2 MiB. All known consoles and Expansion Paks have such chips, or ones that look like two of them.
const CHIP_BITS: u32 = 21;
pub(crate) const CHIP: u32 = 1 << CHIP_BITS;
/// How many places for chips the addresses below 64 MiB have.
const PLACES: usize = 32;
/// No chip is there.
const NONE: u8 = 0xFF;

/// Registers by their number.
const DEVICE_TYPE: u32 = 0;
const DEVICE_ID: u32 = 1;
const DELAY: u32 = 2;
const MODE: u32 = 3;
const REF_ROW: u32 = 5;
const RAS_INTERVAL: u32 = 6;
const MIN_INTERVAL: u32 = 7;
const ADDRESS_SELECT: u32 = 8;
const MANUFACTURER: u32 = 9;

/// What a 2 MiB chip says it is: 2^11 bytes in a row, 9 bits in a byte, 2 banks of 2^9 rows, and version 1. n64brew's
/// RDRAM Interface page shows this value on a console.
const TYPE: u32 = 0xB419_0010;
/// NEC, with no code of its own. Which maker's chips are in a console differs, so this is a choice.
const NEC: u32 = 0x0000_0500;
/// What a chip can do at the fastest, as the RDRAM page has it: 3 for an acknowledgement, 7 for a read and 1 for a write.
const FASTEST: u32 = 0x0040_C0E0;
/// Mode after a reset: current control by itself but with no current, and the chip is off.
const MODE_RESET: u32 = 0xC4C0_C0C0;
/// Delay after a reset. A write's data is expected 4 clocks after the request, which is later than it comes.
const DELAY_RESET: u32 = 0x230B_0223;
/// Delay's bits that cannot be changed. They say how long each field is.
const DELAY_FIXED: u32 = 0x0703_0207 | 0x0004_0000;
const DELAY_WRITABLE: u32 = 0x3838_1838;

/// **Guess:** how much of the 63 steps of current a chip needs, set by hand, before what is read from it is right. With less, only
/// zeros are read. The RDRAM page's way to find the right current tries one step after the other, and takes 2.2
/// times the one that works. Any value up to 19 leaves room for that. Real chips all differ, and change bit by bit.
const ENOUGH: u32 = 12;

/// One chip.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    /// DeviceId, as it is written.
    id: u32,
    delay: u32,
    mode: u32,
    ref_row: u32,
    ras_interval: u32,
    address_select: u32,
}
state_struct!(Device { id, delay, mode, ref_row, ras_interval, address_select });

impl Default for Device {
    fn default() -> Self {
        Self {
            id: 0,
            delay: DELAY_RESET,
            mode: MODE_RESET,
            ref_row: 0,
            ras_interval: 0,
            address_select: 0,
        }
    }
}

/// The six bits that make a number of current, which are spread over the register.
fn current(mode: u32) -> u32 {
    (mode >> 6 & 1)
        | (mode >> 14 & 1) << 1
        | (mode >> 22 & 1) << 2
        | (mode >> 7 & 1) << 3
        | (mode >> 15 & 1) << 4
        | (mode >> 23 & 1) << 5
}

/// The other way round.
pub(crate) fn spread(current: u32) -> u32 {
    (current & 1) << 6
        | (current >> 1 & 1) << 14
        | (current >> 2 & 1) << 22
        | (current >> 3 & 1) << 7
        | (current >> 4 & 1) << 15
        | (current >> 5 & 1) << 23
}

impl Device {
    fn enabled(&self) -> bool {
        self.mode & 1 << 25 != 0
    }

    /// Bits 35 to 20 of the addresses that it answers.
    fn place(&self) -> u32 {
        (self.id >> 26 & 0x3F)
            | (self.id >> 23 & 1) << 6
            | (self.id >> 8 & 0xFF) << 7
            | (self.id >> 7 & 1) << 15
    }

    /// How strong its output is, in steps as they are set by hand. Set automatically, a step is 1.25 mA
    /// and not 0.95 mA (the RDRAM page).
    fn strength(&self) -> u32 {
        let steps = 63 - current(self.mode);
        if self.mode >> 31 == 0 { steps } else { (steps * 125 / 95).min(63) }
    }

    fn read(&self, register: u32) -> u32 {
        match register {
            DEVICE_TYPE => TYPE,
            DEVICE_ID => self.id,
            DELAY => self.delay,
            // CCMult and the current are read inverted. **Guess:** so is the current that it found by itself.
            MODE => (self.mode & !spread(63) & !(1 << 28) | spread(self.strength())) ^ 1 << 30,
            REF_ROW => self.ref_row,
            RAS_INTERVAL => self.ras_interval,
            MIN_INTERVAL => FASTEST,
            ADDRESS_SELECT => self.address_select,
            MANUFACTURER => NEC,
            _ => 0,
        }
    }

    fn write(&mut self, register: u32, value: u32) {
        match register {
            DEVICE_ID => self.id = value & 0xFC80_FF80,
            DELAY => self.delay = value & DELAY_WRITABLE | DELAY_FIXED,
            MODE => self.mode = value & 0xEEC8_C0C0,
            REF_ROW => self.ref_row = value & 0xFE08_0300,
            RAS_INTERVAL => self.ras_interval = value & 0x1F1F_1F1F,
            // The RI does not work with swapped addresses (the RDRAM page), so this only keeps it
            ADDRESS_SELECT => self.address_select = value & 0xFE01_8000,
            _ => {}
        }
    }

    /// Where in what the RI sends this chip takes a register's 4 bytes: as late as its Delay says. The RI sends the data one clock after
    /// the request, two bytes in each clock (n64brew, RDRAM, "Reset Complications").
    fn first(&self) -> usize {
        let delay = match self.delay >> 3 & 7 {
            0 => 8,
            delay => delay as usize,
        };
        (delay - 1) * 2
    }

    /// Takes those four bytes. What comes after the end is taken for 0.
    fn sample(&self, sent: impl Fn(usize) -> u8) -> u32 {
        let first = self.first();
        u32::from_be_bytes(std::array::from_fn(|i| sent(first + i)))
    }

    /// Which register a write reaches. Without the guess, the one at its address. **With it, bytes that the chip takes late are the next
    /// register's:** four for each 4 bytes that it is late. With Delay as it is after a reset, a write to DeviceId (04) is one to Delay (08).
    fn written(&self, register: u32, late_takes_next: bool) -> u32 {
        if late_takes_next && register < 16 { register + self.first() as u32 / 4 } else { register }
    }

    /// What the console's model has of it now, for a developer.
    fn state(&self) -> ChipState {
        ChipState {
            place: self.place(),
            on: self.enabled(),
            readable: self.strength() >= ENOUGH,
            delay_late: self.first() as u8,
        }
    }
}

/// The names of a chip's registers, by number (n64brew, RDRAM, its table). Others are read as 0.
pub(crate) fn register_name(register: u32) -> &'static str {
    match register {
        0 => "DeviceType",
        1 => "DeviceId",
        2 => "Delay",
        3 => "Mode",
        4 => "RefInterval",
        5 => "RefRow",
        6 => "RasInterval",
        7 => "MinInterval",
        8 => "AddressSelect",
        9 => "DeviceManufacturer",
        128 => "Row",
        _ => "other",
    }
}

/// What the console's model has of one chip, for a developer: no values of its registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChipState {
    /// Its id, as DeviceId has it: bits 35 to 20 of the addresses that it answers, which is the MiB where it is.
    pub place: u32,
    /// It is turned on.
    pub on: bool,
    /// What is read from it is right, as its current is enough.
    pub readable: bool,
    /// How many bytes late it takes what is written: 0 when its Delay is set, and 6 after a reset.
    pub delay_late: u8,
}

/// All chips, in the order in which they are connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chips {
    chips: Vec<Device>,
    /// Which chip answers in each 2 MiB. It follows from the registers.
    places: [u8; PLACES],
    /// Whether what is read from each chip is right. So does this.
    readable: [bool; 4],
    /// Each chip is in its usual place, nothing is anywhere else, and all can be read.
    straight: bool,
}

impl Chips {
    /// As they are when the console is turned on: no chip answers but to what sets it up.
    pub(crate) fn new(size: u32) -> Self {
        let mut new = Self {
            chips: vec![Device::default(); (size >> CHIP_BITS) as usize],
            places: [NONE; PLACES],
            readable: [false; 4],
            straight: false,
        };
        new.find_places();
        new
    }

    /// Puts them into the state that the usual steps lead to, for a test that does not do them.
    #[cfg(test)]
    pub(crate) fn set_up(&mut self) {
        self.set_up_with(0x2838_1808, 0xC600_0000 | spread(63 - 32), 0, 0);
    }

    /// Puts them into the state that the usual steps lead to, for a game that does not do them: each chip at its own 2 MiB, in their
    /// order, and with these registers, as they are written (our own start, [`n64_pif::boot::Rdram`]).
    pub(crate) fn set_up_with(&mut self, delay: u32, mode: u32, ras_interval: u32, ref_row: u32) {
        for (chip, at) in self.chips.iter_mut().zip(0u32..) {
            chip.write(DEVICE_ID, at << 27);
            chip.write(DELAY, delay);
            chip.write(MODE, mode);
            chip.write(RAS_INTERVAL, ras_interval);
            chip.write(REF_ROW, ref_row);
        }
        self.find_places();
    }

    fn find_places(&mut self) {
        self.places = [NONE; PLACES];
        for (at, chip) in self.chips.iter().enumerate() {
            self.readable[at] = chip.strength() >= ENOUGH;
            let place = self.places.get_mut((chip.place() >> 1) as usize);
            // **Guess:** of two at the same place, the first one answers
            if let Some(place) = place.filter(|place| chip.enabled() && **place == NONE) {
                *place = at as u8;
            }
        }
        let count = self.chips.len();
        self.straight = (0..PLACES).all(|place| {
            let here = self.places[place];
            if place < count {
                usize::from(here) == place && self.readable[place]
            } else {
                here == NONE
            }
        });
    }

    /// Each chip is where it usually is, so that an address is the place in memory.
    pub(crate) fn straight(&self) -> bool {
        self.straight
    }

    /// Where in memory an address is, if a chip answers, and whether what is read there is right. It is so
    /// up to the next multiple of [`CHIP`].
    pub(crate) fn find(&self, address: u32) -> Option<(u32, bool)> {
        let chip = *self.places.get((address >> CHIP_BITS) as usize)?;
        let offset = address & (CHIP - 1);
        (chip != NONE)
            .then(|| (u32::from(chip) << CHIP_BITS | offset, self.readable[usize::from(chip)]))
    }

    /// The number of the register that an address has. They repeat, but for Row, which takes the upper half.
    fn register(address: u32) -> u32 {
        if address & 0x200 != 0 { 128 } else { address >> 2 & 0xF }
    }

    /// Which chip an access is for, for a developer's probe, by the same rules as the accesses. The chips' state is as it was before.
    pub(crate) fn target(&self, address: u32, write: bool) -> crate::Chip {
        use crate::Chip;
        let one = |at: usize| Chip::One(at as u8);
        if address < 0x03F0_0000 {
            let found = self.find(address);
            return found.map_or(Chip::Nobody, |(place, _)| one((place >> CHIP_BITS) as usize));
        }
        if address >= 0x0400_0000 {
            return Chip::NotRdram;
        }
        if write && address & 0x8_0000 != 0 {
            return Chip::All;
        }
        let place = address >> 10 & 0x1FF;
        let here = |chip: &Device| chip.place() >> 1 == place >> 1;
        let found = if write {
            // As in `write`: the first one at the place, among those up to the first that is off
            let off = self.chips.iter().position(|chip| !chip.enabled());
            let reached = off.map_or(self.chips.len(), |off| off + 1);
            self.chips[..reached].iter().position(here)
        } else {
            self.chips.iter().position(|chip| chip.enabled() && here(chip))
        };
        found.map_or(Chip::Nobody, one)
    }

    /// The name of the register that an access to the chips' registers reaches, as the model has it.
    pub(crate) fn register_reached(
        &self,
        address: u32,
        write: bool,
        late_takes_next: bool,
    ) -> &'static str {
        let register = Self::register(address);
        let chip = match self.target(address, write) {
            crate::Chip::One(at) => self.chips.get(usize::from(at)),
            crate::Chip::All => self.chips.first(),
            _ => None,
        };
        let reached = match chip {
            Some(chip) if write => chip.written(register, late_takes_next),
            _ => register,
        };
        register_name(reached)
    }

    /// **For developers:** each chip's registers as the model keeps them: DeviceId, Delay, Mode, RefRow, RasInterval and
    /// AddressSelect. They are for comparing two runs, and never shown.
    pub(crate) fn fields(&self) -> Vec<[u32; 6]> {
        let fields =
            |c: &Device| [c.id, c.delay, c.mode, c.ref_row, c.ras_interval, c.address_select];
        self.chips.iter().map(fields).collect()
    }

    /// What the model has of each chip.
    pub(crate) fn states(&self) -> Vec<ChipState> {
        self.chips.iter().map(Device::state).collect()
    }

    /// Reads a register. It is the first four bytes of the eight that the RI takes.
    pub(crate) fn read(&self, address: u32) -> Option<u32> {
        let place = address >> 10 & 0x1FF;
        let chip = self.chips.iter().find(|c| c.enabled() && c.place() >> 1 == place >> 1)?;
        let right = chip.strength() >= ENOUGH;
        Some(if right { chip.read(Self::register(address)) } else { 0 })
    }

    /// Writes a register of one chip, or of all of them. `sent` has the bytes that the RI sends.
    pub(crate) fn write(
        &mut self,
        address: u32,
        sent: impl Fn(usize) -> u8,
        late_takes_next: bool,
    ) {
        let register = Self::register(address);
        let place = address >> 10 & 0x1FF;
        let all = address & 0x8_0000 != 0;
        for chip in &mut self.chips {
            let enabled = chip.enabled();
            if all || chip.place() >> 1 == place >> 1 {
                let written = chip.written(register, late_takes_next);
                chip.write(written, chip.sample(&sent));
                if !all {
                    break;
                }
            }
            // Of those that are off, only the first one can be reached by itself
            if !all && !enabled {
                break;
            }
        }
        self.find_places();
    }

    pub(crate) fn state(&mut self, io: &mut forge_state::StateIo) {
        // Their number is the console's, and not in the state
        for chip in &mut self.chips {
            io.io(chip);
        }
        if io.loading() {
            self.find_places();
        }
    }
}

/// The RI's registers that keep what is written, and the errors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ri {
    mode: u32,
    config: u32,
    select: u32,
    refresh: u32,
    latency: u32,
    error: u32,
}
state_struct!(Ri { mode, config, select, refresh, latency, error });

/// An address has no chip (`MissingAck`).
pub(crate) const NO_CHIP: u32 = 1;
/// An address is above 8 MiB.
pub(crate) const OVER: u32 = 4;

impl Ri {
    pub(crate) fn new() -> Self {
        // Both bits that stop clocks are on, and the latency is at its highest
        Self { mode: 0xC, latency: 0xF, ..Self::default() }
    }

    /// Sets `RI_MODE`, `RI_CONFIG`, `RI_SELECT`, `RI_REFRESH`, `RI_LATENCY` and `RI_ERROR`, as our own start leaves them.
    pub(crate) fn set(&mut self, [mode, config, select, refresh, latency, error]: [u32; 6]) {
        *self = Self { mode, config, select, refresh, latency, error };
    }

    pub(crate) fn read(&self, register: u32, channel: &Channel) -> u32 {
        match register {
            0 => self.mode,
            1 => self.config,
            // This mixes bits of others: the RDRAM Interface page
            2 => self.error & 1 | 6 | self.mode & 8 | self.select & 0x10,
            3 => self.select,
            4 => self.refresh,
            5 => self.latency,
            6 => self.error,
            _ => channel.banks(),
        }
    }

    pub(crate) fn write(&mut self, register: u32, value: u32, channel: &mut Channel) {
        match register {
            0 => self.mode = value & 0xF,
            1 => self.config = value & 0x7F,
            2 => {}
            3 => self.select = value & 0xFF,
            4 => self.refresh = value & 0x7F_FFFF,
            5 => self.latency = value & 0xF,
            6 => self.error = 0,
            _ => channel.forget_banks(),
        }
    }

    pub(crate) fn note(&mut self, error: u32) {
        self.error |= error;
    }

    /// A line of the picture begins. If refresh is on, it comes now.
    pub(crate) fn refresh(&mut self, at: u64, channel: &mut Channel) {
        if self.refresh & 1 << 17 != 0 {
            channel.refresh(at, self.refresh & 0xFF, self.refresh >> 8 & 0xFF);
            self.refresh ^= 1 << 16;
        }
    }
}

/// How many pieces of 8 bytes these bytes are in.
fn octbytes(address: u32, bytes: u32) -> u32 {
    ((address & 7) + bytes).div_ceil(8)
}

/// Who uses the memory, and when. **All times are in cycles of the RCP.**
///
/// **Guess: the first one that asks is the first one served.** A transfer of a DMA is long, and others
/// can come between its bursts. So an access during one waits for the end of the burst, and the DMA is not
/// made longer by that: its time is fixed when it starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Channel {
    /// When the last access is done that nothing comes between.
    free: u64,
    /// When the DMA that is there began and ends.
    from: u64,
    until: u64,
    /// The open row of each bank of 1 MiB.
    rows: [u16; 8],
    /// Which banks have an open row, and which were written to since they have it.
    open: u8,
    written: u8,
    /// The VI's next burst, how many are left, what is between them, and where the next one reads.
    picture_at: u64,
    picture_left: u32,
    picture_every: u64,
    picture_address: u32,
}
state_struct!(Channel {
    free,
    from,
    until,
    rows,
    open,
    written,
    picture_at,
    picture_left,
    picture_every,
    picture_address,
});

impl Channel {
    /// What RI_BANK_STATUS has.
    fn banks(&self) -> u32 {
        u32::from(self.written) << 8 | u32::from(self.open)
    }

    fn forget_banks(&mut self) {
        self.open = 0;
        self.written = 0xFF;
    }

    /// Opens the row of an access of at most [`BURST`] bytes in one row, and says how long all of it takes.
    #[inline(always)]
    fn access(&mut self, address: u32, octbytes: u32, write: bool) -> u64 {
        let mut clocks = if write { WRITE_HIT + AFTER_WRITE } else { READ_HIT + AFTER_READ };
        clocks += octbytes * OCTBYTE;
        // The RI has only 8 banks, and takes a row above 8 MiB for an open one (the RDRAM Interface page, in part)
        if address < 8 << 20 {
            let (bank, row) = ((address >> 20) as usize, (address >> 11 & 0x1FF) as u16);
            let bit = 1 << bank;
            if self.open & bit == 0 || self.rows[bank] != row {
                clocks += if self.written & bit == 0 { MISS_CLEAN } else { MISS_DIRTY };
                self.rows[bank] = row;
                self.open |= bit;
                self.written &= !bit;
            }
            if write {
                self.written |= bit;
            }
        }
        u64::from(clocks.div_ceil(4))
    }

    /// One access that nothing comes between. It gives when it is done.
    #[inline(always)]
    fn single(&mut self, at: u64, address: u32, octbytes: u32, write: bool) -> u64 {
        let mut start = at.max(self.free);
        if start < self.until && start >= self.from {
            let burst = u64::from(BURST / 8 * OCTBYTE / 4 + BURST_GAP);
            start = (self.from + (start - self.from).div_ceil(burst) * burst).min(self.until);
        }
        self.free = start + self.access(address, octbytes, write);
        self.free
    }

    /// The VI's bursts up to this time. They come first.
    #[inline(always)]
    pub(crate) fn picture_to(&mut self, at: u64) {
        if self.picture_left > 0 && self.picture_at <= at {
            self.picture_to_slow(at);
        }
    }

    #[cold]
    fn picture_to_slow(&mut self, at: u64) {
        while self.picture_left > 0 && self.picture_at <= at {
            let (when, address) = (self.picture_at, self.picture_address);
            self.single(when, address, BURST / 8, false);
            self.picture_left -= 1;
            self.picture_at += self.picture_every;
            self.picture_address = address.wrapping_add(BURST) & 0xFF_FFFF;
        }
    }

    /// The VI reads a line from here on, in bursts that are spread over it. **Guess:** how it spreads them is not known,
    /// nor how many more lines it reads for its filters, so it is one line.
    pub(crate) fn picture_line(&mut self, at: u64, length: u64, address: u32, bytes: u32) {
        self.picture_to(u64::MAX);
        self.picture_left = bytes.div_ceil(BURST);
        self.picture_at = at;
        self.picture_every = length / u64::from(self.picture_left.max(1));
        self.picture_address = address & 0xFF_FFFF & !(BURST - 1);
    }

    /// An access of the processor, or another short one. It gives when it is done.
    #[inline(always)]
    pub(crate) fn short(&mut self, at: u64, address: u32, bytes: u32, write: bool) -> u64 {
        self.picture_to(at);
        self.single(at, address, octbytes(address, bytes), write)
    }

    /// When a transfer that comes after others can start.
    fn turn(&mut self, at: u64) -> u64 {
        self.picture_to(at);
        at.max(self.free).max(self.until)
    }

    /// A transfer of any length. It gives when it is done.
    pub(crate) fn long(&mut self, at: u64, address: u32, bytes: u32, write: bool) -> u64 {
        let start = self.turn(at);
        let mut end = start;
        let (mut address, mut left) = (address, bytes);
        while left > 0 {
            let now = (BURST - address % BURST).min(left);
            end += self.access(address, octbytes(address, now), write) + u64::from(BURST_GAP);
            address = address.wrapping_add(now);
            left -= now;
        }
        (self.from, self.until) = (start, end);
        end
    }

    /// All chips refresh two rows of each bank. The open rows stay, and are no longer ones that were written to (NEC, 8.2.2).
    fn refresh(&mut self, at: u64, clean: u32, dirty: u32) {
        self.picture_to(at);
        let delay = if self.written & self.open == 0 { clean } else { dirty };
        self.free = at.max(self.free) + u64::from(delay);
        self.written &= !self.open;
    }

    /// Whether it can be like this at this time.
    pub(crate) fn is_sane(&self, now: u64) -> bool {
        // A transfer has at most 16 MiB, and so does what waits for it
        let last = now + (1 << 32);
        self.free <= last
            && self.from <= self.until
            && self.until <= last
            && self.rows.iter().all(|&row| row < 0x200)
            && self.picture_left <= 0x1000
            && self.picture_at <= last
            && self.picture_every <= last
            && self.picture_address <= 0xFF_FFFF
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the RI sends for one word, or again and again.
    fn send(value: u32, length: usize) -> impl Fn(usize) -> u8 {
        move |i| if i < length { value.to_be_bytes()[i % 4] } else { 0 }
    }

    const ALL: u32 = 0x8_0000;
    /// The place to which chips are moved while one after the other is set up.
    const AWAY: u32 = 32 << 10;

    /// The steps that n64brew's RDRAM page lists, as far as they are about chips.
    fn find_chips(chips: &mut Chips) -> u32 {
        // Delay needs its halves the wrong way round, for 16 bytes
        chips.write(ALL | DELAY << 2, send(0x1808_2838, 16), false);
        chips.write(ALL | REF_ROW << 2, send(0, 8), false);
        chips.write(ALL | DEVICE_ID << 2, send(0x8000_0000, 8), false);
        let mut found = 0;
        for at in 0..8 {
            chips.write(AWAY | DEVICE_ID << 2, send(at << 27, 8), false);
            let here = (at * 2) << 10;
            let mode = |auto: u32, steps: u32| auto << 31 | 0x4600_0000 | spread(63 - steps);
            let works = (0..64).find(|&steps| {
                chips.write(here | MODE << 2, send(mode(0, steps), 8), false);
                chips.find(at * CHIP) == Some((at * CHIP, true))
            });
            let Some(works) = works else { break };
            let wanted = works * 22 / 10;
            let off = |steps| {
                let mut chips = chips.clone();
                chips.write(here | MODE << 2, send(mode(1, steps), 8), false);
                current(chips.read(here | MODE << 2).unwrap()).abs_diff(wanted)
            };
            let best = (0..64).min_by_key(|&steps| off(steps)).unwrap();
            assert!(best > 0 && off(best) <= 1);
            chips.write(here | MODE << 2, send(mode(1, best), 8), false);
            assert_eq!(chips.read(here | DEVICE_TYPE << 2), Some(TYPE));
            assert_eq!(chips.read(here | MANUFACTURER << 2), Some(NEC));
            found += 1;
        }
        found
    }

    #[test]
    fn the_usual_steps_find_each_chip_and_put_it_into_its_place() {
        for count in [2, 4] {
            let mut chips = Chips::new(count * CHIP);
            assert!(!chips.straight());
            assert_eq!(chips.find(0), None);
            assert_eq!(find_chips(&mut chips), count);
            assert!(chips.straight());
            assert_eq!(chips.find(count * CHIP), None);
            assert_eq!(chips.find(CHIP + 5), Some((CHIP + 5, true)));
        }
    }

    #[test]
    fn with_the_guess_a_late_write_reaches_the_next_register_and_only_while_delay_is_late() {
        let mut chips = Chips::new(2 * CHIP);
        // The page's step 5b: a repeated write of 16 bytes to A3F80004
        chips.write(ALL | DEVICE_ID << 2, send(0x1808_2838, 16), true);
        assert!(chips.chips.iter().all(|chip| chip.delay & DELAY_WRITABLE == 0x2838_1808));
        assert!(chips.chips.iter().all(|chip| chip.id == 0));
        // Now on time, a write to DeviceId is one
        chips.write(ALL | DEVICE_ID << 2, send(0x8000_0000, 8), true);
        assert!(chips.chips.iter().all(|chip| chip.id == 0x8000_0000));
        // Without the guess, the same first write goes to DeviceId and Delay stays late
        let mut chips = Chips::new(2 * CHIP);
        chips.write(ALL | DEVICE_ID << 2, send(0x1808_2838, 16), false);
        assert!(chips.chips.iter().all(|chip| chip.first() == 6 && chip.id != 0));
    }

    /// DeviceId's value for an id, by the bits of the RDRAM page's table, and not by `Device::place`.
    fn id_value(id: u32) -> u32 {
        // IdField[25:20] in bits 31 to 26, [26] in bit 23, [34:27] in bits 15 to 8, and [35] in bit 7
        (id & 0x3F) << 26 | (id >> 6 & 1) << 23 | (id >> 7 & 0xFF) << 8 | (id >> 15 & 1) << 7
    }

    #[test]
    fn a_chip_s_id_from_device_id_is_the_one_that_the_ri_s_addresses_of_registers_and_memory_reach()
    {
        for id in (0..64).step_by(2).chain([0x80, 0x1000, 0xFFFE]) {
            let mut chips = Chips::new(4 * CHIP);
            chips.write(ALL | DELAY << 2, send(0x1808_2838, 16), false);
            // All of them to the id, and then the register at that id. The RI's page: bits 10 and up of the address are
            // bits 35 to 20 of its id, and 0x808 is Delay of the chip with id 2
            chips.write(ALL | DEVICE_ID << 2, send(id_value(id), 8), false);
            let registers = 0x03F0_0000 | (id & 0x1FF) << 10;
            let reached = if id < 0x200 {
                chips.target(registers | MODE << 2, true)
            } else {
                crate::Chip::Nobody
            };
            assert_eq!(
                reached,
                if id < 0x200 { crate::Chip::One(0) } else { crate::Chip::Nobody },
                "{id:#x}"
            );
            chips.write(registers | MODE << 2, send(0x4600_0000, 8), false);
            // Its memory is at its MiB: below 64 MiB, ids of 2 MiB chips are even
            let found = chips.find(id << 20);
            assert_eq!(found.map(|(place, _)| place), (id < 64).then_some(0), "{id:#x}");
        }
        assert_eq!(id_value(2), 2 << 26);
        let mut chips = Chips::new(4 * CHIP);
        chips.write(ALL | DELAY << 2, send(0x1808_2838, 16), false);
        chips.write(DEVICE_ID << 2, send(id_value(2), 8), false);
        assert_eq!(chips.target(0x03F0_0808, true), crate::Chip::One(0));
    }

    #[test]
    fn delay_is_only_set_by_a_write_that_is_repeated() {
        let mut chips = Chips::new(2 * CHIP);
        chips.write(ALL | DELAY << 2, send(0x2838_1808, 8), false);
        assert_ne!(chips.chips[0].delay & DELAY_WRITABLE, 0x2838_1808);
        let mut chips = Chips::new(2 * CHIP);
        chips.write(ALL | DELAY << 2, send(0x1808_2838, 16), false);
        assert!(chips.chips.iter().all(|chip| chip.delay & DELAY_WRITABLE == 0x2838_1808));
    }

    #[test]
    fn only_the_first_chip_that_is_off_can_be_reached_by_itself() {
        let mut chips = Chips::new(2 * CHIP);
        chips.write(ALL | DELAY << 2, send(0x1808_2838, 16), false);
        chips.write(DEVICE_ID << 2, send(1 << 27, 8), false);
        assert_eq!([chips.chips[0].id, chips.chips[1].id], [1 << 27, 0]);
    }

    #[test]
    fn a_number_of_current_is_spread_over_the_register_and_put_together_again() {
        for steps in 0..64 {
            assert_eq!(current(spread(steps)), steps);
        }
        assert_eq!(spread(63), 0x00C0_C0C0);
    }

    #[test]
    fn rows_cost_what_the_data_sheet_says() {
        let mut channel = Channel::default();
        let mut time =
            |address, bytes, write| channel.access(address, octbytes(address, bytes), write);
        // Nothing is open, then the same row, then another one that nothing was written to
        assert_eq!(time(0, 8, false), u64::from((22 + 10 + 2 + 4u32).div_ceil(4)));
        assert_eq!(time(8, 8, false), u64::from((10 + 2 + 4u32).div_ceil(4)));
        assert_eq!(time(0x800, 8, true), u64::from((22 + 4 + 4 + 4u32).div_ceil(4)));
        // The row was written to, so it is written back first
        assert_eq!(time(0, 16, false), u64::from((30 + 10 + 2 + 8u32).div_ceil(4)));
        // Another bank has its own row
        assert_eq!(time(1 << 20, 8, false), u64::from((22 + 10 + 2 + 4u32).div_ceil(4)));
        assert_eq!(channel.banks(), 0b11);
    }

    #[test]
    fn a_short_access_waits_for_at_most_one_burst_of_a_transfer() {
        let mut channel = Channel::default();
        let end = channel.long(100, 0, 4096, true);
        assert!(end > 600);
        for at in 100..end {
            let mut channel = channel.clone();
            let done = channel.short(at, 0x10_0000, 8, false);
            assert!(done > at && done <= at + 17 + 10, "{at} {done}");
        }
        // But the next transfer waits for all of it
        assert!(channel.long(101, 0, 8, true) > end);
    }

    #[test]
    fn the_picture_is_read_at_the_same_times_however_late_it_is_looked_at() {
        let mut late = Channel::default();
        late.picture_line(10, 4000, 0x1234, 640);
        let mut early = late.clone();
        for at in (0..4000).step_by(7) {
            early.picture_to(at);
        }
        late.picture_to(4000);
        assert_eq!(early, late);
        assert_eq!(late.picture_left, 0);
    }

    #[test]
    fn a_refresh_waits_longer_after_a_write_and_keeps_the_rows() {
        let mut channel = Channel::default();
        let mut ri = Ri::new();
        ri.write(4, 0x63634, &mut channel);
        channel.short(0, 0, 8, true);
        ri.refresh(1000, &mut channel);
        assert_eq!((channel.free, channel.open, channel.written), (1054, 1, 0));
        ri.refresh(2000, &mut channel);
        assert_eq!(channel.free, 2052);
        // The bank of the refresh changes each time
        assert_eq!(ri.read(4, &channel) & 0x1_0000, 0);
        ri.refresh(3000, &mut channel);
        assert_eq!(ri.read(4, &channel) & 0x1_0000, 0x1_0000);
    }
}
