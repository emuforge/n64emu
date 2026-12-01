//! What the tests share: frames, and numbers that look random and are the same each time.
#![allow(dead_code)]

use forge_state::{StateIo, Stateful};
use n64_pif::{
    ClockSetup, Eeprom, LocalTime, NoPads, Outside, Pad, Pif, PowerOn, address_checksum,
};

pub const RAM: u32 = 0x1FC0_07C0;
pub const COMMAND: u32 = 0x1FC0_07FC;

/// xorshift64, so that each run has the same numbers.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    pub fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u64) as usize]
    }
}

/// Someone who counts how often each pad is asked for.
#[derive(Default)]
pub struct Asked(pub Vec<usize>, pub Pad);

impl Outside for Asked {
    fn pad(&mut self, port: usize) -> Pad {
        self.0.push(port);
        self.1
    }
}

/// A console that is on, whose game ended the boot.
pub fn pif(eeprom: Eeprom, clock: ClockSetup) -> Pif {
    let mut pif = Pif::new();
    pif.power_on(PowerOn { eeprom, clock, time: Some(LocalTime(0)), ..PowerOn::default() });
    end_boot(&mut pif, 0);
    pif
}

pub fn end_boot(pif: &mut Pif, at: u64) {
    pif.write_word(at, COMMAND, 8);
    assert!(pif.boot_ended());
}

/// The bytes of a frame, with this command byte.
pub fn block(frame: &[u8], command: u8) -> [u8; 64] {
    let mut data = [0; 64];
    data[..frame.len()].copy_from_slice(frame);
    data[63] = command;
    data
}

/// Writes a frame and runs it.
pub fn run(pif: &mut Pif, at: u64, frame: &[u8], outside: &mut impl Outside) -> ([u8; 64], u64) {
    pif.write_block(at, RAM, &block(frame, 1));
    let block = pif.read_block(at, RAM, outside);
    (block.data, block.wait)
}

/// One exchange on a channel: what came back, and the two error bits.
pub fn ask(pif: &mut Pif, at: u64, channel: usize, sent: &[u8], size: usize) -> (Vec<u8>, u8) {
    let mut frame = vec![0; channel];
    frame.extend([sent.len() as u8, size as u8]);
    frame.extend(sent);
    let start = frame.len();
    frame.extend(vec![0xEE; size]);
    frame.push(0xFE);
    let (data, _) = run(pif, at, &frame, &mut NoPads);
    (data[start..start + size].to_vec(), data[channel + 1] & 0xC0)
}

pub fn with_checksum(address: u16) -> [u8; 2] {
    (address | u16::from(address_checksum(address))).to_be_bytes()
}

pub fn read_pak(pif: &mut Pif, port: usize, address: u16) -> ([u8; 32], u8) {
    let [high, low] = with_checksum(address);
    let (data, error) = ask(pif, 0, port, &[2, high, low], 33);
    assert_eq!(error, 0);
    (data[..32].try_into().unwrap(), data[32])
}

pub fn write_pak(pif: &mut Pif, port: usize, address: u16, data: &[u8; 32]) -> u8 {
    let [high, low] = with_checksum(address);
    // With a pak's write, only the first channels fit in front of it.
    let (reply, error) = ask(pif, 0, port, &[&[3, high, low][..], data].concat(), 1);
    assert_eq!(error, 0);
    reply[0]
}

pub fn state(pif: &Pif) -> Vec<u8> {
    let mut io = StateIo::save();
    pif.clone().state(&mut io);
    io.into_bytes()
}

pub fn load(pif: &mut Pif, state: Vec<u8>) -> Result<(), String> {
    let mut io = StateIo::load(state);
    pif.state(&mut io);
    io.failed().map_or(Ok(()), |why| Err(why.into()))
}
