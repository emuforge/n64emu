//! Tests. What they expect is worked out from the manual, whose sections are named. `rig` has a
//! processor with a small bus, and `asm` makes instructions.

mod caches;
mod decoder;
mod exceptions;
mod floats;
mod integer;
mod memory;
mod pieces;
mod system;
mod times;

pub(crate) use crate::testkit::{asm, programs, rig};
