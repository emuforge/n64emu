//! **The RSP's recompiler:** its front end on `n64-jit`, n64emu's recompiler framework. n64emu runs the RSP with it by default; the
//! interpreter in `n64-rsp` is the reference, and compiled code has to leave the RSP as the interpreter would, in every state.
//! `ATTRIBUTION.md` says where it comes from.
//!
//! - **One unit of machine code per microcode,** kept by all of IMEM's words, entered by key: the program counter and the whole pipeline
//!   ([`key`]). Entries are added where runs really start, and the unit is made again with them.
//! - **Timing and pairing are found when compiling,** by the interpreter's own rules ([`plan`]), so each node's cycles are a constant.
//! - **Scalar registers are Cranelift values across the steps of a node, and the vector unit is `i16x8` SIMD** ([`build`], `vector.rs`).
//! - **It leaves only** at the limit, before a step that calls the console or halts (which the interpreter runs, with the console), or for
//!   a place that the unit does not have. It never calls the console itself: [`n64_rsp::recompile`] says why that keeps the console's
//!   protocol for the RSP exactly the interpreter's.
//!
//! It has no `unsafe` code: all of that is in `n64-jit`.
#![forbid(unsafe_code)]

pub mod build;
mod calls;
mod front;
pub mod key;
pub mod plan;
mod transfer;
mod vector;

pub use front::{Front, More, Options, RspJit, difference};
