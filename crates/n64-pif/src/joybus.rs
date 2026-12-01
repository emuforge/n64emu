//! The joybus frame in the PIF's RAM: how it is taken apart, what runs when it is read, and how long that takes.
//!
//! It is from n64brew's PIF-NUS page ("Joybus frame"), which rests in part on the PIF's own program. The times are from there and from
//! its Joybus Protocol page. `docs/hw/controllers-and-pif.md` lists what is a guess.

use crate::{Outside, Pif, RAM};

/// How many channels there are: four controllers, and the cartridge.
pub const CHANNELS: usize = 5;
const CARTRIDGE: usize = 4;
/// A frame ends before the command byte. **A guess:** the page says that what does not fit in the RAM is ignored.
const END: usize = RAM - 1;

/// What a channel does when the RAM is read. Any other value is where its exchange starts in the RAM.
pub const NOTHING: u8 = 0xFF;
const RESET: u8 = 0xFE;

/// The two bits that the PIF puts into a channel's RX byte.
const NO_DEVICE: u8 = 0x80;
const TIMEOUT: u8 = 0x40;

/// Times on the joybus, in ns. A bit takes 4 us, and the console's stop bit 3 us. The device's stop bit takes 4 us.
const BYTE: u64 = 8 * 4_000;
const CONSOLE_STOP: u64 = 3_000;
const DEVICE_STOP: u64 = 4_000;
/// What the PIF waits between the two, without and with bit 2 of the command byte. The page says "about" for both.
const GAP: u64 = 7_000;
const LONG_GAP: u64 = 520_000;
/// The reset signal.
const RESET_SIGNAL: u64 = 1_000_000;
/// **A guess:** how long the PIF waits for a byte that does not come. No page says it. A pak's command has to be answered within about this.
const WAIT: u64 = 62_500;

/// Whole cycles of 16 ns, rounded up.
const fn cycles(ns: u64) -> u64 {
    ns.div_ceil(16)
}

/// What a device answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// There is no device.
    NoDevice,
    /// There is one, but it does not answer.
    Silent,
    /// These bytes, and how many there are.
    Data([u8; 33], u8),
}

impl Reply {
    /// At most 33 bytes.
    pub fn new(bytes: &[u8]) -> Self {
        let mut data = [0; 33];
        let count = bytes.len().min(data.len());
        data[..count].copy_from_slice(&bytes[..count]);
        Self::Data(data, count as u8)
    }
}

/// Takes a frame apart. Nothing is sent yet.
pub fn parse(ram: &[u8; RAM]) -> [u8; CHANNELS] {
    let mut channels = [NOTHING; CHANNELS];
    let (mut at, mut channel) = (0, 0);
    while at < END && channel < CHANNELS {
        match ram[at] {
            0xFF => {
                at += 1;
                continue;
            }
            0xFE => break,
            0x00 => at += 1,
            0xFD => {
                channels[channel] = RESET;
                at += 1;
            }
            sent => {
                // The RX byte has to be there too. Of both, the upper two bits are no part of the size.
                let size = |byte: u8| usize::from(byte & 0x3F);
                let end = at + 2 + size(sent) + size(ram[at + 1]);
                if at + 1 >= END || end > END {
                    break;
                }
                channels[channel] = at as u8;
                at = end;
            }
        }
        channel += 1;
    }
    channels
}

/// Runs each channel, from the last one to the first, and says how many cycles that takes.
pub fn run(pif: &mut Pif, at: u64, outside: &mut impl Outside) -> u64 {
    let mut time = 0;
    for channel in (0..CHANNELS).rev() {
        match pif.channels[channel] {
            NOTHING => {}
            RESET => time += reset(pif),
            start => {
                time += exchange(pif, at.saturating_add(cycles(time)), channel, start, outside)
            }
        }
    }
    cycles(time)
}

/// The reset signal. What devices do then is not known, so they do nothing (a guess).
const fn reset(pif: &mut Pif) -> u64 {
    pif.counts.joybus_resets += 1;
    RESET_SIGNAL
}

/// One channel's exchange. It returns its time in ns.
fn exchange(pif: &mut Pif, at: u64, channel: usize, start: u8, outside: &mut impl Outside) -> u64 {
    // The sizes are read again here, as the bits beside them are. The game can have changed them since the
    // frame was taken apart. If it no longer fits, nothing happens (a guess).
    let start = usize::from(start);
    let (Some(&tx), Some(&rx)) = (pif.ram.get(start), pif.ram.get(start + 1)) else {
        return 0;
    };
    // The order is a guess: a reset wins over a skip. FDh, which has both bits, is a reset too.
    if tx & 0x40 != 0 {
        return reset(pif);
    }
    if tx & 0x80 != 0 {
        return 0;
    }
    let (tx, rx) = (usize::from(tx), usize::from(rx & 0x3F));
    let answer_at = start + 2 + tx;
    if answer_at + rx > END {
        pif.counts.frames_changed += 1;
        return 0;
    }
    let mut sent = [0; RAM];
    sent[..tx].copy_from_slice(&pif.ram[start + 2..answer_at]);

    let flags = pif.ram[END] >> 2 & 3;
    pif.counts.joybus_flags += u64::from(flags & 1 != 0);
    // With both bits, there is no stop bit. A guess: devices answer all the same.
    let mut time = tx as u64 * BYTE + if flags == 3 { 0 } else { CONSOLE_STOP };
    time += if flags & 1 != 0 { LONG_GAP } else { GAP };

    let reply = device(pif, at.saturating_add(cycles(time)), channel, &sent[..tx], outside);
    let mut error = 0;
    match reply {
        // Nobody can tell if the game reads nothing (a guess).
        _ if rx == 0 => {}
        Reply::NoDevice => {
            error = NO_DEVICE;
            time += WAIT;
        }
        Reply::Silent => {
            error = TIMEOUT;
            time += WAIT;
        }
        Reply::Data(data, count) => {
            // Those that came are there, also when there are too few (a guess). What is too much is not read.
            let count = usize::from(count).min(data.len()).min(rx);
            pif.ram[answer_at..answer_at + count].copy_from_slice(&data[..count]);
            time += count as u64 * BYTE;
            if count < rx {
                error = TIMEOUT;
                time += WAIT;
            } else {
                time += DEVICE_STOP;
            }
        }
    }
    pif.ram[start + 1] = rx as u8 | error;
    time
}

/// Gives a command to what is on the channel.
fn device(
    pif: &mut Pif,
    at: u64,
    channel: usize,
    sent: &[u8],
    outside: &mut impl Outside,
) -> Reply {
    let Pif { ports, eeprom, clock, counts, changes, .. } = pif;
    if let Some(port) = ports.get_mut(channel) {
        return port.answer(sent, counts, || outside.pad(channel));
    }
    debug_assert_eq!(channel, CARTRIDGE);
    // The clock does not answer 00h. It is a guess that it does not answer FFh either.
    let (reply, changed) = match clock.answer(at, sent, counts) {
        Some(answer) => answer,
        None if eeprom.is_there() => eeprom.answer(at, sent, counts),
        None if clock.is_there() => (Reply::Silent, false),
        None => (Reply::NoDevice, false),
    };
    *changes += u64::from(changed);
    reply
}
