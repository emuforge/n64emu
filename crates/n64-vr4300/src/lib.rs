//! The VR4300, the Nintendo 64's main processor: its instructions, pipeline stalls, caches, TLB and
//! timer. It knows the console only as a [`Bus`].
//!
//! **It leads.** The console calls it to run up to a time, and it calls the bus for each access that
//! leaves its caches. An instruction that the caches answer calls nothing.
//!
//! Time is in the processor's cycles since power-on (93.75 MHz, `PClock`). A reset does not set it back.
#![forbid(unsafe_code)]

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
/// **`at` is the cycle at which the access begins,** and each call returns how many cycles the processor
/// waits for it. The bus brings everything that the access could see up to `at` before it answers.
pub trait Bus {
    /// Reads. The value is in the low bits. What the bus does with the rest of the word is its own matter.
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32);

    /// Writes the low bits of `value`. **It gets the whole register too,** as devices here can take more of it
    /// than the instruction says.
    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32;

    /// Writes the bytes of the 8 at `address & !7` whose bits are set in `mask`, with bit 7 for the first byte.
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32;

    /// Fills a line of a cache: 4 words for data, and 8 for instructions, in order from the line's first one.
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32;

    /// Writes back a line of the data cache.
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32;

    /// The time at which the processor has to stop and return, as something else has to happen. **It can be too
    /// early, and never too late.** Any call above can make it earlier, so it is looked at again after each one.
    fn stop_at(&self) -> u64;

    /// The interrupt pins now, as they are in Cause: bit 0 is IP2, and bit 4 is IP6. The timer's is the
    /// processor's own. They change only in a call above, or while the processor is not running.
    fn interrupts(&self) -> u8;
}
