# Attribution: n64-cic-6105

**The answer of the CIC-NUS-6105 in this crate is a port, and so a derived work, of X-Scale's algorithm.** X-Scale did the
work that it rests on. X-Scale has no part in n64emu: please report its problems here.

- **Author:** X-Scale (#n64dev@EFnet).
- **License:** BSD-2-Clause (FreeBSD style), "Copyright 2011 X-Scale. All rights reserved." The whole text is in
  [LICENSE-BSD-2-Clause](LICENSE-BSD-2-Clause), as in the header of X-Scale's files without the comment marks, and at the
  top of `src/x_scale.rs` together with the rest of X-Scale's notice. What is our own is MPL-2.0. The crate is
  `MPL-2.0 AND BSD-2-Clause`.
- **Source:** `src/memory/n64_cic_nus_6105.c` and `src/memory/n64_cic_nus_6105.h` of mupen64plus-core,
  <https://github.com/mupen64plus/mupen64plus-core>, at commit `43206c936f7453047140b33c0d143882d7f07c05`. These two files
  carry only X-Scale's notice. The `.c` file is the same, byte for byte, as the copies in other projects, so it is
  X-Scale's text as published. Nothing else of mupen64plus-core was read: of its history, only that commit's two files.
- **What is ported:** the function `n64_cic_nus_6105` and its two tables, from the `.c` file, to `src/x_scale.rs`.

**Our own** (MPL-2.0): `src/lib.rs` (the interface: `LEN` and `answer`), the glue between the 15 bytes of the PIF's RAM and
the 30 nibbles of X-Scale's function, the form of the port in Rust (slices in place of the pointers and the length, and a
flag in place of the pointer to the table in use), and the tests in `tests/`.

## How X-Scale made it

This is X-Scale's statement in the notice. We did not check it. The algorithm was synthesized only from the
challenge/response pairs in the file `pif2.dat` of Project64: one pair from Jet Force Gemini and 267 from Banjo-Tooie,
which Azimer and Tooie found and shared. There was no access to the hardware.

The notice thanks, and we thank with it: Oman, Jovis, LaC, marshall, hcs, Azimer and Tooie, and Silicon Graphics, Inc.
(SGI), each for what the notice says, and _Bijou_.

## Not from X-Scale

From the pages PIF-NUS and CIC-NUS of [n64brew.dev](https://n64brew.dev) (CC BY-SA 4.0), of which only facts were used:
that command 02h has the game write 15 bytes at 30h to 3Eh of the PIF's RAM and puts the answer in their place, that the
chip gets them as 30 nibbles and sends back 30, and that the two nibbles 0xA 0xA it sends first are a wait for the PIF and
do not go into its RAM.

## Guesses

Neither X-Scale's files nor n64brew settle these. Each is the plainest reading, and is marked in `src/lib.rs`.

- **The high nibble of each byte goes to the chip first,** and the first nibble of each pair in the answer is the high one
  of its byte. n64brew does not give the order, and X-Scale's files do not either.
- **The bytes go in the order of the RAM,** 30h first, and the i-th nibble of X-Scale's `chl` and `rsp` is the i-th that the
  chip gets and sends (after its two wait nibbles).

These are not guesses:

- **X-Scale's function is called for 30 nibbles,** as n64brew gives 30. The header's `CHL_LEN` (0x20) is not used by the
  function. Each nibble of its answer depends only on the nibbles of the challenge before it and in its place, so a call
  for more than 30 gives the same first 30.
- **Every call starts from the same state** (the key 0xB and the first table), so the answer depends on nothing but the
  challenge.

## How the port is checked against X-Scale's C

The C function was compiled (`cc -O2 -std=c99`) with a driver of our own, which is not in this repository. The driver
calls it with `len` 30, in buffers of `CHL_LEN` bytes, and prints each challenge and answer in hex, one nibble a digit.
Its random numbers are splitmix64: each nibble of a random challenge is the low four bits of one number, each byte the low
eight. A small Rust program read those lines and compared them with the port:

- **At the level of X-Scale's function:** the 30 nibbles all 0 and all F, each single nibble set to each of 1 to F among
  zeros (450), each single nibble set to each of 0 to E among Fs (450), and 1,000,000 random challenges (seed 0xC1C6105).
  All 1,000,902 answers are the same.
- **Through `answer`:** 1,000,000 random challenges of 15 bytes (seed 0x6105), which the driver splits and joins as
  `answer` does, high nibble first. All 1,000,000 are the same.

`tests/answers.rs` holds 40 of these through `answer`: 16 chosen challenges (all 0, all F, single nibbles set or cleared at
both ends and in the middle, and patterns), and 24 random ones (seed 0x7105). To make them again, compile the two files
above with a driver that does the same, and compare its lines with the table in the test.
