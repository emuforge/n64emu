// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/io.cpp, interpreter-scc.cpp, interpreter-ipu.cpp and rsp.hpp (the registers, the
// memories as the processor sees them, and BREAK).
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
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, has times, gets to the rest of
// the console through a trait, and gives the program counter in place of a random number while the
// RSP runs.

//! What the processor sees of the RSP, and what the RSP's own program sees as COP0. Both use the same
//! eight registers. Only the processor can use the memories directly and the program counter.

use forge_state::state_struct;

use crate::dma::Direction;
use crate::{Bus, Rsp};

/// What SP_STATUS and the semaphore have. The DMA's part is in [`Dma`](crate::Dma).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// Bit 0 of SP_STATUS: no instruction runs.
    pub halted: bool,
    /// Bit 1: a BREAK halted it.
    pub broken: bool,
    /// Bit 5. It can be set and read, but does nothing here, as in the base.
    pub single_step: bool,
    /// Bit 6: BREAK sets the interrupt too.
    pub interrupt_on_break: bool,
    /// Bits 7 to 14: eight signals, which only programs give a meaning.
    pub signals: u8,
    /// SP_SEMAPHORE. A read gives it and sets it, and any write clears it.
    pub semaphore: bool,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            halted: true,
            broken: false,
            single_step: false,
            interrupt_on_break: false,
            signals: 0,
            semaphore: false,
        }
    }
}

state_struct!(Status { halted, broken, single_step, interrupt_on_break, signals, semaphore });

/// The numbers of the registers that both see.
const DMA_ADDRESS: u8 = 0;
const DMA_RAM_ADDRESS: u8 = 1;
const DMA_READ_LENGTH: u8 = 2;
const DMA_WRITE_LENGTH: u8 = 3;
const STATUS: u8 = 4;
const DMA_FULL: u8 = 5;
const DMA_BUSY: u8 = 6;

/// What a pair of bits in SP_STATUS does to a flag: the lower one clears it, the upper one sets it,
/// and both together do nothing.
fn change(flag: &mut bool, value: u32, clear: u32) {
    match value >> clear & 3 {
        1 => *flag = false,
        2 => *flag = true,
        _ => {}
    }
}

impl Rsp {
    /// Reads a word of `04000000` to `040BFFFF`, as the processor does. Only these 20 bits of the address count, and not
    /// the lowest two. It runs up to this time first.
    ///
    /// - Up to `0403FFFF` are DMEM and IMEM, again and again.
    /// - Up to `0407FFFF` are the eight registers, also again and again. **Reading the semaphore sets it.**
    /// - The others are the program counter and a register that is always 0, again and again. While the RSP
    ///   runs, the console gives something else than the program counter. What that is, is not
    ///   known. Here, it is the program counter.
    pub fn read<B: Bus + ?Sized>(&mut self, at: u64, address: u32, bus: &mut B) -> u32 {
        self.run_to(at, bus);
        self.wait.forget();
        self.blocks.leave();
        self.mark.forget();
        let index = (address & 0xffc) as usize;
        match address >> 18 & 3 {
            0 => {
                let memory = if address & 0x1000 != 0 { &self.imem } else { &self.dmem };
                u32::from_be_bytes([
                    memory[index],
                    memory[index + 1],
                    memory[index + 2],
                    memory[index + 3],
                ])
            }
            1 => self.read_register((address >> 2 & 7) as u8),
            2 if address & 0x1c == 0 => u32::from(self.scalar.pc),
            _ => 0,
        }
    }

    /// Writes a word there. It runs up to this time first, and what the write starts comes after `at`:
    /// the first step is at `at + 1` at the earliest, and so is the end of a DMA's first row.
    ///
    /// **`value` is all 32 lines of the bus, as the processor drove them, and all of it is written,** also for a
    /// store of one or two bytes. The console makes it from the size and the address of the access. n64brew's page
    /// `Memory_map` says that the RCP ignores the size, and the base's RSP writes whole words too.
    ///
    /// Writes to the program counter while the RSP runs take effect at its next step, as in the base.
    pub fn write<B: Bus + ?Sized>(&mut self, at: u64, address: u32, value: u32, bus: &mut B) {
        self.run_to(at, bus);
        self.wait.forget();
        self.blocks.leave();
        self.mark.forget();
        let index = (address & 0xffc) as usize;
        match address >> 18 & 3 {
            0 => {
                let imem = address & 0x1000 != 0;
                let bytes = value.to_be_bytes();
                if imem {
                    if self.imem[index..index + 4] != bytes {
                        self.imem[index..index + 4].copy_from_slice(&bytes);
                        self.cache.changed(index);
                        self.blocks.forget();
                    }
                } else {
                    self.dmem[index..index + 4].copy_from_slice(&bytes);
                }
            }
            1 => {
                let was_halted = self.status.halted;
                self.write_register(at, (address >> 2 & 7) as u8, value, bus);
                if was_halted && !self.status.halted {
                    self.clock = self.clock.max(at.saturating_add(1));
                }
            }
            2 if address & 0x1c == 0 => {
                self.scalar.pc = (value & 0xffc) as u16;
                self.scalar.next_pc = (self.scalar.pc + 4) & 0xfff;
                self.scalar.delay = false;
            }
            _ => {}
        }
        self.look_ahead();
    }

    /// SP_STATUS, without any effect on it.
    #[must_use]
    pub fn status(&self) -> u32 {
        let status = &self.status;
        u32::from(status.halted)
            | u32::from(status.broken) << 1
            | u32::from(self.dma.is_busy()) << 2
            | u32::from(self.dma.is_full()) << 3
            | u32::from(status.single_step) << 5
            | u32::from(status.interrupt_on_break) << 6
            | u32::from(status.signals) << 7
    }

    /// Reads one of the eight registers.
    fn read_register(&mut self, register: u8) -> u32 {
        let current = &self.dma.current;
        match register {
            DMA_ADDRESS => u32::from(current.address) | u32::from(current.imem) << 12,
            DMA_RAM_ADDRESS => current.ram_address,
            DMA_READ_LENGTH | DMA_WRITE_LENGTH => {
                u32::from(current.length)
                    | u32::from(current.count) << 12
                    | u32::from(current.skip) << 20
            }
            STATUS => self.status(),
            DMA_FULL => u32::from(self.dma.is_full()),
            DMA_BUSY => u32::from(self.dma.is_busy()),
            _ => u32::from(core::mem::replace(&mut self.status.semaphore, true)),
        }
    }

    /// Writes one of them.
    fn write_register<B: Bus + ?Sized>(&mut self, at: u64, register: u8, value: u32, bus: &mut B) {
        let pending = &mut self.dma.pending;
        match register {
            DMA_ADDRESS => {
                pending.address = (value & 0xff8) as u16;
                pending.imem = value & 0x1000 != 0;
            }
            DMA_RAM_ADDRESS => pending.ram_address = value & 0xff_fff8,
            DMA_READ_LENGTH => self.queue_dma(at, Direction::Read, value, bus),
            DMA_WRITE_LENGTH => self.queue_dma(at, Direction::Write, value, bus),
            STATUS => self.write_status(at, value, bus),
            DMA_FULL | DMA_BUSY => {}
            _ => self.status.semaphore = false,
        }
    }

    /// Writes SP_STATUS.
    fn write_status<B: Bus + ?Sized>(&mut self, at: u64, value: u32, bus: &mut B) {
        let status = &mut self.status;
        change(&mut status.halted, value, 0);
        status.broken &= value & 4 == 0;
        match value >> 3 & 3 {
            1 => {
                self.accesses.interrupts += 1;
                self.accesses.call(at);
                bus.set_interrupt(at, false);
                self.wait.signal = Some(at);
            }
            2 => {
                self.accesses.interrupts += 1;
                self.accesses.call(at);
                bus.set_interrupt(at, true);
                self.wait.signal = Some(at);
            }
            _ => {}
        }
        change(&mut status.single_step, value, 5);
        change(&mut status.interrupt_on_break, value, 7);
        for n in 0..8 {
            match value >> (9 + 2 * n) & 3 {
                1 => status.signals &= !(1 << n),
                2 => status.signals |= 1 << n,
                _ => {}
            }
        }
    }

    /// MFC0. Registers 8 to 15 are the RDP's.
    pub(crate) fn read_cop0<B: Bus + ?Sized>(&mut self, at: u64, register: u8, bus: &mut B) -> u32 {
        self.accesses.reads[usize::from(register & 15)] += 1;
        match register & 15 {
            own @ 0..8 => self.read_register(own),
            rdp => {
                self.accesses.call(at);
                self.wait.read_dpc(at, rdp & 7);
                bus.read_dpc(at, rdp & 7)
            }
        }
    }

    /// MTC0.
    pub(crate) fn write_cop0<B: Bus + ?Sized>(
        &mut self,
        at: u64,
        register: u8,
        value: u32,
        bus: &mut B,
    ) {
        self.accesses.writes[usize::from(register & 15)] += 1;
        match register & 15 {
            own @ 0..8 => self.write_register(at, own, value, bus),
            rdp => {
                self.accesses.call(at);
                bus.write_dpc(at, rdp & 7, value, &self.dmem);
                self.wait.signal = Some(at);
            }
        }
    }

    /// BREAK.
    pub(crate) fn halt_by_break<B: Bus + ?Sized>(&mut self, at: u64, bus: &mut B) {
        self.status.halted = true;
        self.status.broken = true;
        self.accesses.breaks += 1;
        if self.status.interrupt_on_break {
            self.accesses.interrupts += 1;
            self.accesses.call(at);
            bus.set_interrupt(at, true);
            self.wait.signal = Some(at);
        }
    }
}
