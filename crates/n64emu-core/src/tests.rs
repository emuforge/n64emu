//! Tests of the whole console, with simple parts in place of some or all of the real ones.

pub(crate) mod assembler;
mod bus;
mod frames;
mod real;
mod stand_ins;

pub(crate) use stand_ins::Numbers;
