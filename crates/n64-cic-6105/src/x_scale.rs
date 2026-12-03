// Copyright 2011 X-Scale. All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
//
//    1. Redistributions of source code must retain the above copyright notice,
//       this list of conditions and the following disclaimer.
//    2. Redistributions in binary form must reproduce the above copyright
//       notice, this list of conditions and the following disclaimer in the
//       documentation and/or other materials provided with the distribution.
//
// THIS SOFTWARE IS PROVIDED BY X-Scale ``AS IS'' AND ANY EXPRESS OR IMPLIED
// WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO
// EVENT SHALL X-Scale OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
// INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
// LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA,
// OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
// LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
// NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE,
// EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//
// The views and conclusions contained in the software and documentation are
// those of the authors and should not be interpreted as representing official
// policies, either expressed or implied, of X-Scale.
//
// This software provides an algorithm that emulates the protection scheme of
// N64 PIF/CIC-NUS-6105, by determining the proper response to each challenge.
// It was synthesized after a careful, exhaustive and detailed analysis of the
// challenge/response pairs stored in the 'pif2.dat' file from Project 64.
// These challenge/response pairs were the only resource used during this
// project. There was no kind of physical access to N64 hardware.
//
// This project would have never been possible without the contribuitions of
// the following individuals and organizations:
//
// - Oman: For being at the right place at the right time and being brave
//       enough to pay a personal price so we could understand in a much deeper
//       way how this magical console really works. We owe you so much.
//
// - Jovis: For all the positive energy and impressive hacking spirit that you
//       shared with the N64 community. You were absolutely instrumental in
//       several key events that shaped the N64 community in the last 14 years.
//       Even if you're not physically with us anymore, your heritage, your
//       knowledge and your attitude will never be forgotten.
//
//          'The candle that burns twice as bright burns half as long.'
//
// - LaC: For the endless contributions that you've given to the N64 community
//       since the early days, when N64 was the next big thing. I've always
//       admired the deep knowledge that you've gathered about the most little
//       hardware details. Recently, you challanged us to find a small and
//       concise algorithm that would emulate the behaviour of CIC-NUS-6105
//       challenge/response protection scheme and here is the final result.
//       LaC, Oman and Jovis were definitly the dream team of N64 reversing in
//       the late 90's. Without your contributions, we would be much poorer.
//
// - marshall: For keeping the N64 scene alive during the last decade, when
//       most people lost interest and moved along to different projects. You
//       are the force that has been keeping us all together in the later
//       years. When almost nobody cared about N64 anymore, you were always
//       there, spreading the word, developing in the console, and lately,
//       making impressive advances on the hardware side. I wish the best
//       success to your new 64drive project.
//
// - hcs: For your contributions to the better understanding of the inner
//       workings of the Reality Co-Processor (RCP). Your skills have impressed
//       me for a long time now. And without your precious help by sharing your
//       kownledge, I would have never understood the immense importance of
//       Oman, Jovis and LaC achievements. Thank you !
//
// - Azimer & Tooie: For sharing with the N64 community your findings about the
//       challenge/response pair used in 'Jet Force Gemini' and the 267
//       challenge/response pairs used in 'Banjo Tooie', all stored in the
//       'pif2.dat' file of Project 64. They were instrumental to the final
//       success of this endeavour.
//
// - Silicon Graphics, Inc. (SGI): For creating MIPS R4000, MIPS R4300 and
//       Reality Co-Processor (RCP). You were the ultimate dream creator during
//       the late 80's and early 90's. A very special word of gratitude goes to
//       the two teams that during those years created RCP and MIPS R4300. They
//       were technological breakthroughs back then.
//
// On a personal note, I would like to show my deepest gratitude to _Bijou_,
// for being always a source of endless hope and inspiration.
//
//   -= X-Scale =- (#n64dev@EFnet)
//
// ---
//
// This file is a port to Rust of `n64_cic_nus_6105.c` and `n64_cic_nus_6105.h` above, under X-Scale's notice. Of it, n64emu's
// own (MPL-2.0) is only the form in Rust: slices in place of the pointers and the length, and a flag in place of the
// pointer to the table in use.

//! X-Scale's algorithm, ported: from 30 nibbles of a challenge to the 30 nibbles of the 6105's answer.
//!
//! Each nibble of the answer depends on the nibble of the challenge in its place and on the nibbles before it, through
//! a key and a choice between two tables that carry over from one nibble to the next. Every call starts from the same
//! key and table, so the answer depends on nothing but the challenge.

/// The first table of keys, `lut0`.
const LUT0: [u8; 0x10] =
    [0x4, 0x7, 0xA, 0x7, 0xE, 0x5, 0xE, 0x1, 0xC, 0xF, 0x8, 0xF, 0x6, 0x3, 0x6, 0x9];

/// The second table of keys, `lut1`.
const LUT1: [u8; 0x10] =
    [0x4, 0x1, 0xA, 0x7, 0xE, 0x5, 0xE, 0x1, 0xC, 0x9, 0x8, 0x5, 0x6, 0x3, 0xC, 0x9];

/// `n64_cic_nus_6105`: writes the answer to the challenge `chl` into `rsp`, one nibble (0 to 0xF) for each of `chl`.
///
/// The C function's `len` is the length of `chl` here, and `rsp` is at least as long. Only the low four bits of each
/// value in `chl` count, as in C, where `(key + 5 * chl[i]) & 0xF` has the same low four bits for any `char`.
pub(crate) fn n64_cic_nus_6105(chl: &[u8], rsp: &mut [u8]) {
    let rsp = &mut rsp[..chl.len()];
    let mut key: u8 = 0xB;
    // `lut == lut1` in C.
    let mut on_lut1 = false;
    for (&c, r) in chl.iter().zip(rsp.iter_mut()) {
        // The sum is taken modulo 256 here and in a wider integer in C: the low four bits are the same.
        *r = key.wrapping_add(c.wrapping_mul(5)) & 0xF;
        key = if on_lut1 { LUT1[usize::from(*r)] } else { LUT0[usize::from(*r)] };
        let sgn = (*r >> 3) & 0x1;
        let mag = (if sgn == 1 { !*r } else { *r }) & 0x7;
        let mut r#mod = if mag % 3 == 1 { sgn } else { 1 - sgn };
        if on_lut1 && (*r == 0x1 || *r == 0x9) {
            r#mod = 1;
        }
        if on_lut1 && (*r == 0xB || *r == 0xE) {
            r#mod = 0;
        }
        on_lut1 = r#mod == 1;
    }
}
