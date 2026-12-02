//! **How long things take.** What no source says is a guess, and all these guesses are here,
//! so that a measurement can replace one without a search for it. They are in cycles of the RCP (62.5 MHz, 16 ns),
//! where nothing else is said.
//!
//! Some of them were fitted to our own measurements on one console, the owner's, or measured there in part ([`READ_ANSWER`],
//! [`BURST_GAP`], [`RSP_DMA_START`], [`PI_ADDRESS`], [`SAMPLE_MORE`] and [`NINTH_BITS`]); the others were not measured by us.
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
/// From what is read to its first word on SysAD. **Fitted to one console, the owner's** (US, NTSC: record `m1-2026-12-01`,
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
/// What is between two bursts of one transfer: nothing. **Fitted to one console, the owner's** (record `m2-2026-12-01`, our
/// program `tools/console/m2.c`): with [`RSP_DMA_START`], the RSP's DMA of 4096 bytes takes 493 Count ticks at the least, where the console
/// took 492. With 1, as before, it took 517. n64brew's 1 MiB by the RSP's DMA (2.58 ms, on its MIPS Interface page) still comes out within
/// 3%, and the same test compares it.
pub(crate) const BURST_GAP: u32 = 0;
/// From the start of a row of the RSP's DMA to its first request to the memory. **Fitted to one console, the owner's**
/// (record `m2-2026-12-01`): DMAs of 8, 128 and 4096 bytes took 40, 56 and 492 Count ticks at the least there, and 37, 49
/// and 493 in n64emu. The program sees the end only at its reads of SP_STATUS, which come every 12 ticks or so, and any value from 20 to
/// 30 gives the same; 25 is the middle. Without it, 8 and 128 bytes took 25 ticks, as they ended before the first read.
pub(crate) const RSP_DMA_START: u64 = 25;
/// What an access waits for at the most while the RDP draws: half of a whole burst, as it can come at any time in one.
/// How often the RDP uses the memory is not known.
pub(crate) const RDP_WAIT: u64 = 8;

// The parallel bus. The settings of its domains say most of it.

/// How long the PI takes to put an address on the bus, before LAT. n64brew's Parallel Interface page says that ALE_L is high for at
/// least 14 cycles. **Fitted to one console, the owner's** (record `m2-2026-12-01`): DMAs of 128 and 512 bytes from the
/// cartridge, with the boot's settings (LAT 40h, PWD 12h, PGS 7, RLS 3) and one address each, took 1209 and 4577 Count ticks at the least
/// there, and 1214 and 4573 in n64emu with 45. With 14 they took 1190 and 4549. The program sees the end only at its reads of PI_STATUS,
/// so values near 45 give the same. Where the 31 cycles more than ALE_L are spent is not known.
pub(crate) const PI_ADDRESS: u64 = 45;

// The serial bus. No page that was used says how fast it is. n64brew's PIF-NUS page has a 16 MHz clock from the RCP to the
// PIF, which would be 4 cycles, but not how many of them a bit takes.

/// How long one bit takes between the SI and the PIF. It is 8 of those clocks.
pub(crate) const SI_BIT: u64 = 32;
/// The bits that name an access and its address, and the answer to them. n64brew's Serial Interface page has 2 and 9,
/// and an answer. Its length is a guess.
pub(crate) const SI_HEAD: u64 = 12;

// The sound.

/// **How many video clocks a sample has, besides what DACRATE says: one, measured on one console, the owner's**
/// (record `m2-2026-12-01`, our program `tools/console/m2.c`). n64brew's Audio Interface page contradicts itself: its rule
/// is "one more than this number", which is 1104 clocks for DACRATE 1103, and 44,096 Hz on NTSC, and its example for that value is
/// 44,136 Hz, which is 1103 clocks. The program played buffers at DACRATE 1103 and 599, and found 1.178 and 1.034 clocks more than
/// DACRATE from two lengths, without knowing either clock's rate: the rule, and not the example.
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

/// **What a write that is not the RDP's puts in the ninth bits: each byte that it writes gets bit 0 of the second byte of its 16 bits, as
/// that byte is on the bus.** Measured in part on one console, the owner's (record `m2-2026-12-01`, our program
/// `tools/console/m2.c`, read in the MI's EBus mode): bytes of 7Fh give bits that are set, and bytes of 80h and 00h bits that are clear,
/// whether they are written with SB, SH, SW, SD, a cache line, the PI's DMA or the RSP's. Bytes of 7Fh written one at a time with SB give
/// 5 for each word: set for the second and the fourth byte (with the first byte's bit as bit 3, as the core has them). A byte that SB
/// writes has 0 beside it on the bus (as the byte lanes on VI_ORIGIN showed in the same record), and this rule gives exactly that.
/// **Guesses:** which bit of the byte it is (any of bits 0 to 6 fits; bit 0 is the one that a 16-bit pixel has for its coverage, which the
/// two ninth bits extend), and that the bit that is not written stays: the other way ([`crate::NinthBits::OwnByte`]), where both bits of
/// the 16 bits are written, each from its own byte, fits the record as well. n64brew's MIPS Interface page says that it "appears to
/// default to the sign extension of each byte", which the record contradicts: bytes of 80h give clear bits.
pub(crate) const NINTH_BITS: crate::NinthBits = crate::NinthBits::OddByte;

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
