//! **How long things take.** What no source says is a guess, and all these guesses are here,
//! so that a measurement can replace one without a search for it. They are in cycles of the RCP (62.5 MHz, 16 ns),
//! where nothing else is said.
//!
//! One of them was fitted to our own measurement on one console, the owner's ([`READ_ANSWER`]); the others were not measured by us.
//! `docs/hw/memory-and-bus.md` and the pages beside it say more about each.

// What the data sheet of NEC's uPD488170L says (1995 data book, page 299 and 298), in clocks of 4 ns. An RCP cycle has 4.

/// From the start of a request to the start of what is read, when the row is open.
pub(crate) const READ_HIT: u32 = 10;
/// The same for a write.
pub(crate) const WRITE_HIT: u32 = 4;
/// What another open row adds, when nothing was written to it.
pub(crate) const MISS_CLEAN: u32 = 22;
/// What it adds when it was written to.
pub(crate) const MISS_DIRTY: u32 = 30;
/// What has to pass after a read.
pub(crate) const AFTER_READ: u32 = 2;
/// What has to pass after a write to the same chip. **Guess:** the RI waits for it with any chip.
pub(crate) const AFTER_WRITE: u32 = 4;
/// How long 8 bytes take.
pub(crate) const OCTBYTE: u32 = 4;

// Guesses about the way from the processor to the memory. They were chosen so that n64brew's measurements come out (its
// MIPS Interface page: 1 MiB is filled by 64-bit writes in 25.7 ms, and by repeated ones in 3.80 ms). A test
// compares them. How the sums are made up is a guess all the same.

/// From the first cycle on SysAD to the request of a read.
pub(crate) const READ_REQUEST: u64 = 4;
/// From what is read to its first word on SysAD. **Fitted to one console, the owner's** (US, NTSC: n64-bench/console/m1-2026-12-01.txt,
/// from our program `tools/console/m1.c`): 7 in place of 2 makes the least times of a load that misses the data cache 18, 18 and 19 Count ticks
/// at its three phases, where the console had 18, 19 and 19, and of an uncached load 17, 18 and 18, as on the console. 6 and 8 are farther off.
/// The record gives only the sum of the way there and back: [`READ_REQUEST`] at 9 gives the same least times, and how the sum is split is a
/// guess. No read is in n64brew's three measurements above.
pub(crate) const READ_ANSWER: u64 = 7;
/// From the first cycle on SysAD to the request of a write.
pub(crate) const WRITE_REQUEST: u64 = 6;
/// From the end of a write to when the processor's next access can begin.
pub(crate) const WRITE_REST: u64 = 3;
/// **In cycles of the processor:** an access to a register of the RCP, and to the RSP's memories. n64brew's
/// Memory map says 5 to 6, and that it can be more.
pub(crate) const REGISTER: u32 = 6;
/// **In cycles of the processor:** one to a register of the MI. The same page says about 2.
pub(crate) const MI_REGISTER: u32 = 2;

// Guesses about who waits for whom.

/// The most bytes that one request moves. n64brew's RDRAM Interface page says so.
pub(crate) const BURST: u32 = 128;
/// What is between two bursts of one transfer. It was chosen so that n64brew's time for 1 MiB by the RSP's DMA comes out (2.58 ms, on
/// its MIPS Interface page). The same test compares it.
pub(crate) const BURST_GAP: u32 = 1;
/// What an access waits for at the most while the RDP draws: half of a whole burst, as it can come at any time in one.
/// How often the RDP uses the memory is not known.
pub(crate) const RDP_WAIT: u64 = 8;

// The parallel bus. The settings of its domains say most of it.

/// How long the PI takes to put an address on the bus. n64brew's Parallel Interface page says that ALE_L is high for at
/// least 14 cycles. That this is all of it is a guess.
pub(crate) const PI_ADDRESS: u64 = 14;

// The serial bus. No page that was used says how fast it is. n64brew's PIF-NUS page has a 16 MHz clock from the RCP to the
// PIF, which would be 4 cycles, but not how many of them a bit takes.

/// How long one bit takes between the SI and the PIF. It is 8 of those clocks.
pub(crate) const SI_BIT: u64 = 32;
/// The bits that name an access and its address, and the answer to them. n64brew's Serial Interface page has 2 and 9,
/// and an answer. Its length is a guess.
pub(crate) const SI_HEAD: u64 = 12;

// The sound.

/// **How many video clocks a sample has, besides what DACRATE says.** n64brew's Audio Interface page contradicts itself. **Its rule
/// is "one more than this number",** which is 1104 clocks for DACRATE 1103, and 44,096 Hz on NTSC. **Its example for that value is 44,136 Hz,**
/// which is 1103 clocks, and would be 0 here. The rule is taken, as H_TOTAL and the PI's settings count in this way too. A guess.
pub(crate) const SAMPLE_MORE: u64 = 1;

// The RDP. Its real time depends on its pipeline and on the memory. These only make the time grow with the work.

/// How many 64-bit words the buffer for commands has.
pub(crate) const COMMAND_BUFFER: usize = 128;
/// How many words are fetched together at the most.
pub(crate) const COMMAND_BATCH: usize = 16;
/// What each 64-bit word of a command takes.
pub(crate) const COMMAND_WORD: u64 = 1;
/// What each line of something that is drawn takes, beside its dots.
pub(crate) const COMMAND_LINE: u64 = 4;
/// What a full sync takes after everything else is done.
pub(crate) const SYNC_FULL: u64 = 64;
/// For how many dots a cycle is enough when the RDP fills or copies.
pub(crate) const FILLED_DOTS: u64 = 4;

// What no page says about RDRAM's registers. A developer can choose the other way for each ([`crate::Guesses`]).

/// **A read of a chip's register that no chip answers gives 0, and does not hang.** No page says it for registers. n64brew's RDRAM Interface
/// page says it for the memory ("reads will return zero"), and its RDRAM page that a chip answers register reads only after it was given an
/// id and turned on. That the RI does the same for both is the likelier reading.
pub(crate) const REGISTERS_WITHOUT_CHIP_HANG: bool = false;

/// **A read of a cache line in the registers' range is answered.** The Memory map says that "the RDRAM area" is the only one that answers
/// cached accesses, in its section about the memory alone, and does not say whether it means the registers. The RI page says that the RI
/// turns every access from 00000000 to 03FFFFFF into RDRAM's packets, which is the likelier reading. A chip's register has 32 bits, so the
/// line has its word first and 0 after it, which is a guess.
pub(crate) const REGISTER_LINES_HANG: bool = false;

/// **A write that a chip takes late reaches the register as its address says, and does not move on: no.** n64brew's RDRAM page
/// gives the register table (Delay at 08) and the RI page two examples with Delay at 08. Its list of the boot code's steps writes Delay to
/// A3F80004, which is DeviceId in that table, and its section about resets says that the chip then reads "halfway between two words". The
/// other way, which a developer can choose, reads that as the late bytes being the next register's (`Guesses::late_writes_take_next_register`):
/// then a write to 04 that comes 6 bytes late is one to Delay. Nothing else says so, and the table is the plainer reading.
pub(crate) const LATE_WRITES_TAKE_NEXT_REGISTER: bool = false;

/// **What a 32-bit write in the MI's normal mode puts in the half of the bus that the address does not choose: the same word.** A chip takes
/// the first 4 bytes, the upper half, so this is what a write to a register at 4 in its 8 bytes (DeviceId, Mode, RefRow) gives it. n64brew's
/// MIPS Interface page says that normal mode is right only for registers at even offsets, but its table for the repeat mode shows a 32-bit write
/// as its word in both halves, and 8 and 16 bits as the same after the processor shifted them. That the bus has this in normal mode too is
/// the likelier reading: then only reads of such registers need the upper mode, as the MI chooses the half. The other ways, which a developer
/// can choose, are zeros and what the last such write had there (`Guesses::odd_register_writes`).
pub(crate) const ODD_REGISTER_WRITES: crate::OddRegisterWrites = crate::OddRegisterWrites::Both;

// Limits. They are choices, so that each frame ends, and say nothing about the console.

/// The shortest line of the picture, in video clocks.
pub(crate) const SHORTEST_LINE: u64 = 256;
/// The shortest time between two samples, in video clocks. A bit of the sound's clock has to be 66 times
/// faster than its samples (n64brew, Audio Interface), and it takes two clocks at least.
pub(crate) const SHORTEST_SAMPLE: u64 = 132;
/// **In ticks:** a frame is at least this long (5 ms). Where pictures come faster, some of them are in no frame.
pub(crate) const SHORTEST_FRAME: u64 = super::time::TICKS / 200;
/// **In ticks:** and at most this (50 ms). The longest field that the registers allow has 43 ms.
pub(crate) const LONGEST_FRAME: u64 = super::time::TICKS / 20;
