//! The cartridge's clock, from n64brew's Joybus Protocol page.
//!
//! **The computer's clock is never asked.** The player's time is an input when the console is turned on, and from then
//! on the clock goes on with the console's own time. What is not from that page is a guess, and says so.

use forge_state::{state_enum, state_struct};

use crate::{Counts, HZ, Reply};

/// The player's date and time: seconds since the start of 1970, **in local time and not in UTC.** Any number is
/// taken: the clock has 200 years, 1900 to 2099, and goes around in them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocalTime(pub i64);

/// Whether the cartridge has a clock, when it is turned on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClockSetup {
    /// Not known. It answers when a game asks for it, and only for that. So a game that checks that there is no clock
    /// could notice. Anything else on that channel is as if it had none, until a game asked for it once.
    #[default]
    Auto,
    /// None.
    Nothing,
    /// It has one.
    Present,
}
state_enum!(ClockSetup { Auto, Nothing, Present });

const DAY: i64 = 86_400;
/// The days from 1900 to 2099: 200 years, with 49 leap days, as 1900 has none.
const DAYS: i64 = 200 * 365 + 49;
const PERIOD: i64 = DAYS * DAY;
/// The start of 1970, in seconds since the start of 1900: 70 years with 17 leap days.
const UNIX: i64 = (70 * 365 + 17) * DAY;
/// 2000-01-01, 00:00:00. It is for when nobody ever gave a time.
const DEFAULT: i64 = UNIX + 946_684_800;

const fn days_in(year: i64, month: i64) -> i64 {
    match month {
        2 => 28 + (year % 4 == 0 && year != 1900) as i64,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

const fn to_bcd(value: i64) -> u8 {
    (value / 10 * 16 + value % 10) as u8
}

const fn from_bcd(byte: u8) -> i64 {
    (byte >> 4) as i64 * 10 + (byte & 15) as i64
}

/// Seconds since 1900, from the 8 bytes of a game. **A value that is out of its range is brought into it** (a guess).
fn to_seconds(bytes: [u8; 8]) -> i64 {
    let year = 1900 + i64::from(bytes[7] & 1) * 100 + from_bcd(bytes[6]) % 100;
    let month = from_bcd(bytes[5]).clamp(1, 12);
    let day = from_bcd(bytes[3]).clamp(1, days_in(year, month));
    let mut days = day - 1;
    days += (1900..year).map(|y| (1..=12).map(|m| days_in(y, m)).sum::<i64>()).sum::<i64>();
    days += (1..month).map(|m| days_in(year, m)).sum::<i64>();
    let hour = from_bcd(bytes[2] & 0x7F) % 24;
    days * DAY + hour * 3600 + from_bcd(bytes[1]) % 60 * 60 + from_bcd(bytes[0]) % 60
}

/// The day of the week of a date, with 0 for Sunday. The first day of 1900 was a Monday.
const fn weekday(seconds: i64) -> i64 {
    (seconds / DAY + 1) % 7
}

/// The 8 bytes for a game, with the day of the week moved by `shift`.
const fn to_bytes(seconds: i64, shift: u8) -> [u8; 8] {
    let (mut days, time) = (seconds / DAY, seconds % DAY);
    let (mut year, mut month) = (1900, 1);
    while days >= days_in(year, month) {
        days -= days_in(year, month);
        month += 1;
        if month > 12 {
            (year, month) = (year + 1, 1);
        }
    }
    [
        to_bcd(time % 60),
        to_bcd(time / 60 % 60),
        to_bcd(time / 3600) | 0x80,
        to_bcd(days + 1),
        to_bcd((weekday(seconds) + shift as i64) % 7),
        to_bcd(month),
        to_bcd(year % 100),
        ((year - 1900) / 100) as u8,
    ]
}

/// What is kept when the console is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kept {
    /// A game asked for the clock.
    pub used: bool,
    /// The bytes 0, 1, 4 and 5 of the control block. The first says what is protected, and the second whether it is stopped.
    control: [u8; 4],
    memory: [u8; 8],
    /// **How far it is ahead of the player's time,** in seconds. So it goes on while the console is off.
    offset: i64,
    /// The time at which it was stopped, if it is.
    stopped: i64,
    /// How far its day of the week is ahead of the date's. The game sets it by itself.
    shift: u8,
    /// The player's time when this was last taken. It is for when the player's time is missing.
    player: i64,
}
state_struct!(Kept { used, control, memory, offset, stopped, shift, player });

impl Default for Kept {
    /// A clock that goes on with the player's time, and is protected. Both are guesses.
    fn default() -> Self {
        Self {
            used: false,
            control: [3, 0, 0, 0],
            memory: [0; 8],
            offset: 0,
            stopped: DEFAULT,
            shift: 0,
            player: DEFAULT,
        }
    }
}

impl Kept {
    const fn is_stopped(&self) -> bool {
        self.control[1] & 6 != 0
    }

    /// Brings numbers from a file into their ranges. They are never refused, so no save is lost for them.
    pub const fn check(&mut self) {
        self.offset = self.offset.rem_euclid(PERIOD);
        self.stopped = self.stopped.rem_euclid(PERIOD);
        self.player = self.player.rem_euclid(PERIOD);
        self.shift %= 7;
        self.mask();
    }

    /// Takes away the bits that always read as 0.
    const fn mask(&mut self) {
        let [protect, stop, first, second] = self.control;
        self.control = [protect & 3, stop & 0x86, first & 0x7F, second & 0x3F];
    }
}

/// The clock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Clock {
    setup: ClockSetup,
    pub kept: Kept,
    /// The player's time when the console was turned on.
    start: i64,
    /// What the clock had at `since`, when it goes.
    base: i64,
    since: u64,
}
state_struct!(Clock { setup, kept, start, base, since });

const fn seconds(cycles: u64) -> i64 {
    (cycles / HZ) as i64
}

impl Clock {
    /// Turns the console on. Without the player's time, their time goes on from where it was when the clock was last kept.
    pub const fn power_on(&mut self, setup: ClockSetup, time: Option<LocalTime>) {
        self.kept.check();
        self.setup = setup;
        self.start = match time {
            Some(LocalTime(time)) => (time.rem_euclid(PERIOD) + UNIX) % PERIOD,
            None => self.kept.player,
        };
        self.base = (self.start + self.kept.offset) % PERIOD;
        self.since = 0;
    }

    /// Whether a game would find something on the channel because of it.
    pub fn is_there(&self) -> bool {
        self.setup == ClockSetup::Present || self.setup == ClockSetup::Auto && self.kept.used
    }

    /// What has to be kept.
    pub const fn keep(&self, at: u64) -> Kept {
        Kept { player: self.player(at), ..self.kept }
    }

    /// Brings numbers from a state into their ranges.
    pub const fn check(&mut self) {
        self.kept.check();
        self.start = self.start.rem_euclid(PERIOD);
        self.base = self.base.rem_euclid(PERIOD);
    }

    const fn player(&self, at: u64) -> i64 {
        (self.start + seconds(at)) % PERIOD
    }

    const fn now(&self, at: u64) -> i64 {
        if self.kept.is_stopped() {
            self.kept.stopped
        } else {
            (self.base + seconds(at.saturating_sub(self.since))) % PERIOD
        }
    }

    /// Sets it. Its second begins now (a guess).
    const fn set(&mut self, at: u64, time: i64) {
        if self.kept.is_stopped() {
            self.kept.stopped = time;
        } else {
            self.base = time;
            self.since = at;
            self.kept.offset = (time - self.player(at)).rem_euclid(PERIOD);
        }
    }

    const fn status(&self) -> u8 {
        if self.kept.is_stopped() { 0x80 } else { 0 }
    }

    /// Answers a command, if it is one for the clock. The second value says that what has to be kept changed.
    pub fn answer(&mut self, at: u64, sent: &[u8], counts: &mut Counts) -> Option<(Reply, bool)> {
        if self.setup == ClockSetup::Nothing {
            return None;
        }
        let before = self.kept;
        let mut reply = [0; 9];
        let reply = match *sent {
            [0x06, ..] => Reply::new(&[0, 0x10, self.status()]),
            [0x07, block, ..] => {
                let [protect, stop, first, second] = self.kept.control;
                let data = match block & 3 {
                    0 => [protect, stop, 0, 0, first, second, 0, 0],
                    1 => self.kept.memory,
                    2 => to_bytes(self.now(at), self.kept.shift),
                    _ => [0; 8],
                };
                reply[..8].copy_from_slice(&data);
                reply[8] = self.status();
                Reply::new(&reply)
            }
            [0x08, block, ref data @ ..] if data.len() >= 8 => {
                let mut bytes = [0; 8];
                bytes.copy_from_slice(&data[..8]);
                self.write(at, block & 3, bytes);
                Reply::new(&[self.status()])
            }
            _ => return None,
        };
        counts.clock_commands += 1;
        self.kept.used = true;
        Some((reply, self.kept != before))
    }

    /// Writes a block at once. The page tells games to wait 20 ms, and not what happens if they do not.
    fn write(&mut self, at: u64, block: u8, bytes: [u8; 8]) {
        match block {
            0 => {
                let now = self.now(at);
                self.kept.control = [bytes[0], bytes[1], bytes[4], bytes[5]];
                self.kept.mask();
                // The time goes on from where it stopped, or stops where it is.
                self.set(at, now);
            }
            1 if self.kept.control[0] & 1 == 0 => self.kept.memory = bytes,
            // A guess: the time can also be set while it goes.
            2 if self.kept.control[0] & 2 == 0 => {
                let time = to_seconds(bytes);
                self.kept.shift = (from_bcd(bytes[4]) - weekday(time)).rem_euclid(7) as u8;
                self.set(at, time);
            }
            _ => {}
        }
    }
}
