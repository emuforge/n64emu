//! The parallel interface (PI): its registers, DMA, and how long things take. What is on the bus is
//! [`crate::parts::Cartridge`]'s.
//!
//! **Source:** n64brew's Parallel Interface page, and its Memory map for direct accesses. What is a guess is named.

use forge_state::{state_enum, state_struct};

use crate::{time::NEVER, timing::PI_ADDRESS};

/// The most bytes in one block of a DMA: the PI's own buffer.
pub(crate) const BLOCK: usize = 128;
/// A block ends where a row of the memory does.
const ROW: u32 = 0x800;
/// What is read where a length is written.
const LENGTH_READ: u32 = 0x7F;

/// How the bus is used. There is one of these for each domain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Domain {
    pub(crate) latency: u8,
    pub(crate) pulse: u8,
    pub(crate) page: u8,
    pub(crate) release: u8,
}
state_struct!(Domain { latency, pulse, page, release });

impl Domain {
    /// How long it takes to put an address on the bus, until the first 16 bits can be moved.
    fn latch(self) -> u64 {
        PI_ADDRESS + u64::from(self.latency) + 1
    }

    /// How long 16 bits take.
    fn half(self) -> u64 {
        u64::from(self.pulse) + 1 + u64::from(self.release) + 1
    }

    /// How many bytes are moved at the most before an address is put on the bus again.
    fn page(self) -> u32 {
        4 << self.page
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Direction {
    #[default]
    ToMemory,
    ToBus,
}
state_enum!(Direction { ToMemory, ToBus });

/// The part of a DMA that is done now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Nothing.
    #[default]
    Idle,
    /// A block is on the bus.
    Block,
    /// The last block is being written to the memory.
    Ending,
}
state_enum!(Stage { Idle, Block, Ending });

/// A piece of a block, with the address that is on the bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) latched: u32,
    pub(crate) offset: u32,
    pub(crate) bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pi {
    pub(crate) memory: u32,
    pub(crate) bus: u32,
    pub(crate) domains: [Domain; 2],
    /// An access or a DMA came while another DMA was running.
    error: bool,
    /// Until when a direct write lasts, and what it writes.
    write_until: u64,
    written: u32,
    /// What is read where a length was written last.
    length_read: u32,

    pub(crate) stage: Stage,
    pub(crate) direction: Direction,
    /// When it ends, and when the block came on the bus.
    until: u64,
    since: u64,
    /// How many bytes are left, with those of this block.
    left: u32,
    /// This is the first block, and where the buffer begins to be used in it: where the memory's address is in
    /// its 8 bytes. It stays so when that is changed.
    first: bool,
    skip: u32,
    /// How many bytes the block has, and how many of them are moved on the bus: an even number.
    size: u32,
    /// The address that is on the bus, and how many bytes were moved since.
    latched: u32,
    offset: u32,
    /// Nothing is on the bus yet for this DMA.
    fresh: bool,
    /// What goes to the bus.
    pub(crate) buffer: [u8; BLOCK],
}
state_struct!(Pi {
    memory,
    bus,
    domains,
    error,
    write_until,
    written,
    length_read,
    stage,
    direction,
    until,
    since,
    left,
    first,
    skip,
    size,
    latched,
    offset,
    fresh,
    buffer,
});

impl Default for Pi {
    fn default() -> Self {
        Self {
            memory: 0,
            bus: 0,
            domains: [Domain::default(); 2],
            error: false,
            write_until: 0,
            written: 0,
            length_read: LENGTH_READ,
            stage: Stage::Idle,
            direction: Direction::ToMemory,
            until: NEVER,
            since: 0,
            left: 0,
            first: false,
            skip: 0,
            size: 0,
            latched: 0,
            offset: 0,
            fresh: false,
            buffer: [0; BLOCK],
        }
    }
}

impl Pi {
    /// Which domain's settings an address uses. **n64brew's two pages do not agree about 05000000 to 05FFFFFF:** its Memory
    /// map says domain 1, and the PI's page says domain 2, with a table for it. That one is taken, which is a guess.
    fn domain(&self, address: u32) -> Domain {
        match address >> 24 {
            0x05 | 0x08..=0x0F => self.domains[1],
            _ => self.domains[0],
        }
    }

    /// When the DMA's next step is.
    pub(crate) fn next(&self) -> u64 {
        self.until
    }

    /// A direct write is still on the bus. Then a read gives what it writes, and another write is lost.
    pub(crate) fn writing(&self, now: u64) -> Option<u32> {
        (now < self.write_until).then_some(self.written)
    }

    /// How long a direct access takes. It has 32 bits: 16 at the address and 16 at the next one. **Guess: one
    /// during a DMA is as at any other time,** and does not change how long the DMA takes.
    pub(crate) fn direct(&mut self, address: u32) -> u64 {
        let domain = self.domain(address);
        if self.stage == Stage::Idle {
            self.bus = address.wrapping_add(4) & !1;
        } else {
            self.error = true;
        }
        domain.latch() + domain.half() * 2
    }

    /// A direct write goes on by itself.
    pub(crate) fn write_direct(&mut self, now: u64, address: u32, value: u32) -> u64 {
        self.write_until = now + self.direct(address);
        self.written = value;
        self.write_until
    }

    /// Reads a register. `interrupt` is the MI's.
    pub(crate) fn read(&self, now: u64, register: u32, interrupt: bool) -> u32 {
        let domain = |n: usize, what: u32| {
            let Domain { latency, pulse, page, release } = self.domains[n];
            u32::from([latency, pulse, page, release][what as usize])
        };
        match register {
            0 => self.memory,
            1 => self.bus_now(now),
            2 => LENGTH_READ,
            3 => self.length_read,
            4 => {
                u32::from(interrupt) << 3
                    | u32::from(self.error) << 2
                    | u32::from(now < self.write_until) << 1
                    | u32::from(self.stage != Stage::Idle)
            }
            5..=8 => domain(0, register - 5),
            9..=12 => domain(1, register - 9),
            // Nothing is known about these
            _ => 0,
        }
    }

    /// Writes one of the registers that do nothing else. The others are [`Pi::start`], [`Pi::stop`] and the MI's.
    pub(crate) fn write(&mut self, register: u32, value: u32) {
        let byte = value as u8;
        match register {
            // **Guess:** these can be changed during a DMA, which then goes on from there
            0 => self.memory = value & 0xFF_FFFE,
            1 => self.bus = value & !1,
            5..=12 => {
                let domain = &mut self.domains[usize::from(register >= 9)];
                match (register - 5) % 4 {
                    0 => domain.latency = byte,
                    1 => domain.pulse = byte,
                    2 => domain.page = byte & 0xF,
                    _ => domain.release = byte & 3,
                }
            }
            _ => {}
        }
    }

    /// Whether a DMA can begin. **Guess:** one that comes during another is lost, and sets the error.
    pub(crate) fn can_start(&mut self) -> bool {
        let idle = self.stage == Stage::Idle;
        self.error |= !idle;
        idle
    }

    /// Begins a DMA. It waits for a direct write (a guess), and then for `wait`: the time that the memory needs.
    pub(crate) fn start(&mut self, direction: Direction, length: u32) {
        self.direction = direction;
        self.left = (length & 0xFF_FFFF) + 1;
        self.first = true;
        self.fresh = true;
        self.length_read = if direction == Direction::ToMemory && self.left < 8 {
            LENGTH_READ - (self.memory & 7)
        } else {
            LENGTH_READ
        };
        self.find_size();
        self.stage = Stage::Block;
    }

    /// Where the buffer begins to be used in this block.
    pub(crate) fn skipped(&self) -> u32 {
        self.skip
    }

    /// How many bytes the next block has.
    fn find_size(&mut self) {
        self.skip = if self.first { self.memory & 7 } else { 0 };
        let row = ROW - self.memory % ROW;
        self.size = self.left.min(BLOCK as u32 - self.skipped()).min(row);
    }

    /// How many bytes of this block are moved on the bus. It only moves 16 bits at a time.
    pub(crate) fn moved(&self) -> u32 {
        self.size.next_multiple_of(2)
    }

    /// **Which bytes of the buffer are written to the memory,** or read from it, and the memory's address for the first of them. This has
    /// the faults that the page describes: the first block ends too early when it does not begin at a multiple of 8, as
    /// the bytes that were skipped are counted too. An odd length is rounded up, but not in the first
    /// block, unless it reaches the end of the buffer.
    ///
    /// **Guess:** a DMA to the bus uses the same bytes. Nobody looked at that on a console yet, as the page says.
    pub(crate) fn kept(&self) -> (std::ops::Range<u32>, u32) {
        let skipped = self.skipped();
        let full = skipped + self.moved() == BLOCK as u32;
        let end = if self.first && !full { self.size } else { self.moved() };
        (skipped.min(end)..end, self.memory)
    }

    /// The next piece of this block on the bus, from `done` bytes on. A new address is put there when a DMA
    /// begins and at each page. `None` when the block is done.
    pub(crate) fn piece(&mut self, done: u32) -> Option<Piece> {
        let left = self.moved().checked_sub(done).filter(|&left| left > 0)?;
        let page = self.domain(self.bus).page();
        let at = self.bus % page;
        if self.fresh || at == 0 {
            (self.latched, self.offset, self.fresh) = (self.bus, 0, false);
        }
        let bytes = left.min(page - at);
        let piece = Piece { latched: self.latched, offset: self.offset, bytes };
        self.offset = self.offset.wrapping_add(bytes);
        self.bus = self.bus.wrapping_add(bytes);
        Some(piece)
    }

    /// How long this block takes up to a number of bytes.
    fn time(&self, bytes: u32) -> u64 {
        let (mut time, mut done, mut address) = (0, 0, self.bus);
        let mut fresh = self.fresh;
        while done < bytes {
            let domain = self.domain(address);
            let at = address % domain.page();
            if fresh || at == 0 {
                time += domain.latch();
                fresh = false;
            }
            let now = (bytes - done).min(domain.page() - at);
            time += domain.half() * u64::from(now / 2);
            done += now;
            address = address.wrapping_add(now);
        }
        time
    }

    /// This block comes on the bus at a time.
    pub(crate) fn begin_block(&mut self, at: u64) {
        self.since = at.max(self.write_until);
        self.until = self.since + self.time(self.moved());
    }

    /// PI_CART_ADDR as it moves on.
    fn bus_now(&self, now: u64) -> u32 {
        if self.stage != Stage::Block {
            return self.bus;
        }
        let passed = now.saturating_sub(self.since);
        // Only the halves that are done
        let done = (0..self.moved() / 2).take_while(|n| self.time((n + 1) * 2) <= passed).count();
        self.bus.wrapping_add(done as u32 * 2)
    }

    /// A block was moved, and the registers go on. It says whether there is another one.
    pub(crate) fn end_block(&mut self) -> bool {
        let next = self.memory + self.moved();
        let next = if self.first { next.next_multiple_of(8) } else { next };
        self.memory = next & 0xFF_FFFE;
        self.left -= self.size;
        self.first = false;
        self.find_size();
        self.left > 0
    }

    /// The last block is being written to the memory until then.
    pub(crate) fn begin_ending(&mut self, until: u64) {
        (self.stage, self.until) = (Stage::Ending, until);
    }

    /// A DMA is over, or is stopped.
    pub(crate) fn stop(&mut self) {
        (self.stage, self.until) = (Stage::Idle, NEVER);
    }

    /// Writing bit 0 of PI_STATUS. **Guess:** it clears the error too, and there is no interrupt.
    pub(crate) fn reset(&mut self) {
        self.stop();
        self.error = false;
    }

    /// Whether it can be like this at this time.
    pub(crate) fn is_sane(&self, now: u64) -> bool {
        let last = now + (1 << 32);
        let block = match self.stage {
            Stage::Idle => self.until == NEVER,
            _ => {
                (now..=last).contains(&self.until)
                    && self.since <= last
                    && matches!(self.skip, 0 | 2 | 4 | 6)
                    && self.size <= BLOCK as u32 - self.skipped()
                    && self.size <= self.left.max(1)
                    && self.left <= 1 << 24
                    && (self.stage == Stage::Ending || self.size > 0)
            }
        };
        block
            && self.memory & !0xFF_FFFE == 0
            && self.bus & 1 == 0
            && self.write_until <= last
            && self.domains.iter().all(|d| d.page < 16 && d.release < 4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What most cartridges use, as the page has it.
    const USUAL: Domain = Domain { latency: 64, pulse: 18, page: 7, release: 3 };

    /// Runs a DMA to the memory, and gives each block: the bytes of the buffer that are written, where, and how long it took.
    fn blocks(pi: &mut Pi, length: u32) -> Vec<(std::ops::Range<u32>, u32, u64)> {
        pi.domains[0] = USUAL;
        pi.start(Direction::ToMemory, length - 1);
        let mut all = Vec::new();
        loop {
            pi.begin_block(1000);
            let (kept, memory) = pi.kept();
            all.push((kept, memory, pi.next() - 1000));
            let mut done = 0;
            while let Some(piece) = pi.piece(done) {
                done += piece.bytes;
            }
            if !pi.end_block() {
                return all;
            }
        }
    }

    fn written(memory: u32, length: u32) -> Vec<(std::ops::Range<u32>, u32)> {
        let mut pi = Pi { memory, bus: 0x1000_0000, ..Pi::default() };
        blocks(&mut pi, length).into_iter().map(|(kept, memory, _)| (kept, memory)).collect()
    }

    #[test]
    fn a_dma_that_is_aligned_moves_all_of_its_bytes_in_blocks_of_128() {
        assert_eq!(written(0x1000, 300), [(0..128, 0x1000), (0..128, 0x1080), (0..44, 0x1100)]);
    }

    #[test]
    fn a_block_ends_where_a_row_of_the_memory_ends() {
        // The page's example
        assert_eq!(written(0x1_47E0, 128), [(0..0x20, 0x1_47E0), (0..96, 0x1_4800)]);
    }

    #[test]
    fn the_first_block_loses_as_many_bytes_at_its_end_as_it_skips() {
        // The page's examples: only two of 8 bytes, and a hole of 6 bytes at 122 to 127
        assert_eq!(written(0x1006, 8), [(6..8, 0x1006)]);
        assert_eq!(written(0x1006, 1024)[..2], [(6..122, 0x1006), (0..128, 0x1080)]);
        // What ends before it begins writes nothing
        assert_eq!(written(0x1006, 4), [(4..4, 0x1006)]);
    }

    #[test]
    fn an_odd_length_is_rounded_up_but_for_a_first_block_that_does_not_fill_the_buffer() {
        for (memory, length, last) in
            [(0x1000, 125, 125), (0x1000, 127, 128), (0x1006, 119, 119), (0x1006, 121, 122)]
        {
            assert_eq!(written(memory, length)[0].0.end, last, "{memory:x} {length}");
        }
        assert_eq!(written(0x1000, 129), [(0..128, 0x1000), (0..2, 0x1080)]);
    }

    #[test]
    fn the_registers_go_on_after_a_dma_so_that_another_can_follow() {
        let mut pi = Pi { memory: 0x1002, bus: 0x1000_0000, ..Pi::default() };
        blocks(&mut pi, 3);
        assert_eq!([pi.memory, pi.bus], [0x1008, 0x1000_0004]);
        // Only a short DMA shows where it began
        assert_eq!(pi.read(0, 3, false), 0x7D);
        blocks(&mut pi, 8);
        assert_eq!(pi.read(0, 3, false), 0x7F);
        assert_eq!([pi.memory, pi.bus], [0x1010, 0x1000_000C]);
    }

    #[test]
    fn the_settings_say_how_long_a_dma_takes_and_where_addresses_are_put_on_the_bus() {
        let mut pi = Pi { bus: 0x1000_01FC, ..Pi::default() };
        // 4 bytes, then a new page with 124 bytes. Then no address, as it is the same page.
        let all = blocks(&mut pi, 256);
        let (latch, half) = (PI_ADDRESS + 65, 19 + 4);
        assert_eq!(all[0].2, latch * 2 + half * 64);
        assert_eq!(all[1].2, half * 64);
        assert_eq!((pi.latched, pi.offset), (0x1000_0200, 252));
    }

    #[test]
    fn the_address_on_the_bus_moves_on_during_a_block_and_the_memory_s_does_not() {
        let mut pi = Pi { bus: 0x1000_0000, memory: 0x1000, ..Pi::default() };
        pi.domains[0] = USUAL;
        pi.start(Direction::ToMemory, 127);
        pi.begin_block(100);
        let first = 100 + PI_ADDRESS + 65 + 23;
        assert_eq!(pi.read(first - 1, 1, false), 0x1000_0000);
        assert_eq!(pi.read(first, 1, false), 0x1000_0002);
        assert_eq!(pi.read(first + 23, 1, false), 0x1000_0004);
        assert_eq!(pi.read(first + 23, 0, false), 0x1000);
    }

    #[test]
    fn a_dma_that_comes_during_another_is_lost_and_sets_the_error_until_a_reset() {
        let mut pi = Pi::default();
        pi.start(Direction::ToBus, 7);
        pi.begin_block(0);
        assert!(!pi.can_start());
        assert_eq!(pi.read(0, 4, false), 0b101);
        pi.reset();
        assert_eq!(pi.read(0, 4, true), 0b1000);
    }

    #[test]
    fn each_setting_of_each_domain_is_read_as_it_was_written_with_its_own_bits() {
        let mut pi = Pi::default();
        for register in 5..=12 {
            pi.write(register, 0xFFFF_FFFF);
        }
        let all: Vec<u32> = (5..=12).map(|register| pi.read(0, register, false)).collect();
        assert_eq!(all, [0xFF, 0xFF, 0xF, 3, 0xFF, 0xFF, 0xF, 3]);
        // The addresses have no lowest bit
        pi.write(0, 0xFFFF_FFFF);
        pi.write(1, 0xFFFF_FFFF);
        assert_eq!([pi.read(0, 0, false), pi.read(0, 1, false)], [0xFF_FFFE, 0xFFFF_FFFE]);
    }
}
