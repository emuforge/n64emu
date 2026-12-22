//! The RSP: its scalar and vector units, its two memories of 4 KB, its DMA and its registers (SP_*).
//!
//! **The interface is emuforge's, and what is behind it is a port of the RSP of ares** (ISC; `ATTRIBUTION.md`).
//! It knows the console only as a [`Bus`]. Time is in the RCP's cycles since power-on (62.5 MHz).
//!
//! # What its type [`Rsp`] has
//!
//! **`new()`** is the RSP at power-on, at time 0: halted, and everything else is 0. **`reset(at)`** makes it the same again, at that time.
//! It calls nothing of the [`Bus`], so the console clears the interrupt itself. A DMA is gone, also in the middle of a row, so the console
//! forgets what [`Bus::dma_time`] noted of it. Halting does not stop a DMA.
//!
//! **`run_to(at, bus)`** does all that happens up to that time **and at it,** in any pieces with the same result. It does nothing
//! while the RSP is halted, but for its DMA. What a step does is at its start. So a step that started at `at` or before can last until
//! `at + 4` ([`Rsp::LONGEST_STEP`] is 5), but nothing happens after `at`. The same time again does nothing.
//!
//! **At the same time, first a DMA's row ends, then a step starts, and the access of the processor comes last.**
//!
//! **`read(at, address, bus) -> u32`** and **`write(at, address, value, bus)`** are what the processor does at `04000000` to `040BFFFF`.
//! They run up to `at` first, and what a write starts comes later than `at`: a program's first step, and the end of a
//! DMA's row, are at `at + 1` at the earliest. A write itself can call [`Bus::dma_time`] and [`Bus::set_interrupt`], at `at`.
//! - Only bits 2 to 19 of the address count. The memories and registers are there again and again, as n64brew's page `Memory_map` says. Above
//!   `040BFFFF`, reads are 0, and writes do nothing.
//! - **`value` is all 32 lines of the bus, as the processor drove them, and all of it is written,** also for a store of one or two bytes. The
//!   console makes it from the size and the address of the access. Its source is `Memory_map`: the RCP ignores the size of an access.
//! - **A read can change something:** it takes the semaphore. So a read for a debugger needs a copy, or the fields.
//! - The program counter can be read while it runs. What the console gives then is not known. A write to it takes effect at the next step.
//!
//! **`next_event(&self) -> Option<u64>`: `next_event` is never later than the first call to any function of `Bus`.** This is for
//! [`Rsp::run_to`] alone, as a `write` can make calls at its own time. Until then, SP_STATUS and the DMA's registers do
//! not change by themselves. So the processor can use RDRAM up to that time (not at it) without running the RSP first. `None` is never, until something is written.
//! - **It can be too early, and never too late.** While a program runs, it is the next step, or a DMA row's end before that.
//! - **It is always later than the last call,** also after `read`, `write`, `reset` and a loaded state. Each of these can change it, so ask again after each.
//! - DMEM, IMEM, the semaphore and the program counter are not in it. Others can only see those with an access, which runs up to its time first.
//!   [`Bus::write_dpc`] has DMEM as it is at that time.
//!
//! **`next_signal(&self) -> Option<u64>`: the first time at which `run_to` could call [`Bus::set_interrupt`] or [`Bus::write_dpc`].**
//! It can be too early, and never too late, and is always later than the last call. Each call can change it, so ask again after each.
//! It reaches as far as the program in IMEM allows: [`Rsp::next_signal`] says how. `None` is never, until the processor writes something.
//!
//! # What the console may rely on, when it lets the RSP get behind
//!
//! **Between two calls of `run_to`, nothing about the RSP can be seen but through `read` and `write`, if the console calls `run_to(at)` before
//! both.** The RSP does nothing by itself: all that it does happens in `run_to`. Its calls of [`Bus`] then have times in the past. So this
//! only works if the console also runs it up to the time before anything else that the RSP could see or change, as below. Then only
//! `set_interrupt` and `write_dpc` have to stop the processor, and `next_signal` says when.
//!
//! What has to come after `run_to(at)`, as the RSP could have done it before `at`, or could see it:
//! - **Anything that uses RDRAM:** the processor, the RDP, and every DMA, also those of PI and SI. `dma_read` and `dma_write` are at a row's end, and
//!   `dma_time` is at its start, so the record of who uses RDRAM has to be in time order too.
//! - **Anything that changes what `read_dpc` gives,** as the RSP reads the RDP's registers at its own times. If the RDP's registers move on with time
//!   (as a running RDP does), `read_dpc` has to give them as they are at its `at`, and not as they are when it is called.
//! - **The RDP reading commands from DMEM** after `write_dpc`. The `dmem` that `write_dpc` gets is only DMEM at that time. If the RDP reads it later,
//!   the RSP has to be run up to that time first, and then [`Rsp::dmem`] is right.
//! - **The processor's accesses** to the RSP, and also to the RDP's registers and to MI, where the interrupt is.
//! - **Savestates, a reset, and the end of a frame** that is hashed or shown. A state saved without `run_to` is right, but it is from the RSP's own
//!   time, and [`Rsp::fits`] refuses it. A reset without it loses what the RSP would have done.
//! - **A debugger or a tool** that looks at [`Rsp`]'s fields.
//!
//! **Nothing else could be a problem here.** The RSP has no clock or interrupt of its own that the console has to take, and halting it is an access.
//!
//! **A loop that waits is passed** ([`Rsp::set_exact_waits`] runs each round). While the RSP is known to go around one, `next_event` and
//! `next_signal` are the end of the DMA's row, or `None` without a DMA. **After changing a field directly, call [`Rsp::forget_code`].**
//!
//! **`run_to_counted(at, bus, &mut counts)`** is for developers. It does the same as `run_to`, and also counts how often the
//! console would have to stop, with `next_event` and with a bound that looks further ahead (`far_event`), which is not used. [`Counts`] says what is
//! counted. It is no part of the state, and only costs time where it is called.
//!
//! **All state is plain data** that is `Clone + Debug + PartialEq`, and is saved and loaded with `forge_state::Stateful`, in one
//! section. What is found ahead is not in it, and loading forgets it. **After loading, call `fits(at)`** with the time that the state was saved at, after
//! `run_to(at)`. If it is false, the state cannot be used. A state from the middle of a DMA's row does not call `dma_time` again.
//!
//! [`row_cycles`] is the base's time for a row without contention. It is all of the row's time, with nothing between rows. The console uses its own model in its place.
//!
//! **Times do not go back:** each call has the same `at` as the one before, or a later one. A loaded state goes on from the time that it was saved at.
//!
//! # What it is made of
//!
//! **How its parts are split,** so that a recompiler can use them: [`decode`] says what each instruction is and what it uses, [`pipeline`]
//! how long it takes, and [`vector`], [`transfer`] and [`Rsp::execute`] what it does. Only `run` fetches and pairs them. The
//! fields of [`Rsp`] are public for that and for tests. **The console only uses its functions.**
//!
//! **A recompiler plugs in** through [`recompile`] ([`Rsp::set_recompiler`]): n64emu's is the crate `n64-rsp-jit`. It runs the steps
//! between the calls of the [`Bus`], and the interpreter here runs those calls, so the protocol above stays the same with it.
#![forbid(unsafe_code)]

mod block;
mod cache;
mod count;
pub mod decode;
mod divide;
mod dma;
mod execute;
mod mark;
pub mod pipeline;
pub mod recompile;
mod registers;
mod rsp;
mod run;
mod state;
pub mod transfer;
pub mod vector;
mod wait;

pub use count::{Accesses, Calls, Counts};
pub use dma::{Direction, Dma, Transfer, row_cycles};
pub use registers::Status;
pub use rsp::{Rsp, Scalar};

/// The calls of the [`Bus`] that [`Rsp::run_to_call`] can ask to make ahead ([`Bus::may_call_ahead`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    /// [`Bus::read_dpc`] of this register (0 to 7).
    ReadDpc(u8),
    /// [`Bus::dpc_steady_until`], for a loop that waits and reads the RDP's registers.
    DpcSteady,
}

/// What the RSP is connected to. Each call has `at`, the RCP cycle at which it happens.
pub trait Bus {
    /// How many RCP cycles a row of a DMA takes that starts now. **It is called once for each row, when the row starts,**
    /// and the time is fixed from then on: what else uses RDRAM later does not change it. `write` is true when RDRAM
    /// is written. With 0, the row takes one cycle.
    ///
    /// **It may change nothing that others can see,** but for the console's own record of who uses RDRAM. The RSP adds
    /// nothing between rows, as in the base. Whether the console does is not known. [`row_cycles`] is the base's time without contention.
    /// The console uses its own model in its place.
    ///
    /// The time that it gave is in the state, so a state from the middle of a row does not call it again.
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32;

    /// Copies a whole row of a DMA from RDRAM into `data`. **It is called once for each row, when the row ends,** and the RSP's
    /// memory has the data from then on. The address has 24 bits, and a row can go past the last one: it goes on at 0.
    /// Addresses past the memory read as zero.
    ///
    /// When the bytes of a row really move on the console is not known. Here, all of them do at its end, as in the base.
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]);

    /// The other way, also once for each row, when it ends. `data` is what is in the RSP's memory then. What goes past RDRAM is lost.
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]);

    /// Reads a register of the RDP's command interface (0 to 7, which are COP0's registers 8 to 15).
    fn read_dpc(&mut self, at: u64, register: u8) -> u32;

    /// **Until when the RDP's registers in `registers` (bit n is register n, 0 to 7) read the same as at `at`,** as far as the
    /// console knows now: the RDP's own progress, but no access that the processor makes later. It is exclusive: they read the
    /// same at every time from `at` up to the result, not at it. `u64::MAX` is no change that is foreseen. It may be too early,
    /// and never too late. **The default is `at`, which promises nothing,** so the RSP then runs each round of such a loop.
    ///
    /// The RSP calls it once for each round of a loop that waits and only reads these registers, at the round's end, with `at` the
    /// time of the round's last [`Bus::read_dpc`]. So `at` is never earlier than any call before it. When something changes these
    /// registers earlier than this said (the processor writes one, the RDP is reset), the console calls [`Rsp::dpc_changed`].
    /// Our own, for passing loops that wait for the RDP.
    fn dpc_steady_until(&mut self, at: u64, registers: u8) -> u64 {
        let _ = registers;
        at
    }

    /// **Whether [`Rsp::run_to_call`] may make this call now, ahead of the processor** (a lead), instead of stopping before it. The
    /// default, `false`, stops before every call. Only reads that change nothing in the console should be let through: a read of
    /// the RDP's registers ([`CallKind::ReadDpc`], at the step's time) and [`Bus::dpc_steady_until`] ([`CallKind::DpcSteady`], at the
    /// time that it is asked for). [`Rsp::rewind`] stays right after them. For a console that answers them exactly at a time in its future
    /// (n64emu's scheduler). Our own.
    fn may_call_ahead(&mut self, call: CallKind, at: u64) -> bool {
        let _ = (call, at);
        false
    }

    /// Writes one. **It can start the RDP on commands that are in RDRAM or in DMEM,** so the RSP gives its DMEM too.
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]);

    /// The SP interrupt is set (`true`) or cleared.
    fn set_interrupt(&mut self, at: u64, on: bool);

    /// **How much later than a write to the RDP's registers the console needs to know of it,** in RCP cycles: [`Rsp::next_signal`] is
    /// that much later for such writes. The console makes sure that nothing that it does can see such a write earlier. The default, 0,
    /// is always right. It is asked in each [`Rsp::run_to`], and only changes the time that `next_signal` gives.
    fn dpc_write_slack(&self) -> u64 {
        0
    }

    /// **How much later than the start of a DMA by the RSP the console needs to know of it,** in RCP cycles: no row ends earlier, as
    /// [`Bus::dma_time`] is never shorter. As a DMA into IMEM changes the program, [`Rsp::next_signal`] is that much later for such
    /// starts. The default, 0, is always right. It is asked in each [`Rsp::run_to`], and only changes the time that `next_signal` gives.
    fn dma_start_slack(&self) -> u64 {
        0
    }
}
