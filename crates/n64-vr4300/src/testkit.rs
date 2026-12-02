//! **For tests,** also of other crates (the feature `testkit`): a processor with a small bus, a small assembler, and random programs
//! with a random console. Nothing here is part of the processor.
#![allow(
    missing_docs,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::should_implement_trait
)]

#[path = "tests/asm.rs"]
pub mod asm;
#[path = "tests/programs.rs"]
pub mod programs;
#[path = "tests/rig.rs"]
pub mod rig;
