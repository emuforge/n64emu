//! The whole console: the processor with its bus, frames, and states.

use forge_state::{StateIo, Stateful};

use crate::{
    Counter, Loaded, LocalTime, Pad, Pak, Picture, Region, Stops,
    bus::Bus,
    parts::{Boot, Cartridge, Kept, Parts, Pif, PifEvent, Processor, Rdp, Rsp},
    rcp::{Devices, Rcp},
    time::{PROCESSOR, RCP, of_rcp},
};

/// The parts of a console, before they are joined.
pub(crate) struct Set<P: Parts> {
    pub(crate) processor: P::Processor,
    pub(crate) rsp: P::Rsp,
    pub(crate) rdp: P::Rdp,
    pub(crate) cartridge: P::Cartridge,
    pub(crate) pif: P::Pif,
    pub(crate) region: Region,
    /// How many bytes of memory there are, and what each of them has.
    pub(crate) size: u32,
    pub(crate) fill: u8,
    /// How it starts, and how it starts again after a reset.
    pub(crate) boot: Boot,
    pub(crate) reset: Boot,
}

pub(crate) struct Machine<P: Parts> {
    pub(crate) processor: P::Processor,
    pub(crate) bus: Bus<P>,
    reset: Boot,
}

/// What a state says about the console that it is from. It has to be the same one.
fn same_console(io: &mut StateIo, region: Region, size: u32) {
    io.section(*b"CONS", 1, |io, _| {
        let (mut its_region, mut its_size) = (region, size);
        its_region.state(io);
        its_size.state(io);
        if io.loading() && (its_region, its_size) != (region, size) {
            io.fail("it is from a console with another region or memory");
        }
    });
}

impl<P: Parts> Machine<P> {
    pub(crate) fn new(set: Set<P>) -> Self {
        let Set { processor, rsp, mut rdp, cartridge, pif, region, size, fill, boot, reset } = set;
        rdp.write(0..size).fill(fill);
        let rcp = Rcp::new(region, size, rdp, cartridge, pif);
        let mut new = Self { processor, bus: Bus::new(region, rsp, rcp), reset };
        new.start(&boot, false);
        new
    }

    /// The game's boot code begins. **The RCP is not reset** (n64brew's PIF-NUS page says so for a reset): only the
    /// RSP's memories and the PI's settings are as the boot before it left them.
    fn start(&mut self, boot: &Boot, nmi: bool) {
        let Bus { rsp, rcp, .. } = &mut self.bus;
        let cycle = rcp.cycle();
        rsp.run_to(cycle, rcp);
        for (bytes, address) in boot.rsp.as_chunks::<4>().0.iter().zip((0x0400_0000..).step_by(4)) {
            rsp.write(cycle, address, u32::from_be_bytes(*bytes), rcp);
        }
        rcp.devices.pi.domains[0] = boot.domain;
        let at = rcp.devices.now.div_ceil(PROCESSOR);
        self.bus.look_at_rsp();
        self.processor.start(at, &boot.start, nmi);
    }

    /// Does what the PIF did to the processor.
    fn for_processor(&mut self) {
        while !self.bus.rcp.for_processor.is_empty() {
            match self.bus.rcp.for_processor.remove(0) {
                // The line is looked at by itself
                PifEvent::ResetWarning => {}
                PifEvent::Nmi => {
                    let boot = self.reset.clone();
                    self.start(&boot, true);
                }
                PifEvent::Freeze => self.processor.freeze(),
            }
        }
    }

    fn check(&self) -> Result<(), String> {
        self.bus.rcp.memory.error().map_or(Ok(()), |why| Err(why.into()))
    }

    /// **The processor runs up to the next event, and then everything that is due then happens.** Nothing runs up to
    /// the processor's own time, which can be later: it can still have writes to do before that.
    pub(crate) fn step(&mut self) {
        self.processor.run(&mut self.bus);
        let next = self.bus.rcp.events.next();
        self.bus.advance(next);
        self.for_processor();
    }

    /// Runs one frame.
    ///
    /// # Errors
    /// Why the console cannot go on: the GPU failed. The memory is not right then, so it does not run until a
    /// whole state was loaded.
    pub(crate) fn run_frame(&mut self, pads: [Pad; 4], sound: bool) -> Result<(), String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        rcp.pads = pads;
        rcp.sound.clear();
        rcp.sound_on = sound;
        rcp.frame_ended = false;
        while !self.bus.rcp.frame_ended && self.check().is_ok() {
            self.step();
        }
        self.bus.catch_up();
        self.check()
    }

    /// The picture of the field that ended last, or nothing when the VI shows nothing. It changes nothing.
    pub(crate) fn picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        rgba.clear();
        if !rcp.devices.vi.on() {
            return Ok(None);
        }
        rcp.memory.finish();
        let (registers, field) = rcp.devices.vi.for_picture();
        if let Some(why) = rcp.memory.error() {
            return Err(why.into());
        }
        match rcp.memory.rdp.picture(&registers, field, rgba) {
            Ok(picture) => Ok((picture.width > 0 && picture.height > 0).then_some(picture)),
            Err(why) => {
                rcp.memory.fail(why.clone());
                Err(why)
            }
        }
    }

    pub(crate) fn sound(&self) -> &[i16] {
        &self.bus.rcp.sound
    }

    pub(crate) fn frame_rate(&self) -> (u64, u64) {
        self.bus.rcp.devices.vi.rate(self.bus.region())
    }

    pub(crate) fn press_reset(&mut self, pressed: bool) {
        let cycle = self.bus.rcp.cycle();
        self.bus.rcp.pif.reset_button(cycle, pressed);
        self.bus.rcp.look_at(crate::time::Event::Pif);
    }

    pub(crate) fn plug(&mut self, port: usize, plugged: bool, pak: Pak) {
        if port < 4 {
            self.bus.rcp.pif.plug(port, plugged, pak);
            self.bus.rcp.look_at(crate::time::Event::Pif);
        }
    }

    pub(crate) fn rumbles(&self, port: usize) -> bool {
        port < 4 && self.bus.rcp.pif.rumbles(port)
    }

    // What batteries keep

    pub(crate) fn battery(&self, time: LocalTime) -> Vec<u8> {
        let (cartridge, pif) = (&self.bus.rcp.cartridge, &self.bus.rcp.pif);
        let (mut cartridge, mut pif) = (cartridge.battery(), pif.battery(time));
        let mut io = StateIo::save();
        io.section(*b"BATT", 1, |io, _| {
            io.blob(&mut cartridge);
            io.blob(&mut pif);
        });
        io.into_bytes()
    }

    pub(crate) fn battery_changes(&self) -> u64 {
        let (cartridge, pif) = (&self.bus.rcp.cartridge, &self.bus.rcp.pif);
        cartridge.battery_changes().wrapping_add(pif.battery_changes())
    }

    /// Takes back what a battery kept. It is for a console that has not run.
    pub(crate) fn load_battery(&mut self, kept: &[u8]) -> Result<(), String> {
        if self.bus.rcp.devices.now > 0 {
            return Err("the game is running already".into());
        }
        let (mut cartridge, mut pif) = (Vec::new(), Vec::new());
        let mut io = StateIo::load(kept.to_vec());
        io.section(*b"BATT", 1, |io, _| {
            io.blob(&mut cartridge);
            io.blob(&mut pif);
        });
        if let Some(why) = io.failed() {
            return Err(why.into());
        }
        let rcp = &mut self.bus.rcp;
        let before = rcp.cartridge.battery();
        rcp.cartridge.load_battery(&cartridge)?;
        if let Err(why) = rcp.pif.load_battery(&pif) {
            // It was taken before, so it is taken again
            rcp.cartridge.load_battery(&before)?;
            return Err(why);
        }
        rcp.look_at(crate::time::Event::Pif);
        Ok(())
    }

    // States

    pub(crate) fn state(&mut self, io: &mut StateIo) {
        self.bus.catch_up();
        self.bus.rcp.memory.finish();
        same_console(io, self.bus.region(), self.bus.rcp.memory.size());
        self.processor.save(io);
        self.bus.rsp.save(io);
        let rcp = &mut self.bus.rcp;
        io.io(&mut rcp.devices);
        rcp.cartridge.save(io);
        rcp.pif.save(io);
        rcp.memory.rdp.save(io);
        // Its size is the console's
        io.section(*b"RAM ", 1, |io, _| {
            let mut bytes = rcp.memory.rdp.bytes().to_vec();
            io.bytes(&mut bytes);
        });
    }

    pub(crate) fn save_state(&mut self) -> Result<Vec<u8>, String> {
        self.check()?;
        let mut io = StateIo::save();
        self.state(&mut io);
        self.check()?;
        match io.failed() {
            Some(why) => Err(why.into()),
            None => Ok(io.into_bytes()),
        }
    }

    /// Goes on from a state. **All of it is read and checked first,** and if it cannot be used, nothing changed. Only when
    /// the GPU fails while it takes its part does the console stop.
    pub(crate) fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        forge_state::check(state)?;
        let mut io = StateIo::load(state.to_vec());
        let (region, size) = (self.bus.region(), self.bus.rcp.memory.size());
        same_console(&mut io, region, size);
        let processor = self.processor.read_state(&mut io);
        let rsp = self.bus.rsp.read_state(&mut io);
        let rcp = &mut self.bus.rcp;
        let mut devices = Devices::new(region, size);
        io.io(&mut devices);
        let cartridge = rcp.cartridge.read_state(&mut io);
        let pif = rcp.pif.read_state(&mut io);
        let rdp = rcp.memory.rdp.read_state(&mut io);
        let mut bytes = vec![0; size as usize];
        io.section(*b"RAM ", 1, |io, _| io.bytes(&mut bytes));
        if let Some(why) = io.failed() {
            return Err(why.into());
        }
        io.bytes(&mut [0]);
        if io.failed().is_none() {
            return Err("the state has more than this console".into());
        }
        // The processor is never before the stop. How far past it it can be depends on its last access, which
        // can wait for the PIF.
        let now = devices.now;
        let cycle = P::Processor::cycle(&processor);
        let together = cycle.checked_mul(PROCESSOR).is_some_and(|time| time >= now)
            && cycle - now / PROCESSOR <= 1 << 32
            && P::Rsp::fits(&rsp, now / RCP)
            && of_rcp(now / RCP) <= now;
        if !devices.is_sane(region.clock()) || !together {
            return Err("the state has values that a console cannot have".into());
        }

        self.processor.replace(processor)?;
        self.bus.rsp.replace(rsp)?;
        let rcp = &mut self.bus.rcp;
        rcp.cartridge.replace(cartridge)?;
        rcp.pif.replace(pif)?;
        rcp.devices = devices;
        rcp.for_processor.clear();
        rcp.sound.clear();
        let replaced = rcp.memory.rdp.replace(rdp);
        let memory = rcp.memory.rdp.write(0..size);
        if memory.len() == bytes.len() {
            memory.copy_from_slice(&bytes);
        }
        rcp.memory.replaced(replaced);
        self.bus.loaded();
        self.check()
    }

    /// The same, and says what batteries kept before, if that changed. The time is the same for both, so that a clock
    /// that only went on is no change.
    pub(crate) fn load_state_with_battery(
        &mut self,
        state: &[u8],
        time: LocalTime,
    ) -> Result<Loaded, String> {
        let before = self.battery(time);
        self.load_state(state)?;
        let changed = self.battery(time) != before;
        Ok(Loaded { battery_before: changed.then_some(before) })
    }

    // For tools

    pub(crate) fn stops(&self) -> &[Stops] {
        self.bus.stops()
    }

    pub(crate) fn counters(&self) -> Vec<Counter> {
        self.bus.rcp.counters()
    }

    pub(crate) fn memory(&mut self) -> &[u8] {
        self.bus.rcp.memory.finish();
        self.bus.rcp.memory.rdp.bytes()
    }
}
