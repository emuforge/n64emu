//! The VR4300, the Nintendo 64's main processor: its instructions, pipeline stalls, caches, TLB and
//! timer. It knows the console only as a [`Bus`].
//!
//! **It leads.** The console calls it to run up to a time, and it calls the bus for each access that
//! leaves its caches. An instruction that the caches answer calls nothing.
//!
//! Time is in the processor's cycles since power-on (93.75 MHz, `PClock`). A reset does not set it back.
//!
//! Numbers in brackets, such as (6.4.7), are sections of "the manual": NEC's *VR4300, VR4305, VR4310 64-Bit Microprocessor
//! User's Manual*, U10504EJ7V0UM00 (7th edition). What it does not say is a guess, and is called one. `docs/hw/cpu.md` lists them all.
//!
//! # Where a run stops
//!
//! The stop is `until`, or [`Bus::stop_at`] if that is earlier.
//!
//! - **The bus is only called for times before the stop.** An access whose turn is later waits, also in the middle of
//!   an instruction, and is made in the next run. So the console does everything that is due at a time, then runs the
//!   processor again, and what happens at the same time as an event comes after it. The console runs its other parts only up to the stop, and never up
//!   to [`Vr4300::now`].
//! - **Before an instruction begins, every write whose `at` is not after the processor's time is made** (and is before the
//!   stop). Then [`Bus::stop_at`] and [`Bus::interrupts`] are looked at again. So what a write changes is seen at the next boundary between instructions. If
//!   the new stop is a time that the processor has passed, it stops there at once.
//! - `at` never goes back from one call to the next. **A write's `at` can be behind the processor's time, by at most [`BEHIND`] cycles.**
//!   A read's is never behind it.
//! - **[`Vr4300::now`] can be past the stop**, by at most [`BEHIND`], or by the longest answer to a call and [`AFTER_ANSWER`] cycles, whichever is more.
//!   It is never before it, unless the processor has stopped and the stop is later than all times.
//! - **How a run is cut into pieces makes no difference.** Two processors are "the same" when all that a savestate
//!   has is the same: after the same last stop, whichever stops came before it. That includes the time, an instruction that
//!   has begun, an access that waits for its turn, and writes that wait. The calls to the bus are the same too. Between two
//!   different last stops, nothing is compared.
#![forbid(unsafe_code)]

mod alu;
mod arithmetic;
mod buffer;
mod cache;
mod cop0;
mod cop1;
mod execute;
mod fast_hle;
mod instruction;
mod memory;
mod processor;
pub mod recompile;
mod space;
mod state;
mod steps;
#[cfg(test)]
pub mod testkit;
#[cfg(test)]
mod tests;
mod timing;
mod tlb;
mod wait;

pub use cop0::register;
pub use processor::Vr4300;
pub use wait::WaitCounts;

/// What [`Bus::read`] and [`Bus::read_line`] return when no answer ever comes. The processor then does nothing
/// until a cold or a soft reset, which is also so in a savestate. An NMI does not help (14.1). Time goes on with each run.
/// **A write that gets no answer is not covered,** as it is not known what the processor does then.
pub const NO_ANSWER: u32 = u32::MAX;

/// How far behind the processor's time [`Bus::write`] and the two like it can be, in cycles. A write waits while an
/// instruction is in EX. The longest one, DDIV, needs 69 cycles there (table 3-12), which are 68 more than usual. The
/// write was not due at the boundary before, so it is at least 1 cycle after that. After the boundary at the end
/// of EX, less time than that passes before the next one, or the bus is used.
pub const BEHIND: u64 = 67;

/// How far past the stop [`Vr4300::now`] can be, besides the longest answer. It is 13 for a store that misses the data
/// cache, if its access began 1 cycle before the stop. After its answer, there are 3 for the rest of the line and 1 to the cache,
/// 1 for the instruction's own cycle, 3 if the next address is not in the micro-TLB, and 6 until the turn of the fetch that
/// comes then. That turn is when the processor next does something, so it is its time while the fetch waits.
pub const AFTER_ANSWER: u64 = 13;

/// How many bytes an access that goes around the caches has. Its address is a multiple of that, but for the
/// instructions for parts of words (LWL, SDR and so on), which use [`Bus::write_masked`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// 8 bits.
    Byte,
    /// 16 bits.
    Half,
    /// 32 bits.
    Word,
    /// 64 bits.
    Double,
}

/// What the processor is connected to. Addresses are physical ones.
///
/// **`at` is the cycle at which the access begins: its address is on the SysAD bus.** Each call returns how many whole cycles later
/// the bus is done. [Where a run stops](crate#where-a-run-stops) says which times there can be, and in which order. The bus brings everything
/// that the access could see up to `at` before it answers. No call can be for a time at or after the stop, so nothing else is due before that.
///
/// **What the processor adds itself** is in tables 11-1 and 11-2 of the manual, but for the rows M and the transfer, which are the bus's:
/// - **Before `at`:** 1 cycle to find the miss, 1 to the write buffer, 1 or 2 to meet SClock, and 2 to SysAD. The third depends on the absolute time,
///   as cycle `c` starts at tick `2c` of the console's base time, and SClock has an edge at each tick `3r`.
///   If an earlier access still needs the bus then, `at` is when that is done. There is no other wait, and the bus rounds its own times to whole cycles.
/// - **After a read's answer:** 1 cycle from SysAD to the cache or the register.
///
/// **Writes wait in the processor's write buffer (4.9), while it goes on.** The bus is called when a write leaves the buffer. The
/// answer says how long SysAD needs for it, and not how long the processor waits: that is only when the buffer has no room, and before reads.
/// **Reads come after all earlier writes** (12.4.1). Only a dirty line that a miss replaces goes out after the read (12.5.2).
pub trait Bus {
    /// Reads, and returns the value and the time until all of it was on SysAD, or [`NO_ANSWER`]. The value is in the
    /// low bits, and the others do not matter. What the bus does with the rest of the word is its own matter.
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32);

    /// Writes the low bits of `value`. **It gets the whole register too,** as devices here can take more of it
    /// than the instruction says. It returns the time until the next access could begin. SWC1's value is the 32 bits that it stores.
    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32;

    /// Writes the bytes of the 8 at `address & !7` whose bits are set in `mask`, with bit 7 for the first byte. `value`
    /// has all 8, with the first one in its highest bits. It returns the time until the next access could begin. With 5 to 7
    /// bytes, the processor makes two writes of it: one of 4 bytes and one of the others (12.6.3).
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32;

    /// Fills a line of a cache: 4 words for data, and 8 for instructions, in order from the line's first one, which
    /// `address` is the address of. Or it returns [`NO_ANSWER`].
    ///
    /// **For instructions, it returns the time until all 8 words were on SysAD.** The processor uses none before that (4.6.3).
    /// **For data, it is the time until the first 2 words were.** These are the ones with what the instruction needs, and the
    /// others come after them (12.12.2). The processor goes on after a load then (11.3.2), and counts 3 cycles for the others. No other access can
    /// begin before these.
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32;

    /// Writes back a line of the data cache. It returns the time until the next access could begin. CACHE can also write back a line of the
    /// instruction cache, for tests. It is two of these, one after the other.
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32;

    /// The time at which the processor has to stop and return, as something else has to happen. **It can be too
    /// early, and never too late.** Any call above can make it earlier, so it is looked at again after each one.
    ///
    /// **It is never before the `at` of the last call:** what an access does cannot be due before the access. If it is, that is a fault of
    /// the bus. Debug builds panic, and others take that `at` for it.
    fn stop_at(&self) -> u64;

    /// The interrupt pins now, as they are in Cause: bit 0 is IP2, and bit 4 is IP6. The timer's is the
    /// processor's own. They change only in a call above, in [`Bus::pass_stop`], or while the processor is not running.
    fn interrupts(&self) -> u8;

    /// **The processor has reached [`Bus::stop_at`], and asks whether it has to return.** The bus may do what is due then itself, and
    /// say `true`: the processor goes on as if it had returned and been run again, and looks at the stop and the pins again first.
    /// `false` makes it return, and the bus must not have done anything then. `waiting` says that it goes around a loop that waits
    /// ([`Vr4300::waits_until`]). It is only asked at the bus's own stop, and not at the `until` of [`Vr4300::run`]. The default always returns.
    fn pass_stop(&mut self, waiting: bool) -> bool {
        let _ = waiting;
        false
    }

    /// **Whether a loop that waits may repeat an access of 32 bits to this address** ([`crate`]'s waits): it takes the same time whenever it comes, but for the
    /// wait for the bus's clock. A read gives what follows from [`Bus::kept`] and [`Bus::raised`], and a write only changes [`Bus::kept`], in a way that
    /// follows from the value and from these two. The default is none.
    fn repeats(&self, address: u32) -> bool {
        let _ = address;
        false
    }

    /// What accesses that a loop may repeat can change. Nothing else changes it but a call above. It is looked at right after such an access.
    fn kept(&self) -> u32 {
        0
    }

    /// What such accesses, and the interrupt pins together with [`Bus::kept`], depend on, and others change: while the processor is not running, or in
    /// [`Bus::pass_stop`].
    fn raised(&self) -> u32 {
        0
    }

    /// Whether the answer to the last [`Bus::read`] or [`Bus::read_line`] was an error: a bus error exception (6.4.9). It is called once, right
    /// after each of them and before anything else, unless that returned [`NO_ANSWER`]. What was read is not used then.
    /// A console that never answers with one leaves this out.
    fn failed(&mut self) -> bool {
        false
    }

    /// Direct contiguous RDRAM pointer and size in bytes for fast HLE mode, if straight plain RDRAM is active.
    fn fastmem_rdram(&mut self) -> Option<(*mut u8, u32)> {
        None
    }

    /// Safe direct contiguous RDRAM slice for portable fast HLE interpretation, if straight plain RDRAM is active.
    fn fastmem_rdram_slice(&mut self) -> Option<&mut [u8]> {
        None
    }

    /// Ensures the RDP has finished any pending RDRAM writes before fast HLE CPU execution reads or writes RDRAM.
    fn fastmem_prepare_rdp(&mut self) {}

    /// Bitmask of 128 KiB RDRAM regions that currently have pending RDP GPU writes (1 bit per 128 KiB).
    fn fastmem_rdp_write_mask(&self) -> u64 {
        0
    }

    /// Ensures any pending RDP GPU writes overlapping `[phys, phys + len)` have completed in RDRAM.
    fn fastmem_prepare_rdp_range(&mut self, _phys: u32, _len: u32, _write: bool) {}

    /// A number that is another one after each change of what the RDP will still write to RDRAM.
    fn fastmem_rdp_changes(&self) -> u64 {
        0
    }

    /// Whether the RDP will still write to any of these bytes of RDRAM. The answer is good until [`Bus::fastmem_rdp_changes`] is another number.
    fn fastmem_rdp_writes(&self, _phys: u32, _len: u32) -> bool {
        true
    }

    /// Whether reads at this address outside of RDRAM do nothing, and give the same from cycle `at` to [`Bus::stop_at`]. Then a loop that waits
    /// for another answer can be passed up to there.
    fn fastmem_is_steady(&self, _at: u64, _phys: u32) -> bool {
        false
    }

    /// Whether an access to this address outside of RDRAM neither starts nor continues anything that uses RDRAM. Then the pages that the
    /// processor wrote need not be told before it ([`Bus::fastmem_commit_dirty`]).
    fn fastmem_is_apart(&self, _phys: u32, _write: bool) -> bool {
        false
    }

    /// Marks the 4 KiB RDRAM pages set in `dirty_pages` as written by the CPU (for RDP coherence) and clears `dirty_pages`.
    fn fastmem_commit_dirty(&mut self, _dirty_pages: &mut [u64; 32]) {}

    /// Returns and clears the bitmask of 4 KiB RDRAM pages written by DMA (PI/SP/SI) since the last call, if any.
    fn fastmem_take_dma_dirty(&mut self) -> Option<[u64; 32]> {
        None
    }
}
