//! The whole console: the processor with its bus, frames, and states.

use forge_state::{StateIo, Stateful};

use crate::{
    Counter, Pad, Pak, Picture, Region, Stops,
    bus::{Bus, count_rsp},
    calls::{Cause, Part, Why},
    parts::{Boot, Cartridge, Kept, Parts, Pif, PifEvent, Processor, Rdp, Rsp},
    rcp::{Devices, Rcp},
    time::{Event, PROCESSOR, RCP, to_processor},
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

/// All that batteries keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Batteries {
    pub(crate) cartridge: Vec<u8>,
    /// What the cartridge has on the joybus.
    pub(crate) joybus: Vec<u8>,
    /// The Controller Pak of each port.
    pub(crate) paks: [Option<Vec<u8>>; 4],
}

pub(crate) struct Machine<P: Parts> {
    pub(crate) processor: P::Processor,
    pub(crate) bus: Bus<P>,
    reset: Boot,
    /// Optional VI presentation filter override (`0` = authentic, `1` = deblur, `2` = unfiltered).
    /// Changes only what is sent to the RDP's VI pass; never mutates the console's own VI registers.
    vi_filter: u8,
}

/// Applies the optional display-only VI deblur / unfiltered override to a local copy of the VI
/// registers before handing them to the RDP. Zero-cost no-op when `mode == 0`.
fn filter_vi(registers: &mut [u32; 14], mode: u8) {
    const GAMMA_DITHER: u32 = 1 << 2;
    const GAMMA: u32 = 1 << 3;
    const DIVOT: u32 = 1 << 4;
    const DITHER_FILTER: u32 = 1 << 16;
    const NO_AA_OR_SCALE: u32 = 3 << 8;
    match mode {
        // Deblur: disable VI AA, bilinear scale, divot, and dedither filter.
        1 => registers[0] = (registers[0] & !(DIVOT | DITHER_FILTER)) | NO_AA_OR_SCALE,
        // Unfiltered: also disable gamma and gamma dither.
        2 => {
            registers[0] =
                (registers[0] & !(GAMMA_DITHER | GAMMA | DIVOT | DITHER_FILTER)) | NO_AA_OR_SCALE;
        }
        _ => {}
    }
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
        let mut new = Self { processor, bus: Bus::new(rsp, rcp), reset, vi_filter: 0 };
        new.start(&boot, false);
        new
    }

    /// The game's boot code begins. **The RCP is not reset** (n64brew's PIF-NUS page says so for a reset): only the
    /// RSP's memories and the PI's settings are as the boot before it left them.
    fn start(&mut self, boot: &Boot, nmi: bool) {
        self.bus.behind(Cause::Reset);
        let Bus { rsp, rcp, rsp_ran, .. } = &mut self.bus;
        let cycle = rcp.cycle();
        count_rsp(rsp, rcp, Part::RspRunTo, Why::Boot, |rsp, rcp| rsp.run_to(cycle, rcp));
        *rsp_ran = (*rsp_ran).max(cycle);
        for (bytes, at) in boot.rsp.as_chunks::<4>().0.iter().zip((0x0400_0000..).step_by(4)) {
            rsp.write(cycle, at, u32::from_be_bytes(*bytes), rcp);
        }
        rcp.devices.pi.domains[0] = boot.domain;
        if let Some(own) = &boot.own {
            rcp.own_start(own);
            rsp.own_start(own);
        }
        self.bus.look_at_rsp();
        self.processor.start(&boot.start, nmi);
    }

    /// Does what the PIF did to the processor.
    pub(crate) fn for_processor(&mut self) {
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

    /// The processor runs up to the next stop ([`Processor::run`]), and the call is counted while the counters are on.
    pub(crate) fn run_processor(&mut self) {
        if self.bus.rcp.calls.is_none() {
            return self.processor.run(&mut self.bus);
        }
        let before = self.processor.now();
        self.processor.run(&mut self.bus);
        let cycles = self.processor.now().saturating_sub(before);
        let (event, leads) = (self.bus.rcp.events.first(), self.bus.leads_now());
        let waits = self.processor.waits_until().is_some();
        if let Some(calls) = &mut self.bus.rcp.calls {
            calls.add(Part::Processor, cycles);
            calls.processor_ended(event, leads, waits, cycles);
        }
    }

    /// **The processor runs up to the next event, and then everything that is due then happens.** Nothing runs up to
    /// the processor's own time, which can be later: it can still have writes to do before that.
    pub(crate) fn step(&mut self) {
        self.run_processor();
        // A wait holds only for the pins that the processor saw. They can have changed after it returned, as at an event that came at its
        // stop, and it may have returned again without running, at a stop that is not later. Then it is not parked, and sees them next.
        let seen = self.processor.saw(self.processor.seen(&self.bus));
        if let Some(until) = self.processor.waits_until().filter(|_| seen) {
            self.bus.note_wait();
            if self.bus.parks {
                return self.parked(until);
            }
        }
        let next = self.bus.rcp.events.next();
        self.bus.advance(next);
        self.for_processor();
    }

    /// **The processor waits, and is not run for the events that it cannot see** while nothing that it sees changes: they happen in their
    /// order, and the RSP's stops only bring the RSP up to their time. A loop that waits uses nothing of the bus but the MI's interrupts and mask
    /// (`n64_vr4300`'s `wait.rs`), so it sees only its interrupt pins, and the PIF's NMI and freeze. When the pins change, or the PIF does something, or the frame ends,
    /// or its own wait ends ([`Processor::waits_until`]), it catches up to that time with the pins as they were, as it would have, and then
    /// goes on as usual. Without [`Bus::parks_at_events`](crate::bus::Bus), it is parked only for the RSP's stops. `until` is
    /// [`Processor::waits_until`].
    fn parked(&mut self, until: u64) {
        let mut last = None;
        loop {
            let (next, first) = (self.bus.rcp.events.next(), self.bus.rcp.events.first());
            if to_processor(next) >= until || first != Event::Rsp && !self.bus.parks_at_events {
                break;
            }
            let seen = self.processor.seen(&self.bus);
            // Up to the next other event, or the processor's own time, and not at them: there, the processor has to be there too
            let other = self.bus.rcp.events.after_rsp();
            let at = if first != Event::Rsp || other <= next || self.bus.counts_rsp() {
                self.bus.advance(next);
                next
            } else {
                let bound = (other - 1).min((until - 1) * PROCESSOR);
                self.bus.run_rsp_to_signal(bound)
            };
            last = Some((seen, at));
            let rcp = &self.bus.rcp;
            if self.processor.seen(&self.bus) != seen
                || !rcp.for_processor.is_empty()
                || rcp.frame_ended
            {
                break;
            }
            self.bus.stops[first as usize].parked += 1;
        }
        match last {
            Some((seen, at)) => {
                let before = self.processor.now();
                self.processor.run_held(&mut self.bus, seen, to_processor(at));
                if let Some(calls) = &mut self.bus.rcp.calls {
                    calls.add(Part::ProcessorHeld, self.processor.now().saturating_sub(before));
                }
            }
            None => {
                let (next, first, pins) = (
                    self.bus.rcp.events.next(),
                    self.bus.rcp.events.first(),
                    self.bus.interrupts(),
                );
                self.bus.advance(next);
                if self.bus.rcp.calls.is_some() {
                    self.count_wait_event(first, pins, to_processor(next) >= until);
                }
            }
        }
        self.for_processor();
    }

    /// **For the counters:** a processor that waits was not parked at this event ([`Part::ProcessorWaits`]): whether the event changed
    /// what it sees. `own_end`: its wait ends by itself first.
    fn count_wait_event(&mut self, event: Event, pins: u8, own_end: bool) {
        /// Each event's reasons, by [`Event`] and then as below.
        const REASONS: [[&str; 5]; 8] = [
            [
                "the RSP: the wait's own end comes first",
                "the RSP: the PIF does something to it",
                "the RSP: the frame ends",
                "the RSP: its pins change",
                "the RSP: its pins stay",
            ],
            [
                "the RDP's full sync: the wait's own end comes first",
                "the RDP's full sync: the PIF does something to it",
                "the RDP's full sync: the frame ends",
                "the RDP's full sync: its pins change",
                "the RDP's full sync: its pins stay",
            ],
            [
                "PI: the wait's own end comes first",
                "PI: the PIF does something to it",
                "PI: the frame ends",
                "PI: its pins change",
                "PI: its pins stay",
            ],
            [
                "SI: the wait's own end comes first",
                "SI: the PIF does something to it",
                "SI: the frame ends",
                "SI: its pins change",
                "SI: its pins stay",
            ],
            [
                "PIF: the wait's own end comes first",
                "PIF: the PIF does something to it",
                "PIF: the frame ends",
                "PIF: its pins change",
                "PIF: its pins stay",
            ],
            [
                "AI: the wait's own end comes first",
                "AI: the PIF does something to it",
                "AI: the frame ends",
                "AI: its pins change",
                "AI: its pins stay",
            ],
            [
                "a line of the picture: the wait's own end comes first",
                "a line of the picture: the PIF does something to it",
                "a line of the picture: the frame ends",
                "a line of the picture: its pins change",
                "a line of the picture: its pins stay",
            ],
            [
                "the limit of a frame: the wait's own end comes first",
                "the limit of a frame: the PIF does something to it",
                "the limit of a frame: the frame ends",
                "the limit of a frame: its pins change",
                "the limit of a frame: its pins stay",
            ],
        ];
        let rcp = &self.bus.rcp;
        let why = if own_end {
            0
        } else if !rcp.for_processor.is_empty() {
            1
        } else if rcp.frame_ended {
            2
        } else if self.bus.interrupts() != pins {
            3
        } else {
            4
        };
        let reason = REASONS[event as usize][why];
        if let Some(calls) = &mut self.bus.rcp.calls {
            calls.reason(Part::ProcessorWaits, reason, false, crate::calls::SHORT);
        }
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
        self.picture_at(rgba, false)
    }

    /// The same, from the RDP's upscaled copy at its scale, with `scaled`.
    pub(crate) fn picture_at(
        &mut self,
        rgba: &mut Vec<u8>,
        scaled: bool,
    ) -> Result<Option<Picture>, String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        rgba.clear();
        if !rcp.devices.vi.on() {
            return Ok(None);
        }
        // The RDP makes it from all commands that have started, and finishes them only where it has to (`n64-rdp`'s `picture`).
        rcp.memory.hand_over();
        rcp.memory.counts.pictures += 1;
        let (mut registers, field) = rcp.devices.vi.for_picture();
        filter_vi(&mut registers, self.vi_filter);
        if let Some(why) = rcp.memory.error() {
            return Err(why.into());
        }
        let before = rcp.memory.rdp.waited_nanos();
        let made = if scaled {
            rcp.memory.rdp.picture_scaled(&registers, field, rgba)
        } else {
            rcp.memory.rdp.picture(&registers, field, rgba)
        };
        let waited = rcp.memory.rdp.waited_nanos().saturating_sub(before);
        rcp.memory.counts.picture_nanos += waited;
        match made {
            Ok(picture) => Ok((picture.width > 0 && picture.height > 0).then_some(picture)),
            Err(why) => {
                rcp.memory.fail(why.clone());
                Err(why)
            }
        }
    }

    /// The picture that the last call started, after the GPU is done with it, or nothing (also when the VI showed nothing then). It
    /// starts this field's picture, and does not wait for it. A picture that [`Machine::picture`] makes in between changes nothing.
    pub(crate) fn previous_picture(
        &mut self,
        rgba: &mut Vec<u8>,
        scaled: bool,
    ) -> Result<Option<Picture>, String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        rgba.clear();
        let before = rcp.memory.rdp.waited_nanos();
        let taken = match rcp.memory.picture_started.take() {
            Some(true) => rcp.memory.rdp.take_picture(rgba),
            _ => Ok(None),
        };
        let on = rcp.devices.vi.on();
        let started = match taken {
            Ok(_) if on => {
                rcp.memory.hand_over();
                rcp.memory.counts.pictures += 1;
                let (mut registers, field) = rcp.devices.vi.for_picture();
                filter_vi(&mut registers, self.vi_filter);
                match rcp.memory.error() {
                    Some(why) => Err(why.to_string()),
                    None if scaled => rcp.memory.rdp.start_picture_scaled(&registers, field),
                    None => rcp.memory.rdp.start_picture(&registers, field),
                }
            }
            _ => Ok(()),
        };
        let waited = rcp.memory.rdp.waited_nanos().saturating_sub(before);
        rcp.memory.counts.picture_nanos += waited;
        match (taken, started) {
            (Ok(picture), Ok(())) => {
                rcp.memory.picture_started = Some(on);
                rcp.memory.picture_scaled = scaled;
                Ok(picture.filter(|picture| picture.width > 0 && picture.height > 0))
            }
            (Err(why), _) | (_, Err(why)) => {
                rgba.clear();
                rcp.memory.fail(why.clone());
                Err(why)
            }
        }
    }

    /// As [`Machine::previous_picture`], into a buffer that a front end shares ([`crate::Console::shared_picture`]). Each call starts a
    /// picture, a blank one too when the VI shows nothing, so that the one that the call before started is always given back.
    #[cfg(unix)]
    pub(crate) fn shared_picture(
        &mut self,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::SharedFrame, String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        if rcp.devices.vi.on() {
            rcp.memory.hand_over();
            rcp.memory.counts.pictures += 1;
        }
        let (mut registers, field) = rcp.devices.vi.for_picture();
        filter_vi(&mut registers, self.vi_filter);
        if let Some(why) = rcp.memory.error() {
            return Err(why.to_string());
        }
        let before = rcp.memory.rdp.waited_nanos();
        let shared = rcp.memory.rdp.shared_picture(&registers, field, scaled, follows);
        let waited = rcp.memory.rdp.waited_nanos().saturating_sub(before);
        rcp.memory.counts.picture_nanos += waited;
        // The late picture of the other way is not there any more
        rcp.memory.picture_started = None;
        match shared {
            Ok(mut shared) => {
                shared.picture = shared
                    .picture
                    .filter(|shown| shown.picture.width > 0 && shown.picture.height > 0);
                Ok(shared)
            }
            Err(why) => {
                rcp.memory.fail(why.clone());
                Err(why)
            }
        }
    }

    /// As [`Machine::previous_picture`], in an image that the system shows ([`crate::Console::show_picture`]).
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn show_picture(
        &mut self,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::GpuPicture, String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        if rcp.devices.vi.on() {
            rcp.memory.hand_over();
            rcp.memory.counts.pictures += 1;
        }
        let (mut registers, field) = rcp.devices.vi.for_picture();
        filter_vi(&mut registers, self.vi_filter);
        if let Some(why) = rcp.memory.error() {
            return Err(why.to_string());
        }
        let before = rcp.memory.rdp.waited_nanos();
        let shown = rcp.memory.rdp.show_picture(&registers, field, scaled, follows);
        let waited = rcp.memory.rdp.waited_nanos().saturating_sub(before);
        rcp.memory.counts.picture_nanos += waited;
        rcp.memory.picture_started = None;
        if let Err(why) = &shown {
            rcp.memory.fail(why.clone());
        }
        shown
    }

    /// Starts this frame's picture into a 3-slot linear DMA-BUF ring and hands the completed
    /// previous frame to `f` via [`crate::DmabufEvent`].
    #[cfg(unix)]
    pub(crate) fn dmabuf_picture(
        &mut self,
        scaled: bool,
        follows: bool,
        mut f: impl FnMut(crate::DmabufEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        self.check()?;
        let rcp = &mut self.bus.rcp;
        if rcp.devices.vi.on() {
            rcp.memory.hand_over();
            rcp.memory.counts.pictures += 1;
        }
        let (mut registers, field) = rcp.devices.vi.for_picture();
        filter_vi(&mut registers, self.vi_filter);
        if let Some(why) = rcp.memory.error() {
            return Err(why.to_string());
        }
        let before = rcp.memory.rdp.waited_nanos();
        let res = rcp.memory.rdp.dmabuf_picture(&registers, field, scaled, follows, &mut f);
        let waited = rcp.memory.rdp.waited_nanos().saturating_sub(before);
        rcp.memory.counts.picture_nanos += waited;
        rcp.memory.picture_started = None;
        if let Err(why) = &res {
            rcp.memory.fail(why.clone());
        }
        res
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

    pub(crate) fn plug(&mut self, port: usize, plugged: bool) {
        if port < 4 {
            self.bus.rcp.pif.plug(port, plugged);
            self.bus.rcp.look_at(crate::time::Event::Pif);
        }
    }

    pub(crate) fn insert(&mut self, port: usize, pak: Pak) -> Result<Option<Vec<u8>>, String> {
        if port >= 4 {
            return Err("there is no such port".into());
        }
        self.bus.rcp.pif.insert(port, pak)
    }

    pub(crate) fn rumbles(&self, port: usize) -> bool {
        port < 4 && self.bus.rcp.pif.rumbles(port)
    }

    // What batteries keep

    pub(crate) fn batteries(&self) -> Batteries {
        let Rcp { cartridge, pif, .. } = &self.bus.rcp;
        Batteries {
            cartridge: cartridge.battery(),
            joybus: pif.battery(self.bus.rcp.cycle()),
            paks: [0, 1, 2, 3].map(|port| pif.pak(port).map(<[u8]>::to_vec)),
        }
    }

    pub(crate) fn battery_changes(&self) -> u64 {
        let Rcp { cartridge, pif, .. } = &self.bus.rcp;
        cartridge.battery_changes().wrapping_add(pif.battery_changes())
    }

    // States

    pub(crate) fn state(&mut self, io: &mut StateIo) {
        self.bus.catch_up();
        let cycle = self.bus.rcp.cycle();
        self.bus.rsp.drain_hle(cycle, &mut self.bus.rcp);
        self.bus.look_at_rsp();
        self.bus.rcp.memory.user = crate::memory::User::State;
        self.bus.rcp.memory.finish();
        self.bus.rcp.memory.user = crate::memory::User::Processor;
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
        let now = devices.now;
        let together = P::Processor::fits(&processor, now.div_ceil(PROCESSOR))
            && P::Rsp::fits(&rsp, now / RCP);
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
        self.check()?;
        // The late picture that was started is of the console before the state. The state's own is started in its place, as the call
        // after the state's frame started it, so that the next call gives what it gave then. It changes nothing exact
        if self.bus.rcp.memory.picture_started.is_some() {
            let scaled = self.bus.rcp.memory.picture_scaled;
            self.previous_picture(&mut Vec::new(), scaled)?;
        }
        Ok(())
    }

    // For tools

    pub(crate) fn stops(&self) -> &[Stops] {
        self.bus.stops()
    }

    pub(crate) fn counters(&self) -> Vec<Counter> {
        self.bus.rcp.counters()
    }

    pub(crate) fn memory(&mut self) -> &[u8] {
        self.bus.rcp.memory.user = crate::memory::User::State;
        self.bus.rcp.memory.finish();
        self.bus.rcp.memory.user = crate::memory::User::Processor;
        self.bus.rcp.memory.rdp.bytes()
    }

    pub(crate) fn memory_mut(&mut self) -> &mut [u8] {
        self.bus.rcp.memory.user = crate::memory::User::State;
        self.bus.rcp.memory.finish();
        self.bus.rcp.memory.user = crate::memory::User::Processor;
        let size = self.bus.rcp.memory.size();
        self.bus.rcp.memory.rdp.write(0..size)
    }

    pub(crate) fn set_vi_filter(&mut self, mode: u8) {
        self.vi_filter = mode.min(2);
    }

    pub(crate) fn set_count_per_op(&mut self, factor: u32) {
        self.bus.rcp.devices.vi.set_count_per_op(factor);
    }

    /// Output `(width, height)` for an `"N64R"` GPU command packet, when backed by `PacketRdp`.
    pub(crate) fn gpu_packet_size(&self) -> Option<(u32, u32)> {
        let (mut registers, _) = self.bus.rcp.devices.vi.for_picture();
        filter_vi(&mut registers, self.vi_filter);
        self.bus.rcp.memory.rdp.gpu_packet_size(&registers)
    }

    /// Flushes queued RDP commands and writes this frame's `"N64R"` GPU command packet into `out`.
    pub(crate) fn write_gpu_packet(&mut self, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        self.bus.rcp.memory.hand_over();
        let (mut registers, _) = self.bus.rcp.devices.vi.for_picture();
        filter_vi(&mut registers, self.vi_filter);
        self.bus.rcp.memory.rdp.write_gpu_packet(&registers, out)
    }

    /// Enables or disables FXAA in GPU command-packet presentation, when supported.
    pub(crate) fn set_packet_fxaa(&mut self, on: bool) {
        self.bus.rcp.memory.rdp.set_fxaa(on);
    }

    /// Delivers an asynchronous GPU feedback payload (such as `"N64F"` 1x framebuffer writeback).
    pub(crate) fn apply_gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        self.bus.rcp.memory.rdp.apply_gpu_feedback(format, data);
    }
}
