//! The answer of the security chip CIC-NUS-6105, and of the 7105, to a challenge.
//!
//! **This is the interface, which is n64emu's own (MPL-2.0).** What is behind it is ported from X-Scale's algorithm
//! (BSD-2-Clause): `ATTRIBUTION.md` says from which file and commit, and what is our own.
//!
//! With command 02h, a game writes a challenge of 15 bytes at 30h of the PIF's RAM, and the PIF gives them to the chip as
//! 30 nibbles. The chip's answer, 30 nibbles, comes back as 15 bytes in their place (n64brew, PIF-NUS and CIC-NUS).
//! The PIF's side of this, the command byte and when it is looked at, is `n64-pif`'s.

#![forbid(unsafe_code)]

mod x_scale;

/// How many bytes a challenge and its answer have: 30h to 3Eh of the PIF's RAM (n64brew, PIF-NUS).
pub const LEN: usize = 15;

/// The 6105's answer to `challenge`: the 15 bytes that the PIF writes at 30h of its RAM in place of the 15 that the game
/// wrote there, both in the order of the RAM. It depends on nothing but `challenge`.
pub fn answer(challenge: &[u8; LEN]) -> [u8; LEN] {
    let mut chl = [0u8; NIBBLES];
    for (pair, byte) in chl.as_chunks_mut::<2>().0.iter_mut().zip(challenge) {
        *pair = split(*byte);
    }
    let mut rsp = [0u8; NIBBLES];
    x_scale::n64_cic_nus_6105(&chl, &mut rsp);
    let mut out = [0u8; LEN];
    for (byte, pair) in out.iter_mut().zip(rsp.as_chunks::<2>().0) {
        *byte = join(*pair);
    }
    out
}

/// How many nibbles the PIF sends to the chip, and how many of the chip's answer it keeps: 30 (n64brew, CIC-NUS). The two
/// nibbles 0xA 0xA that the chip sends first are a wait for the PIF, and are not part of the answer.
///
/// X-Scale's function is given these 30 and gives 30. Its header's `CHL_LEN` (0x20) is not used by it, and as each nibble
/// of its answer depends only on those before it and in its place, a longer call would give the same first 30.
const NIBBLES: usize = 2 * LEN;

/// A byte of the PIF's RAM as the two nibbles that the chip gets for it, in the order it gets them.
///
/// A guess: n64brew does not give the order of the two nibbles of a byte, and X-Scale's file does not either. The high
/// nibble goes first here. That the bytes go in the order of the RAM, from 30h, is a guess too: the plainest reading
/// of n64brew, which gives them as 15 bytes there and as 30 nibbles to the chip, and says no more.
fn split(byte: u8) -> [u8; 2] {
    [byte >> 4, byte & 0xF]
}

/// Two nibbles of the answer as the byte of the PIF's RAM they make, in the order of [`split`] (the same guess).
fn join(pair: [u8; 2]) -> u8 {
    (pair[0] << 4) | (pair[1] & 0xF)
}
