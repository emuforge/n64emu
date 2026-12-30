//! **What the console needs of the parts in other crates,** in its own words. Each of them meets the console
//! here and nowhere else, so a change to its interface ends here too. Tests use simple parts in their place.
//!
//! Times are in cycles of the RCP, and in the processor's own for the processor.

use std::ops::Range;

use forge_state::{StateIo, Stateful};

use crate::{Counter, Pad, Pak, Picture, bus::Bus, pi::Domain, rcp::Rcp};

/// Which parts a console is made of.
pub(crate) trait Parts: Sized {
    type Processor: Processor<Self>;
    type Rsp: Rsp<Self>;
    type Rdp: Rdp;
    type Cartridge: Cartridge;
    type Pif: Pif;
}

/// **A state is read into something of its own first,** and checked. Only when all of them are right do
/// they take the place of what was there.
pub(crate) trait Kept {
    /// What was read.
    type Read;
    /// What cannot be saved fails the stream.
    fn save(&mut self, io: &mut StateIo);
    /// Reads it, and changes nothing here. What cannot be right fails the stream.
    fn read_state(&self, io: &mut StateIo) -> Self::Read;
    /// # Errors
    /// Why the part cannot go on. Only a part that uses something outside of the console has a reason.
    fn replace(&mut self, read: Self::Read) -> Result<(), String>;
}

/// A part that is only data is read into a copy of it.
impl<T: Stateful + Clone> Kept for T {
    type Read = T;
    fn save(&mut self, io: &mut StateIo) {
        self.state(io);
    }
    fn read_state(&self, io: &mut StateIo) -> T {
        let mut copy = self.clone();
        copy.state(io);
        copy
    }
    fn replace(&mut self, read: T) -> Result<(), String> {
        *self = read;
        Ok(())
    }
}

/// What the processor starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Start {
    pub(crate) pc: u64,
    pub(crate) registers: [u64; 32],
    /// COP0's registers that are given. The others are as the processor has them.
    pub(crate) cop0: [Option<u64>; 32],
    /// How many cycles the processor does nothing before it begins, as if a program that took so long had run: our own start's.
    pub(crate) wait: u64,
}

/// **The state in which a game's own boot code begins,** after power-on or a reset. It comes from `n64-pif`, which
/// says what is known of it. The PIF has its own part of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Boot {
    pub(crate) start: Start,
    /// What DMEM and then IMEM have, 4 KiB each.
    pub(crate) rsp: Box<[u8; 0x2000]>,
    /// The PI's settings for domain 1.
    pub(crate) domain: Domain,
    /// **Our own start** ([`n64_pif::boot::OwnStart`]): what the core puts into the memory and the RCP before the game, in place of its boot code.
    pub(crate) own: Option<std::sync::Arc<OwnBoot>>,
}

/// What our own start puts into the memory, as the core does it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnBoot {
    /// The bytes that are copied from the ROM, and the physical address where they go.
    pub(crate) copy: Vec<u8>,
    pub(crate) copy_to: u32,
    /// Other words of RDRAM, with their physical addresses.
    pub(crate) words: Vec<(u32, u32)>,
    /// How RDRAM is set up.
    pub(crate) rdram: n64_pif::boot::Rdram,
    /// The MI's count of bytes for repeated writes, minus one.
    pub(crate) mi_repeat: u32,
    /// `PI_DRAM_ADDR` and `PI_CART_ADDR`.
    pub(crate) pi_addresses: (u32, u32),
    /// The RSP's scalar registers that are given, by number.
    pub(crate) rsp_scalar: Vec<(usize, u32)>,
    /// Its vector registers that are given, by number, from element 0 on.
    pub(crate) rsp_vector: Vec<(usize, [u16; 8])>,
}

/// The processor. **It leads:** it calls [`Bus`] for each access that leaves its caches.
pub(crate) trait Processor<P: Parts>: Kept {
    /// Starts the game's boot code, when the console is turned on or gets an NMI.
    fn start(&mut self, start: &Start, nmi: bool);
    /// Runs until its time is [`Bus::stop_at`] or later, which each call to the bus can make earlier. **It uses the bus only
    /// at times before that,** which never go back, and what it has to do later waits for the next call. Its own time can
    /// be past the stop, also when a write that waited makes the stop earlier. One that has stopped for good returns at once.
    fn run(&mut self, bus: &mut Bus<P>);
    /// It stops until the console is turned off.
    fn freeze(&mut self);
    /// While it waits in a loop, the time, in its cycles, before which it does nothing else as long as what it sees stays as it is
    /// ([`n64_vr4300::Vr4300::waits_until`]). `None` when it does not wait.
    fn waits_until(&self) -> Option<u64> {
        None
    }
    /// **What a wait sees from outside, as the bus has it now:** the interrupt pins, or [`Bus::raised`] for a loop that turns interrupts off and on by itself.
    fn seen(&self, bus: &Bus<P>) -> u32 {
        bus.interrupts().into()
    }
    /// Whether this is what it saw last: [`Processor::waits_until`] holds only while the bus has the same.
    fn saw(&self, seen: u32) -> bool {
        let _ = seen;
        true
    }
    /// Runs up to `stop`, which is not after [`Bus::stop_at`], with this from [`Processor::seen`] in place of what the bus has. It is only called while it
    /// waits, before `stop` and [`Processor::waits_until`], so that it uses nothing of the bus but MI_INTERRUPT and MI_MASK.
    fn run_held(&mut self, bus: &mut Bus<P>, seen: u32, stop: u64) {
        let _ = (seen, stop);
        self.run(bus);
    }
    /// Whether a state that was read can be from this time, in its own cycles.
    fn fits(read: &Self::Read, at: u64) -> bool;
    /// **For developers:** its time, in its own cycles, for the scheduler's counters ([`crate::calls`]). A part without one gives 0.
    fn now(&self) -> u64 {
        0
    }
}

/// The RSP, with its memories, registers and DMA. It uses [`RspBus`], which [`Rcp`] is.
pub(crate) trait Rsp<P: Parts>: Kept {
    /// **For developers:** where its program is, a number made from its scalar registers, whether its DMA runs, and its time. `None` while
    /// it is halted, or for a part that has no program.
    fn place(&self) -> Option<(u16, u64, bool, u64)> {
        None
    }
    /// Our own start gives it these registers, and leaves its others ([`OwnBoot`]). A part without registers does nothing.
    fn own_start(&mut self, own: &OwnBoot) {
        let _ = own;
    }
    /// Runs up to this time and at it.
    fn run_to(&mut self, at: u64, bus: &mut Rcp<P>);
    /// The same, and counts how often the processor would stop with each of its bounds. It is for developers.
    fn run_to_counted(&mut self, at: u64, bus: &mut Rcp<P>, counts: &mut RspCounts) {
        let _ = counts;
        self.run_to(at, bus);
    }
    /// **Runs up to `at` at the most, and returns at the first cycle at which it could have called [`RspBus::set_interrupt`] or
    /// [`RspBus::write_dpc`],** with the cycle that it ran up to, which is not before its last time. It is the same as [`Rsp::run_to`] of that
    /// cycle. It can return earlier than its first such call, and never later. The default goes up to [`Rsp::next_signal`].
    fn run_to_signal(&mut self, at: u64, bus: &mut Rcp<P>) -> u64 {
        let to = self.next_signal().map_or(at, |signal| signal.min(at));
        self.run_to(to, bus);
        to
    }
    /// **Runs up to `at` at the most, and makes no call of the bus at all:** it stops at the end of the last cycle before the first one in
    /// which it would make one, and gives that cycle. It is the same as [`Rsp::run_to`] of it. It can stop earlier, and gives at least its own
    /// time. The default goes up to just before [`Rsp::next_event`], which is never later than such a call.
    fn run_to_call(&mut self, at: u64, bus: &mut Rcp<P>) -> u64 {
        let to = self.next_event().map_or(at, |event| event.saturating_sub(1).min(at));
        self.run_to(to, bus);
        to
    }
    /// **Remembers the state as it is now, cheaply,** for [`Rsp::rewind`]. `false`: it cannot, and the console does not let it lead.
    fn mark(&mut self) -> bool {
        false
    }
    /// **Goes back to the state at the last mark,** as after `run_to` up to its time. It is only asked when the RSP made no call of the bus
    /// and had no access since. `false`: there is no mark.
    fn rewind(&mut self) -> bool {
        false
    }
    /// The first time at which [`Rsp::run_to`] can use anything of the bus, or what can be seen of it changes by itself. It can be
    /// too early, and never too late. `None` is never. It is after the last call, and every call here can change it.
    fn next_event(&self) -> Option<u64>;
    /// The first time at which [`Rsp::run_to`] could call [`RspBus::set_interrupt`] or [`RspBus::write_dpc`]: what others can see
    /// without an access. It is the same as [`Rsp::next_event`] or later. Too early is fine, and too late never.
    fn next_signal(&self) -> Option<u64>;
    /// What the processor reads from 04000000 to 040BFFFF.
    fn read(&mut self, at: u64, address: u32, bus: &mut Rcp<P>) -> u32;
    /// What it writes there, with all 32 bits as they are on SysAD.
    fn write(&mut self, at: u64, address: u32, value: u32, bus: &mut Rcp<P>);
    /// Its data memory, for when the processor starts the RDP on commands in it. It changes nothing.
    fn dmem(&mut self, at: u64, bus: &mut Rcp<P>) -> [u8; 4096];
    /// Whether a state that was read can be from this time.
    fn fits(read: &Self::Read, at: u64) -> bool;
    /// It runs no program.
    fn halted(&self) -> bool;
    /// **For developers:** its time, in its own cycles, for the scheduler's counters ([`crate::calls`]). A part without one gives 0.
    fn clock(&self) -> u64 {
        0
    }
    /// **For developers:** a bound before which [`Rsp::run_to`] makes no call of the bus, further than [`Rsp::next_event`] where it can
    /// be found (`n64_rsp::Rsp::far_event`). `None`: not known.
    fn far_event(&mut self) -> Option<u64> {
        None
    }
    /// **The RDP's registers changed otherwise than [`RspBus::dpc_steady_until`] foresaw,** as the processor wrote one, or a state was loaded.
    /// It has been run up to then, and its signal is looked at again after this.
    fn dpc_changed(&mut self, _at: u64, _dpc_frozen: bool) {}
    /// Completes any deferred HLE task state into hardware registers and `RealRdp` before saving a
    /// state or leaving HLE mode, so the hardware state is self-contained in both HLE and LLE.
    fn drain_hle(&mut self, _at: u64, _bus: &mut Rcp<P>) {}
}

/// What [`Rsp::run_to_counted`] counted: the RSP's cycles, and how often the processor would have stopped with each of its bounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RspCounts {
    /// The cycles that the RSP's program took.
    pub cycles: u64,
    /// Stops at each step or DMA row (`next_event`).
    pub near_stops: u64,
    /// Stops with its bound that looks further, which is not used.
    pub far_stops: u64,
    /// Stops at its signals (`next_signal`), which the console uses.
    pub signal_stops: u64,
    /// How often what it found ahead had to be found again.
    pub found: u64,
}

/// **For developers:** how many of the RSP's steps were spent going around a loop with the same scalar registers, as when it waits for its
/// DMA or for room for commands. It is an estimate from outside: a place that is seen again within 64 cycles with the same registers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RspSpins {
    /// Cycles that were looked at.
    pub cycles: u64,
    /// Cycles in such loops.
    pub spinning: u64,
    /// Those of them while its DMA ran.
    pub with_dma: u64,
    last: Vec<(u64, u64)>,
    clock: u64,
}

impl RspSpins {
    /// Notes where it is now.
    pub(crate) fn note(&mut self, (pc, registers, dma, clock): (u16, u64, bool, u64)) {
        if self.last.is_empty() {
            self.last = vec![(0, 0); 1024];
        }
        let passed = clock.saturating_sub(self.clock);
        if self.clock != 0 {
            self.cycles += passed;
        }
        let slot = &mut self.last[usize::from(pc >> 2) & 1023];
        if slot.0 == registers && clock > slot.1 && clock - slot.1 <= 64 {
            self.spinning += passed;
            self.with_dma += if dma { passed } else { 0 };
        }
        *slot = (registers, clock);
        self.clock = clock;
    }
}

/// What the RSP is connected to.
pub(crate) trait RspBus {
    /// How long a row of a DMA takes that starts now. It only records who uses the memory.
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32;
    /// Moves a row from RDRAM, when it ends.
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]);
    /// Moves a row to RDRAM, when it ends.
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]);
    fn read_dpc(&mut self, at: u64, register: u8) -> u32;
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]);
    fn set_interrupt(&mut self, at: u64, on: bool);
    /// The first time after `at` at which one of these registers of the RDP's command interface could read otherwise, unless something
    /// else uses the console. It can be too early, and never too late ([`crate::dpc::Dpc::steady_until`]).
    fn dpc_steady_until(&mut self, at: u64, registers: u8) -> u64;
}

/// The RDP, with the main memory that it shares with the console, and the VI's picture. **It knows no time,** and the
/// console decides when something is done.
pub(crate) trait Rdp: Kept {
    /// How many 64-bit words the command has that starts with this one. It is at least 1 and at most 22.
    fn length(first: u64) -> usize;
    /// The memory's bytes. Where [`Rdp::pending_writes`] has them, [`Rdp::finish`] comes first.
    fn bytes(&mut self) -> &[u8];
    /// The same, to write to this part. Where [`Rdp::pending`] has any of it, [`Rdp::finish`] comes first.
    fn write(&mut self, range: Range<u32>) -> &mut [u8];
    /// The ninth bits of the 4 bytes at this address, which is a multiple of 4. The first byte's is bit 3.
    fn ninth(&mut self, address: u32) -> u8;
    fn set_ninth(&mut self, address: u32, bits: u8);
    /// Updates the ninth bits of whole 4-byte words starting at `first` (a multiple of 4) using [`crate::NinthBits::OddByte`]
    /// rules (bit 0 of bytes 1 and 3 of each word), returning how many words changed.
    fn write_ninth_odd_words(&mut self, first: u32, piece: &[u8]) -> u64 {
        let mut changed = 0;
        for (word, bytes) in (first..).step_by(4).zip(piece.as_chunks::<4>().0) {
            let bits = ((bytes[1] & 1) * 0b1100) | ((bytes[3] & 1) * 0b0011);
            if self.ninth(word) != bits {
                changed += 1;
                self.set_ninth(word, bits);
            }
        }
        changed
    }
    /// Whole commands.
    ///
    /// # Errors
    /// Why the RDP cannot go on. It is the same for the calls below.
    fn commands(&mut self, words: &[u64]) -> Result<(), String>;
    /// All commands are done, and the memory is as they left it.
    fn finish(&mut self) -> Result<(), String>;
    /// What the commands since the last [`Rdp::finish`] could read or write. It can be too much.
    fn pending(&self) -> &[Range<u32>];
    /// What they could write.
    fn pending_writes(&self) -> &[Range<u32>];
    /// What the commands that the GPU was not given yet could read or write. Before a write there that is not in
    /// [`Rdp::pending_writes`], [`Rdp::send`] is enough. Without a GPU it is all of [`Rdp::pending`].
    fn unsent(&self) -> &[Range<u32>] {
        self.pending()
    }
    /// Gives the GPU those commands with the bytes as they are now, and does not wait. Without a GPU it is [`Rdp::finish`].
    fn send(&mut self) -> Result<(), String> {
        self.finish()
    }
    /// The picture of one field, with its filters. It depends on nothing but this, the memory and the state. When it is
    /// interlaced, it has only the field's own rows. It is empty when the VI shows nothing. `rgba` has nothing else in it after.
    fn picture(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String>;
    /// Starts [`Rdp::picture`], and does not wait for it: [`Rdp::take_picture`] gives it later, the same as `picture` would now.
    /// Without a GPU, nothing is started.
    fn start_picture(&mut self, _registers: &[u32; 14], _field: u64) -> Result<(), String> {
        Ok(())
    }
    /// The same at the render scale, as [`Rdp::picture_scaled`] would make it now. Without one, it is [`Rdp::start_picture`].
    fn start_picture_scaled(&mut self, registers: &[u32; 14], field: u64) -> Result<(), String> {
        self.start_picture(registers, field)
    }
    /// The picture that was started last, after the GPU is done with it, or nothing. Without a GPU, it is [`Rdp::picture`]'s blank one.
    fn take_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Option<Picture>, String> {
        rgba.clear();
        Ok(Some(Picture::default()))
    }
    /// Sets the scale of the upscaled picture, an extra that changes nothing exact. An RDP without a GPU has only 1.
    fn set_render_scale(&mut self, scale: u32) -> Result<(), String> {
        if scale == 1 { Ok(()) } else { Err("this RDP has no upscaled picture".into()) }
    }
    /// Whether the scaled pictures are drawn with the GPU's triangle hardware. It changes nothing exact. An RDP without a GPU cannot.
    fn set_raster(&mut self, on: bool) -> Result<(), String> {
        if on { Err("this RDP has no GPU to draw with".into()) } else { Ok(()) }
    }
    /// Why that stopped by itself, once. The scaled pictures are the exact RDP's again.
    fn raster_stopped(&mut self) -> Option<String> {
        None
    }
    /// The picture at that scale. Without one, it is [`Rdp::picture`].
    fn picture_scaled(
        &mut self,
        registers: &[u32; 14],
        field: u64,
        rgba: &mut Vec<u8>,
    ) -> Result<Picture, String> {
        self.picture(registers, field, rgba)
    }
    /// The GPU's UUID and its driver's (`VkPhysicalDeviceIDProperties`), for a front end that shares pictures with it. Without a GPU, none.
    fn uuids(&self) -> Option<([u8; 16], [u8; 16])> {
        None
    }
    /// Turns shared pictures on or off ([`Rdp::shared_picture`]). Without a GPU, it cannot.
    fn share(&mut self, _on: bool) -> Result<(), String> {
        Err("there is no GPU to share pictures from".into())
    }
    /// Starts this frame's picture in a buffer of the GPU that a front end reads (at the render scale when `scaled`), woven with the last
    /// field when `follows`, and gives the one that the call before started. It does not wait for the GPU.
    #[cfg(unix)]
    fn shared_picture(
        &mut self,
        _registers: &[u32; 14],
        _field: u64,
        _scaled: bool,
        _follows: bool,
    ) -> Result<crate::SharedFrame, String> {
        Err("there is no GPU to share pictures from".into())
    }
    /// Starts this frame's picture into a 3-slot linear DMA-BUF ring and hands the completed
    /// previous frame to `f` via [`crate::DmabufEvent`].
    #[cfg(unix)]
    fn dmabuf_picture(
        &mut self,
        _registers: &[u32; 14],
        _field: u64,
        _scaled: bool,
        _follows: bool,
        _f: &mut dyn FnMut(crate::DmabufEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        Err("there is no GPU to export DMA-BUF pictures from".into())
    }
    /// Whether the system can show the GPU's pictures from where they are.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn shows_pictures(&self) -> bool {
        false
    }
    /// Starts this frame's picture in an image that the system shows from where it is ([`crate::Console::show_picture`]).
    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn show_picture(
        &mut self,
        _registers: &[u32; 14],
        _field: u64,
        _scaled: bool,
        _follows: bool,
    ) -> Result<crate::GpuPicture, String> {
        Ok(crate::GpuPicture::Gone("there is no GPU".into()))
    }
    /// **For developers:** measures the GPU's time in each pass, or stops.
    fn time_passes(&mut self, _on: bool) {}
    /// What was measured: name, milliseconds, how often.
    fn pass_times(&self) -> Vec<(String, f64, u64)> {
        Vec::new()
    }
    /// **For developers:** why the process waited for the GPU: by name, how often and the host's nanoseconds. It is in no state.
    fn waits(&self) -> Vec<(&'static str, u64, u64)> {
        Vec::new()
    }
    /// **For developers:** the host's nanoseconds in all of them.
    fn waited_nanos(&self) -> u64 {
        0
    }
    /// **For developers:** the host's time in each part of the RDP's work on the core's thread: name, calls, nanoseconds.
    fn host_times(&self) -> Vec<(&'static str, u64, u64)> {
        Vec::new()
    }
    /// **For developers:** measures the host's time in each wait, or stops. It changes no result.
    fn time_waits(&mut self, _on: bool) {}
    /// The shaders that were used, for a front end to keep. An RDP without shaders has none.
    fn shader_list(&self) -> Vec<u8> {
        Vec::new()
    }
    /// Compiles the shaders of such a list ahead. It changes no result.
    fn compile_ahead(&mut self, _list: &[u8]) {}
    /// Output `(width, height)` for an `"N64R"` GPU command packet, when backed by `PacketRdp`.
    fn gpu_packet_size(&self, _registers: &[u32; 14]) -> Option<(u32, u32)> {
        None
    }
    /// Serializes this frame's `"N64R"` GPU command packet into `out`, returning `(width, height)`.
    fn write_gpu_packet(
        &mut self,
        _registers: &[u32; 14],
        _out: &mut Vec<u8>,
    ) -> Option<(u32, u32)> {
        None
    }
    /// Enables or disables FXAA in GPU command-packet presentation, when supported.
    fn set_fxaa(&mut self, _on: bool) {}
    /// Receives an asynchronous GPU feedback payload (such as `"N64F"` 1x framebuffer writeback).
    fn apply_gpu_feedback(&mut self, _format: [u8; 4], _data: &[u8]) {}
}

/// What is on the parallel bus.
pub(crate) trait Cartridge: Kept {
    /// Reads from the bus. `latched` is the address that was last put on it, and `offset` how many bytes were
    /// already moved since then. All of `data` is filled, also where nothing answers.
    fn read(&mut self, at: u64, latched: u32, offset: u32, data: &mut [u8]);
    /// Writes to it, in the same way.
    fn write(&mut self, at: u64, latched: u32, offset: u32, data: &[u8]);
    /// What its battery keeps.
    fn battery(&self) -> Vec<u8>;
    /// A number that changes with what the battery keeps.
    fn battery_changes(&self) -> u64;
    /// How often it was used in ways that have more than one meaning, with what each one is. It is not in states.
    fn counters(&self) -> Vec<Counter>;
}

/// What the PIF does to the processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PifEvent {
    /// The reset button was pressed. [`Pif::warns_of_reset`] has changed.
    ResetWarning,
    /// The processor gets an NMI, and the game's boot code starts again.
    Nmi,
    /// The processor stops for good.
    Freeze,
}

/// The PIF, with all that is on its joybus.
pub(crate) trait Pif: Kept {
    fn read_word(&mut self, at: u64, address: u32) -> u32;
    fn write_word(&mut self, at: u64, address: u32, value: u32);
    fn write_block(&mut self, at: u64, address: u32, data: &[u8; 64]);
    /// Runs the joybus, and reads. It also gives how long the PIF takes before it answers. Only a game's own read calls it.
    fn read_block(&mut self, at: u64, address: u32, pads: &[Pad; 4]) -> ([u8; 64], u64);
    /// The reset button is pressed or let go.
    fn reset_button(&mut self, at: u64, pressed: bool);
    /// When [`Pif::event`] next has something, or [`crate::time::NEVER`]. It can be too early, and never too late.
    fn next_event(&self) -> u64;
    /// What happens at or before this time, one at a time.
    fn event(&mut self, at: u64) -> Option<PifEvent>;
    /// The interrupt pin for a reset.
    fn warns_of_reset(&self) -> bool;
    /// Plugs a controller in or takes it out. Its pak stays with the port. The same again changes nothing.
    fn plug(&mut self, port: usize, plugged: bool);
    /// Puts another pak into this port's controller. It gives back the data of the Controller Pak that was there.
    ///
    /// # Errors
    /// The new one's data is not right. Then nothing changed.
    fn insert(&mut self, port: usize, pak: Pak) -> Result<Option<Vec<u8>>, String>;
    /// The data of the Controller Pak in this port, if it has one.
    fn pak(&self, port: usize) -> Option<&[u8]>;
    /// A number that changes with it.
    fn pak_changes(&self, port: usize) -> u64;
    /// The motor of this port's pak runs.
    fn rumbles(&self, port: usize) -> bool;
    /// What the cartridge keeps on the joybus. **Paks are kept apart,** as they are not the cartridge's. A clock is kept as it
    /// is at this time.
    fn battery(&self, at: u64) -> Vec<u8>;
    fn battery_changes(&self) -> u64;
    fn counters(&self) -> Vec<Counter>;
}
