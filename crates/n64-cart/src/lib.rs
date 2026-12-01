//! Cartridges: the formats of their files, and what they have on the parallel bus (PI): ROM, SRAM and FlashRAM.
//! What they have on the joybus (EEPROM and the clock) is `n64-pif`'s. It knows no console and no PI timing.
//!
//! **No game is recognised.** What a game saves to comes from its accesses and the player's choice, and is kept
//! with the save.
#![forbid(unsafe_code)]
