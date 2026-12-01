//! The PIF: its RAM, the joybus with controllers and their paks, the cartridge's EEPROM and clock, the security
//! chip (CIC), and the state in which a game's own boot code begins. **There is no program of the PIF's or the
//! CIC's here:** what they do from outside is our own code, and the rest is not known.
//!
//! It knows no console and no SI timing. The player's time is given to it, and it never asks the computer's clock.
#![forbid(unsafe_code)]
