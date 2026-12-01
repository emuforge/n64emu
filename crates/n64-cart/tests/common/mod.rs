//! What the tests share: a game of our own, and numbers that look random and are the same each time.
#![allow(dead_code)]

use std::sync::Arc;

use forge_state::{StateIo, Stateful};
use n64_cart::{Cart, FlashChip, Parallel, Rom};

pub const SAVES: u32 = 0x0800_0000;
pub const REGISTER: u32 = 0x0801_0000;
pub const CHIPS: [FlashChip; 2] = [FlashChip::Mx29L1100, FlashChip::Mn63F8Mpn];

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

/// A file in the console's order, of our own bytes: the usual first bytes, a boot address, and a pattern.
pub fn file(size: usize) -> Vec<u8> {
    let mut file: Vec<u8> = (0..size).map(|n| (n * 7 + n / 256 * 3) as u8).collect();
    file[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    file[8..12].copy_from_slice(&[0x80, 0x00, 0x04, 0x00]);
    file[0x34..0x40].fill(0);
    file
}

pub fn cart(parallel: Parallel, chip: FlashChip) -> Cart {
    let mut cart = Cart::new(Arc::new(Rom::from_file(file(0x2000)).unwrap()));
    cart.power_on(parallel, chip);
    cart
}

pub fn state(cart: &Cart) -> Vec<u8> {
    let mut io = StateIo::save();
    cart.clone().state(&mut io);
    io.into_bytes()
}

pub fn command(cart: &mut Cart, at: u64, word: u32) {
    cart.write(at, REGISTER, 0, &word.to_be_bytes());
}

pub fn read<const N: usize>(cart: &mut Cart, at: u64, address: u32) -> [u8; N] {
    let mut data = [0x55; N];
    cart.read(at, address, 0, &mut data);
    data
}

/// Erases a sector and programs its first page with this, and waits for both. It returns the time.
pub fn program(cart: &mut Cart, mut at: u64, page: u32, data: &[u8; 128]) -> u64 {
    command(cart, at, 0x4B00_0000 | page);
    command(cart, at, 0x7800_0000);
    at += 20_000_000;
    command(cart, at, 0xB400_0000);
    cart.write(at, SAVES, 0, data);
    command(cart, at, 0xA500_0000 | page);
    at += 1_000_000;
    command(cart, at, 0xF000_0000);
    at
}
