//! **One recompiler framework for the N64's processor and RSP,** on Cranelift. The interpreters in `n64-vr4300` and `n64-rsp` are the
//! reference, and compiled code has to give exactly what they give, in every state and every call to the rest of the console. Today it
//! has one front end, the RSP's (`n64-rsp-jit`), which the console uses by default.
//!
//! **Why one framework:** two earlier recompilers, built apart for the processor and for the RSP, both lost to their interpreters for the
//! same reasons, not because compiled code is slow: they compiled during play, fell back often, and entered compiled code for tiny pieces.
//! So everything here serves three aims: **enter compiled code rarely, run long, compile nothing during play.**
//!
//! # The parts
//! - [`Engine`]: one Cranelift setup and one code heap of our own. It compiles a [`Unit`]'s function, which a front end describes with
//!   [`Emit`], and enters it ([`Engine::enter`]).
//! - **The exit protocol** ([`Stop`], [`Exit`]): a unit runs until the time limit that the scheduler gave, checks it only at the end of
//!   each of its blocks (whose cycles are known when compiling), and returns why it stopped and the key of where to go on. Blocks of one unit
//!   jump to each other directly; leaving happens only at a real contact with the rest of the console, at a place outside the unit, or at
//!   the limit.
//! - [`Jit`]: what a front end uses. It keeps the units by their contents ([`CodeCache`]), finds the unit for each key ([`Directory`]),
//!   goes from one unit to the next without returning to the caller, records what is hot ([`HotList`]) and compiles that at the start.
//! - [`Counts`] and [`CallStats`]: **counters before speed.** Calls per frame, cycles per call, units compiled during play, fallbacks.
//!
//! # Front ends
//! A front end ([`FrontEnd`]) knows one processor: today the RSP's (`n64-rsp-jit`). The processor has none: the one that was built never
//! ran faster than its interpreter, and was removed. A front end says where a run is ([`FrontEnd::key`]), what a unit is made of
//! ([`FrontEnd::source`]), and how its function goes ([`FrontEnd::build`]).
//! **What depends on the rest of the console is in [`OnHost`],** once for each type of host that the front end runs on (the console's bus,
//! or a bus that holds the pins while the processor waits): the memories that compiled code reaches ([`OnHost::regions`]), the calls into
//! Rust ([`OnHost::call`]), the interpreter's step ([`OnHost::interpret`]) and what it did to the limit ([`OnHost::after_step`]). **One
//! [`Jit`] and its units serve all of them:** a unit's code does not depend on the host, and [`Jit::run`] makes the table of calls for
//! each. A front end needs no `unsafe` code of its own.
//!
//! **Where a run stops is the interpreter's:** a front end whose interpreter stops between instructions begins each block with
//! [`Emit::begin_block`] (or [`Emit::begin_block_by`], with cycles known when it runs), so that a unit leaves before a block that would
//! pass the limit, and the dispatcher runs the rest with the interpreter. `tests/dispatch.rs` has a made-up front end with all of it, on
//! two types of host, and a lockstep check.
//!
//! # Safety
//! **All `unsafe` code of the recompilers is in this crate,** each block with why it is sound. Compiled code is only as sound as the IR
//! that it was made from, so **a front end reaches memory only through [`Emit`]'s helpers:** its guest state by offsets that are checked
//! against the state's size when compiling ([`Emit::load_state`], [`Emit::store_state`]), the console's memories through regions ([`RegionId`], [`RawRegion`]) whose
//! index is masked ([`Emit::load_region`], [`Emit::store_region`]), and Rust through the table of [`Call`]s ([`Emit::call`]). The raw
//! builder ([`Emit::builder`]) is for arithmetic and control flow only. A load or store that it makes itself is a fault, which review and
//! the lockstep tests look for.
//!
//! # Rules that hold
//! - **Deterministic:** what is compiled, and when, never changes what comes out. Time is the guest's cycles, never the host's clock; the
//!   host's clock is only read for [`Counts::compile_nanos`], which is reported and used for nothing else.
//! - **Units are kept by their words, compared word by word,** never by a hash alone (a hash may choose the bucket).
//! - **No state:** a recompiler is in no saved state. After a state is loaded, [`Jit::forget`] drops what may not fit; units stay, as they are
//!   kept by their words.
//! - No threads and no files: the app reads and writes the [`HotList`]'s bytes ([`HotList::to_bytes`], [`HotList::from_bytes`]).
//! - The host has to be one that forge's `forge-jit-memory` knows (Linux and Android on x86-64 and AArch64, macOS on AArch64; see
//!   `heap.rs`), and little-endian. Elsewhere [`Engine::new`] fails, and the interpreters run alone.

mod cache;
mod calls;
mod counts;
mod emit;
mod engine;
mod frame;
mod heap;
mod hot;
mod jit;
mod worker;

pub use cache::{CodeCache, Directory, Source, UnitId};
pub use calls::{Call, CallFn, Slots};
pub use counts::{CallStats, Counts, STOPS};
pub use emit::{Emit, RegionId};
pub use engine::{Engine, Error, Settings, Unit};
pub use frame::{Exit, REGIONS, RawRegion, Stop};
pub use hot::HotList;
pub use jit::{Check, FrontEnd, Jit, OnHost, RunEnd};

/// Cranelift's IR, for front ends: they build with these and need no dependency of their own on Cranelift.
pub mod ir {
    pub use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
    pub use cranelift_codegen::ir::{
        Block, BlockArg, ConstantData, Endianness, InstBuilder, MemFlags, TrapCode, Type, Value,
        types,
    };
    pub use cranelift_frontend::{FunctionBuilder, Switch, Variable};
}
