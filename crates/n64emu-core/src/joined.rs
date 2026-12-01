//! **The real parts, each behind its trait in [`crate::parts`].** A part that is not there yet is [`Missing`], of which
//! there is none, so a console cannot be made until all of them are.

use std::ops::Range;

use forge_state::{StateIo, Stateful};

use crate::{
    Counter, LocalTime, Options, Pad, Pak, Picture,
    bus::Bus,
    machine::Set,
    parts::{Cartridge, Parts, Pif, PifEvent, Processor, Rdp, Rsp, Start},
    rcp::Rcp,
};

/// A console made of the real parts.
pub(crate) struct Joined;

impl Parts for Joined {
    type Processor = Missing;
    type Rsp = Missing;
    type Rdp = Missing;
    type Cartridge = Missing;
    type Pif = Missing;
}

/// Opens a game, and makes the parts for it.
pub(crate) fn set(_game: &[u8], options: &Options) -> Result<Set<Joined>, String> {
    let _ = (options.region(), options.memory(), options.power_on.ram_fill);
    Err("n64emu cannot run games yet: its parts are not joined".into())
}

/// A part that is not there.
#[derive(Clone, Debug)]
pub(crate) enum Missing {}

impl Stateful for Missing {
    fn state(&mut self, _: &mut StateIo) {
        match *self {}
    }
}

impl Processor<Joined> for Missing {
    fn start(&mut self, _: u64, _: &Start, _: bool) {
        match *self {}
    }
    fn run(&mut self, _: &mut Bus<Joined>) {
        match *self {}
    }
    fn freeze(&mut self) {
        match *self {}
    }
    fn cycle(read: &Self) -> u64 {
        match *read {}
    }
}

impl Rsp<Joined> for Missing {
    fn run_to(&mut self, _: u64, _: &mut Rcp<Joined>) {
        match *self {}
    }
    fn next_event(&self) -> u64 {
        match *self {}
    }
    fn read(&mut self, _: u64, _: u32, _: &mut Rcp<Joined>) -> u32 {
        match *self {}
    }
    fn write(&mut self, _: u64, _: u32, _: u32, _: &mut Rcp<Joined>) {
        match *self {}
    }
    fn dmem(&self) -> &[u8; 4096] {
        match *self {}
    }
    fn row_cycles(_: usize) -> u32 {
        1
    }
    fn fits(read: &Self, _: u64) -> bool {
        match *read {}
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
