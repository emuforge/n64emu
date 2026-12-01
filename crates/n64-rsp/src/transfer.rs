// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/interpreter-vpu.cpp (the loads and stores of the vector unit).
//
// Copyright (c) 2004-2025 ares team, Near et al
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, as functions of memory,
// registers and an address. Instructions that only differ in their size or shift share one.

//! The vector unit's loads and stores. Each one is a function of DMEM, an address in bytes, a
//! register and the element field (0 to 15), which is a byte of the register here.
//!
//! Every byte's address wraps within DMEM by itself, so nothing has to be aligned.

use crate::vector::Lanes;

/// The 4 KB that a program works with, in the order of the console's addresses.
pub type Memory = [u8; 4096];

/// Reads a byte.
#[inline(always)]
pub(crate) fn read(dmem: &Memory, address: u32) -> u8 {
    dmem[address as usize & 0xfff]
}

/// Writes a byte.
#[inline(always)]
pub(crate) fn write(dmem: &mut Memory, address: u32, value: u8) {
    dmem[address as usize & 0xfff] = value;
}

/// Loads bytes from an address on into a register, from byte `start` to the one before `end`.
#[inline(always)]
fn load(vt: &mut Lanes, dmem: &Memory, address: u32, start: u32, end: u32) {
    let mut bytes = vt.to_bytes();
    for (n, byte) in (start..end.min(16)).enumerate() {
        bytes[byte as usize & 15] = read(dmem, address.wrapping_add(n as u32));
    }
    *vt = Lanes::from_bytes(bytes);
}

/// Stores as many bytes as it is told, from byte `start` of a register on. After byte 15 comes byte 0.
#[inline(always)]
fn store(vt: &Lanes, dmem: &mut Memory, address: u32, start: u32, count: u32) {
    let bytes = vt.to_bytes();
    for n in 0..count {
        write(dmem, address.wrapping_add(n), bytes[(start + n) as usize & 15]);
    }
}

/// LBV, LSV, LLV and LDV: 1, 2, 4 or 8 bytes, and fewer at the register's end.
#[inline(always)]
pub fn load_bytes<const COUNT: u32>(vt: &mut Lanes, dmem: &Memory, address: u32, e: u32) {
    let e = e & 15;
    load(vt, dmem, address, e, e + COUNT);
}

/// LQV: up to the next address that is a multiple of 16.
#[inline(always)]
pub fn lqv(vt: &mut Lanes, dmem: &Memory, address: u32, e: u32) {
    let e = e & 15;
    load(vt, dmem, address, e, 16 + e - (address & 15));
}

/// LRV: the bytes before the address, into the register's end.
pub fn lrv(vt: &mut Lanes, dmem: &Memory, address: u32, e: u32) {
    let e = e & 15;
    load(vt, dmem, address & !15, 16 + e - (address & 15), 16);
}

/// LPV and LUV: one byte for each lane, shifted up by 8 or 7. LHV takes every second byte.
pub fn load_packed<const STEP: u32, const SHIFT: u32>(
    vt: &mut Lanes,
    dmem: &Memory,
    address: u32,
    e: u32,
) {
    let e = e & 15;
    let first = (address & 7).wrapping_sub(e);
    let base = address & !7;
    for (n, lane) in vt.0.iter_mut().enumerate() {
        let offset = first.wrapping_add(n as u32 * STEP) & 15;
        *lane = u16::from(read(dmem, base.wrapping_add(offset))) << SHIFT;
    }
}

/// LFV: every fourth byte, for half of the register.
pub fn lfv(vt: &mut Lanes, dmem: &Memory, address: u32, e: u32) {
    let e = e & 15;
    let first = (address & 7).wrapping_sub(e);
    let base = address & !7;
    let mut lanes = [0; 8];
    for (n, lane) in lanes.iter_mut().enumerate() {
        // Lanes 4 to 7 start 8 bytes later than lane 0.
        let offset = n as u32 % 4 * 4 + n as u32 / 4 * 8;
        let offset = first.wrapping_add(offset) & 15;
        *lane = u16::from(read(dmem, base.wrapping_add(offset))) << 7;
    }
    let new = Lanes(lanes).to_bytes();
    let mut bytes = vt.to_bytes();
    let start = e as usize & 15;
    let end = (start + 8).min(16);
    bytes[start..end].copy_from_slice(&new[start..end]);
    *vt = Lanes::from_bytes(bytes);
}

/// LTV: one lane of each of eight registers, from 16 bytes that wrap around.
pub fn ltv(r: &mut [Lanes; 32], vt: usize, dmem: &Memory, address: u32, e: u32) {
    let e = e & 15;
    let base = address & !7;
    let first = e + (address & 8);
    #[allow(clippy::needless_range_loop, reason = "each lane is in another register")]
    for n in 0..8 {
        let register = vt & 0x18 | (e as usize / 2 + n) & 7;
        let byte = |k| read(dmem, base.wrapping_add((first + 2 * n as u32 + k) & 15));
        r[register & 31].0[n] = u16::from_be_bytes([byte(0), byte(1)]);
    }
}

/// SBV, SSV, SLV and SDV: 1, 2, 4 or 8 bytes.
#[inline(always)]
pub fn store_bytes<const COUNT: u32>(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 15;
    store(vt, dmem, address, e, COUNT);
}

/// SQV: up to the next address that is a multiple of 16.
#[inline(always)]
pub fn sqv(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 15;
    store(vt, dmem, address, e, 16 - (address & 15));
}

/// SRV: the register's end, to the bytes before the address.
pub fn srv(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 15;
    let count = address & 15;
    store(vt, dmem, address & !15, e + 16 - count, count);
}

/// SPV and SUV: one byte for each lane. The upper eight bits for elements 0 to 7, and bits 7 to 14 for
/// 8 to 15. SUV has it the other way round.
pub fn store_packed<const UNSIGNED: bool>(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 15;
    for n in 0..8 {
        let element = e + n;
        let shift = if (element & 15 < 8) == UNSIGNED { 7 } else { 8 };
        let value = vt.0[element as usize & 7] >> shift;
        write(dmem, address.wrapping_add(n), value as u8);
    }
}

/// SHV: bits 7 to 14 of each lane, to every second byte.
pub fn shv(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 15;
    let bytes = vt.to_bytes();
    let base = address & !7;
    for n in 0..8 {
        let byte = (e + 2 * n) as usize;
        let value = bytes[byte & 15] << 1 | bytes[(byte + 1) & 15] >> 7;
        write(dmem, base.wrapping_add(((address & 7) + 2 * n) & 15), value);
    }
}

/// The four lanes that SFV stores for each element. The others store zeros. The base has this as a
/// list too, as it found no rule. A hardware test that its history names agrees with it.
const SFV_LANES: [Option<[usize; 4]>; 16] = {
    let mut lanes = [None; 16];
    lanes[0] = Some([0, 1, 2, 3]);
    lanes[1] = Some([6, 7, 4, 5]);
    lanes[4] = Some([1, 2, 3, 0]);
    lanes[5] = Some([7, 4, 5, 6]);
    lanes[8] = Some([4, 5, 6, 7]);
    lanes[11] = Some([3, 0, 1, 2]);
    lanes[12] = Some([5, 6, 7, 4]);
    lanes[15] = Some([0, 1, 2, 3]);
    lanes
};

/// SFV: bits 7 to 14 of four lanes, to every fourth byte.
pub fn sfv(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let base = address & !7;
    for n in 0..4 {
        let value = SFV_LANES[e as usize & 15].map_or(0, |lanes| vt.0[lanes[n] & 7] >> 7);
        let offset = ((address & 7) + 4 * n as u32) & 15;
        write(dmem, base.wrapping_add(offset), value as u8);
    }
}

/// SWV: all of the register, to 16 bytes that wrap around.
pub fn swv(vt: &Lanes, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 15;
    let bytes = vt.to_bytes();
    let base = address & !7;
    for n in 0..16 {
        let offset = ((address & 7) + n) & 15;
        write(dmem, base.wrapping_add(offset), bytes[(e + n) as usize & 15]);
    }
}

/// STV: one lane of each of eight registers, to 16 bytes that wrap around.
pub fn stv(r: &[Lanes; 32], vt: usize, dmem: &mut Memory, address: u32, e: u32) {
    let e = e & 14;
    let base = address & !7;
    let first = (address & 7).wrapping_sub(e);
    for n in 0..8 {
        let lane = (n as u32).wrapping_sub(e / 2) as usize & 7;
        let value = r[((vt & 0x18) + n) & 31].0[lane].to_be_bytes();
        for (k, value) in value.into_iter().enumerate() {
            let offset = first.wrapping_add((2 * n + k) as u32) & 15;
            write(dmem, base.wrapping_add(offset), value);
        }
    }
}
