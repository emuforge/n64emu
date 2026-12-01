//! **The real parts, each behind its trait in [`crate::parts`].** The processor and the RSP are there. A part that is not
//! there yet is [`Missing`], of which there is none, so a console cannot be made until all of them are.

use std::ops::Range;

use forge_state::{StateIo, Stateful};
use n64_rsp::Rsp as RealRsp;
use n64_vr4300::Vr4300;

use crate::{
    Counter, LocalTime, Options, Pad, Pak, Picture,
    bus::{self, Bus},
    machine::Set,
    parts::{Cartridge, Parts, Pif, PifEvent, Processor, Rdp, Rsp, RspBus, Start},
    rcp::Rcp,
};

/// A console made of the real parts.
pub(crate) struct Joined;

impl Parts for Joined {
    type Processor = Cpu;
    type Rsp = RealRsp;
    type Rdp = Missing;
    type Cartridge = Missing;
    type Pif = Missing;
}

/// Opens a game, and makes the parts for it.
pub(crate) fn set(_game: &[u8], options: &Options) -> Result<Set<Joined>, String> {
    let _ = (options.region(), options.memory(), options.power_on.ram_fill);
    Err("n64emu cannot run games yet: its parts are not joined".into())
}

// The processor

/// The processor, which the PIF can stop for good.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cpu {
    pub(crate) processor: Vr4300,
    frozen: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self { processor: Vr4300::new(), frozen: false }
    }
}

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        self.processor.state(io);
        io.section(*b"HALT", 1, |io, _| self.frozen.state(io));
    }
}

impl<P: Parts> Processor<P> for Cpu {
    /// **Guess:** an NMI leaves the processor as a soft reset does, with what the boot before the game's own code then
    /// changes. That code is not run here.
    fn start(&mut self, start: &Start, nmi: bool) {
        if nmi {
            self.processor.soft_reset();
        }
        for (number, &value) in start.registers.iter().enumerate() {
            self.processor.set_register(number, value);
        }
        self.processor.set_pc(start.pc);
    }

    fn run(&mut self, bus: &mut Bus<P>) {
        if !self.frozen {
            self.processor.run(bus, u64::MAX);
        }
    }

    fn freeze(&mut self) {
        self.frozen = true;
    }

    /// It is never before the stop, unless it is frozen. How far past it it can be depends on its last access, which can
    /// wait for the PIF.
    fn fits(read: &Self, at: u64) -> bool {
        read.frozen || (at..at + (1 << 32)).contains(&read.processor.now())
    }
}

impl From<n64_vr4300::Size> for bus::Size {
    fn from(size: n64_vr4300::Size) -> Self {
        match size {
            n64_vr4300::Size::Byte => Self::Byte,
            n64_vr4300::Size::Half => Self::Half,
            n64_vr4300::Size::Word => Self::Word,
            n64_vr4300::Size::Double => Self::Double,
        }
    }
}

const _: () = assert!(bus::NO_ANSWER == n64_vr4300::NO_ANSWER);

impl<P: Parts> n64_vr4300::Bus for Bus<P> {
    fn read(&mut self, at: u64, address: u32, size: n64_vr4300::Size) -> (u64, u32) {
        Self::read(self, at, address, size.into())
    }
    fn write(&mut self, at: u64, address: u32, size: n64_vr4300::Size, value: u64) -> u32 {
        Self::write(self, at, address, size.into(), value)
    }
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        Self::write_masked(self, at, address, value, mask)
    }
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        Self::read_line(self, at, address, line)
    }
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        Self::write_line(self, at, address, line)
    }
    #[inline]
    fn stop_at(&self) -> u64 {
        Self::stop_at(self)
    }
    #[inline]
    fn interrupts(&self) -> u8 {
        Self::interrupts(self)
    }
}

// The RSP

impl<P: Parts> Rsp<P> for RealRsp {
    fn run_to(&mut self, at: u64, bus: &mut Rcp<P>) {
        Self::run_to(self, at, bus);
    }
    fn next_event(&self) -> Option<u64> {
        Self::next_event(self)
    }
    fn read(&mut self, at: u64, address: u32, bus: &mut Rcp<P>) -> u32 {
        Self::read(self, at, address, bus)
    }
    fn write(&mut self, at: u64, address: u32, value: u32, bus: &mut Rcp<P>) {
        Self::write(self, at, address, value, bus);
    }
    /// It is read as the processor would, as the console only uses the RSP's functions. Reading DMEM changes nothing.
    fn dmem(&mut self, at: u64, bus: &mut Rcp<P>) -> [u8; 4096] {
        let mut dmem = [0; 4096];
        for (bytes, address) in
            dmem.as_chunks_mut::<4>().0.iter_mut().zip((0x0400_0000..).step_by(4))
        {
            *bytes = Self::read(self, at, address, bus).to_be_bytes();
        }
        dmem
    }
    fn fits(read: &Self, at: u64) -> bool {
        Self::fits(read, at)
    }
}

impl<P: Parts> n64_rsp::Bus for Rcp<P> {
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32 {
        RspBus::dma_time(self, at, address, bytes, write)
    }
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) {
        RspBus::dma_read(self, at, address, data);
    }
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) {
        RspBus::dma_write(self, at, address, data);
    }
    fn read_dpc(&mut self, at: u64, register: u8) -> u32 {
        RspBus::read_dpc(self, at, register)
    }
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
        RspBus::write_dpc(self, at, register, value, dmem);
    }
    fn set_interrupt(&mut self, at: u64, on: bool) {
        RspBus::set_interrupt(self, at, on);
    }
}

/// A part that is not there.
#[derive(Clone, Debug)]
pub(crate) enum Missing {}

impl Stateful for Missing {
    fn state(&mut self, _: &mut StateIo) {
        match *self {}
    }
}

impl Rdp for Missing {
    fn length(_: u64) -> usize {
        1
    }
    fn bytes(&mut self) -> &[u8] {
        match *self {}
    }
    fn write(&mut self, _: Range<u32>) -> &mut [u8] {
        match *self {}
    }
    fn ninth(&mut self, _: u32) -> u8 {
        match *self {}
    }
    fn set_ninth(&mut self, _: u32, _: u8) {
        match *self {}
    }
    fn commands(&mut self, _: &[u64]) -> Result<(), String> {
        match *self {}
    }
    fn finish(&mut self) -> Result<(), String> {
        match *self {}
    }
    fn pending(&self) -> &[Range<u32>] {
        match *self {}
    }
    fn pending_writes(&self) -> &[Range<u32>] {
        match *self {}
    }
    fn picture(&mut self, _: &[u32; 14], _: u64, _: &mut Vec<u8>) -> Result<Picture, String> {
        match *self {}
    }
}

impl Cartridge for Missing {
    fn read(&mut self, _: u64, _: u32, _: u32, _: &mut [u8]) {
        match *self {}
    }
    fn write(&mut self, _: u64, _: u32, _: u32, _: &[u8]) {
        match *self {}
    }
    fn battery(&self) -> Vec<u8> {
        match *self {}
    }
    fn load_battery(&mut self, _: &[u8]) -> Result<(), String> {
        match *self {}
    }
    fn battery_changes(&self) -> u64 {
        match *self {}
    }
    fn counters(&self) -> Vec<Counter> {
        match *self {}
    }
}

impl Pif for Missing {
    fn read_word(&mut self, _: u64, _: u32) -> u32 {
        match *self {}
    }
    fn write_word(&mut self, _: u64, _: u32, _: u32) {
        match *self {}
    }
    fn write_block(&mut self, _: u64, _: u32, _: &[u8; 64]) {
        match *self {}
    }
    fn read_block(&mut self, _: u64, _: u32, _: &[Pad; 4]) -> ([u8; 64], u64) {
        match *self {}
    }
    fn reset_button(&mut self, _: u64, _: bool) {
        match *self {}
    }
    fn next_event(&self) -> u64 {
        match *self {}
    }
    fn event(&mut self, _: u64) -> Option<PifEvent> {
        match *self {}
    }
    fn warns_of_reset(&self) -> bool {
        match *self {}
    }
    fn plug(&mut self, _: usize, _: bool, _: Pak) {
        match *self {}
    }
    fn rumbles(&self, _: usize) -> bool {
        match *self {}
    }
    fn battery(&self, _: LocalTime) -> Vec<u8> {
        match *self {}
    }
    fn load_battery(&mut self, _: &[u8]) -> Result<(), String> {
        match *self {}
    }
    fn battery_changes(&self) -> u64 {
        match *self {}
    }
    fn counters(&self) -> Vec<Counter> {
        match *self {}
    }
}
