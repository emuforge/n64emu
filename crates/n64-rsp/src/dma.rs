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
// time at which the one before it ended, and the console says how long it takes.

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

impl Transfer {
    /// The bytes in a row: 8 to 4096.
    fn bytes(&self) -> usize {
        usize::from(self.length & 0xff8) + 8
    }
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
    /// When its row ends, or `u64::MAX`. This has the time that [`Bus::dma_time`] gave when the row
    /// started, which is when [`Dma::busy`] was set or the row before it ended. `current` has what the row started with until it ends.
    pub due: u64,
}

impl Default for Dma {
    fn default() -> Self {
        Self {
            pending: Transfer::default(),
            current: Transfer::default(),
            busy: Direction::None,
            full: Direction::None,
            due: u64::MAX,
        }
    }
}

state_enum!(Direction { None, Read, Write });
state_struct!(Transfer { imem, address, ram_address, length, skip, count });
state_struct!(Dma { pending, current, busy, full, due });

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

/// How many RCP cycles a row of this many bytes takes in the base, without contention: 8 bytes in each cycle. **The console uses
/// its own model in its place** in [`Bus::dma_time`]. Tests use this one.
///
/// **This is all of the time of a row.** The base has no more time for starting a transfer, or between
/// two rows or transfers, and neither the RSP nor this function adds any. Whether the console has such a gap is not known.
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

    /// Starts a row, which only finds out when it ends. It takes one cycle at least.
    fn start_row<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        let Dma { current, busy, due, .. } = &mut self.dma;
        let write = *busy == Direction::Write;
        let time = bus.dma_time(at, current.ram_address % RAM_END, current.bytes(), write);
        self.accesses.rows_started += 1;
        self.accesses.call(at);
        *due = at.saturating_add(u64::from(time.max(1)));
    }

    /// The row ends that [`Dma::due`] is for, and all of it is copied. The next one starts, or the
    /// next transfer. Not inlined, as it has a row of 4 KB on the stack, which would make each call of [`Rsp::run_to`] slower.
    #[inline(never)]
    pub(crate) fn finish_row<B: Bus + ?Sized>(&mut self, bus: &mut B) {
        let at = self.dma.due;
        self.accesses.rows_ended += 1;
        self.accesses.call(at);
        self.wait.forget();
        self.mark.forget();
        let Dma { current, busy, .. } = &mut self.dma;
        let bytes = current.bytes();
        let start = usize::from(current.address & 0xfff);
        let ram = current.ram_address % RAM_END;
        let write = *busy == Direction::Write;
        if current.imem && !write {
            let mut row = [0; 4096];
            let row = &mut row[..bytes];
            bus.dma_read(at, ram, row);
            let mut changed = false;
            if start + bytes <= 4096 {
                let target = &mut self.imem[start..start + bytes];
                if target != row {
                    for (n, (old, new)) in target
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(row.as_chunks::<4>().0)
                        .enumerate()
                    {
                        if old != new {
                            *old = *new;
                            self.cache.changed(start + n * 4);
                        }
                    }
                    changed = true;
                }
            } else {
                let split = 4096 - start;
                if self.imem[start..] != row[..split]
                    || self.imem[..bytes - split] != row[split..]
                {
                    for (n, (old, new)) in self.imem[start..]
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(row[..split].as_chunks::<4>().0)
                        .enumerate()
                    {
                        if old != new {
                            *old = *new;
                            self.cache.changed(start + n * 4);
                        }
                    }
                    for (n, (old, new)) in self.imem[..bytes - split]
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(row[split..].as_chunks::<4>().0)
                        .enumerate()
                    {
                        if old != new {
                            *old = *new;
                            self.cache.changed(n * 4);
                        }
                    }
                    changed = true;
                }
            }
            if changed {
                self.blocks.forget();
            }
        } else {
            let memory = if current.imem { &mut self.imem } else { &mut self.dmem };
            if let Some(row) = memory.get_mut(start..start + bytes) {
                if write {
                    bus.dma_write(at, ram, row);
                } else {
                    bus.dma_read(at, ram, row);
                }
            } else {
                // It goes on at the memory's start.
                let mut row = [0; 4096];
                let row = &mut row[..bytes];
                let split = 4096 - start;
                if write {
                    row[..split].copy_from_slice(&memory[start..]);
                    row[split..].copy_from_slice(&memory[..bytes - split]);
                    bus.dma_write(at, ram, row);
                } else {
                    bus.dma_read(at, ram, row);
                    memory[start..].copy_from_slice(&row[..split]);
                    memory[..bytes - split].copy_from_slice(&row[split..]);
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
