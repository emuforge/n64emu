// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/dma.cpp, io.cpp and rsp.hpp (the DMA).
//
// Copyright (c) 2004-2025 ares team, Near et al
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust. Each row starts at the exact
// time at which the one before it ended, RDRAM is used at a row's start, and the console says how
// long it takes.

//! The DMA between RDRAM and the RSP's memories. A transfer has rows, with a gap in RDRAM after
//! each. A second one can wait until the first has ended.

use forge_state::{state_enum, state_struct};

use crate::{Bus, Rsp};

/// Which way a transfer goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    /// There is no transfer.
    #[default]
    None,
    /// From RDRAM to DMEM or IMEM.
    Read,
    /// From DMEM or IMEM to RDRAM.
    Write,
}

/// What the registers say about a transfer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Transfer {
    /// Whether it uses IMEM, and not DMEM.
    pub imem: bool,
    /// The address there, below 4096. It wraps around within that memory.
    pub address: u16,
    /// The address in RDRAM, with 24 bits.
    pub ram_address: u32,
    /// The bytes in a row, less 8. In the registers, 1 to 7 more is the same.
    pub length: u16,
    /// The bytes between two rows in RDRAM.
    pub skip: u16,
    /// How many rows come after this one.
    pub count: u8,
}

/// What the length registers say after a transfer.
const LENGTH_AFTER: u16 = 0xff8;
/// RDRAM addresses have 24 bits.
const RAM_END: u32 = 1 << 24;

/// The DMA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dma {
    /// What was written to the registers, for the next transfer.
    pub pending: Transfer,
    /// The running one, or the last one. This is what the registers show.
    pub current: Transfer,
    /// Which way the running one goes.
    pub busy: Direction,
    /// Which way the one that waits goes.
    pub full: Direction,
    /// When its row ends, or `u64::MAX`.
    pub due: u64,
    /// What a row brings from RDRAM. It is in its memory when the row ends.
    pub row: Box<[u8; 4096]>,
}

impl Default for Dma {
    fn default() -> Self {
        Self {
            pending: Transfer::default(),
            current: Transfer::default(),
            busy: Direction::None,
            full: Direction::None,
            due: u64::MAX,
            row: Box::new([0; 4096]),
        }
    }
}

state_enum!(Direction { None, Read, Write });
state_struct!(Transfer { imem, address, ram_address, length, skip, count });
state_struct!(Dma { pending, current, busy, full, due, row });

impl Dma {
    /// Whether a transfer runs.
    pub fn is_busy(&self) -> bool {
        self.busy != Direction::None
    }

    /// Whether another one waits.
    pub fn is_full(&self) -> bool {
        self.full != Direction::None
    }
}

/// How many RCP cycles a row of this many bytes takes when nothing else uses RDRAM: 8 bytes in each
/// cycle, as in the base. [`Bus::dma_read`] and [`Bus::dma_write`] can use it.
#[must_use]
pub const fn row_cycles(bytes: usize) -> u32 {
    (bytes as u32).div_ceil(8)
}

impl Rsp {
    /// A length register was written. `value` is what is in it, and the transfer starts now if none
    /// is running.
    pub(crate) fn queue_dma<B: Bus + ?Sized>(
        &mut self,
        at: u64,
        direction: Direction,
        value: u32,
        bus: &mut B,
    ) {
        let dma = &mut self.dma;
        dma.pending.length = (value & 0xff8) as u16;
        dma.pending.count = (value >> 12) as u8;
        dma.pending.skip = (value >> 20 & 0xff8) as u16;
        dma.full = direction;
        if !dma.is_busy() {
            self.start_dma(at, bus);
        }
    }

    /// Starts the transfer that waits, if there is one.
    fn start_dma<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        if self.dma.is_full() {
            self.dma.current = self.dma.pending;
            self.dma.busy = self.dma.full;
            self.dma.full = Direction::None;
            self.start_row(at, bus);
        }
    }

    /// Starts a row. RDRAM is read or written now, and the RSP's memory is read now or written at
    /// the row's end.
    fn start_row<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        let Dma { current, busy, row, due, .. } = &mut self.dma;
        let bytes = usize::from(current.length & 0xff8) + 8;
        let ram = current.ram_address % RAM_END;
        // A row can go past the last address that its register can have, and goes on at 0.
        let split = bytes.min((RAM_END - ram) as usize);
        let (before, after) = row[..bytes].split_at_mut(split);
        let cycles = if *busy == Direction::Write {
            let memory = if current.imem { &self.imem } else { &self.dmem };
            for (n, byte) in before.iter_mut().chain(after.iter_mut()).enumerate() {
                *byte = memory[(usize::from(current.address) + n) & 0xfff];
            }
            let first = bus.dma_write(at, ram, before);
            first.saturating_add(if after.is_empty() { 0 } else { bus.dma_write(at, 0, after) })
        } else {
            let first = bus.dma_read(at, ram, before);
            first.saturating_add(if after.is_empty() { 0 } else { bus.dma_read(at, 0, after) })
        };
        *due = at.saturating_add(u64::from(cycles.max(1)));
    }

    /// The row ends that [`Dma::due`] is for. The next one starts, or the next transfer.
    pub(crate) fn finish_row<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        let at = self.dma.due;
        let Dma { current, busy, row, .. } = &mut self.dma;
        let bytes = usize::from(current.length & 0xff8) + 8;
        if *busy == Direction::Read {
            let memory = if current.imem { &mut self.imem } else { &mut self.dmem };
            for (n, &byte) in row[..bytes].iter().enumerate() {
                memory[(usize::from(current.address) + n) & 0xfff] = byte;
            }
            if current.imem {
                for n in (0..bytes).step_by(4) {
                    self.cache.changed(usize::from(current.address) + n);
                }
            }
        }
        current.address = current.address.wrapping_add(bytes as u16) & 0xfff;
        current.ram_address = current.ram_address.wrapping_add(bytes as u32) % RAM_END;
        if current.count > 0 {
            current.count -= 1;
            current.ram_address = (current.ram_address + u32::from(current.skip)) % RAM_END;
            self.start_row(at, bus);
        } else {
            current.length = LENGTH_AFTER;
            *busy = Direction::None;
            self.dma.due = u64::MAX;
            self.start_dma(at, bus);
        }
    }
}
