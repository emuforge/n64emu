//! The console as a front end sees it.

use forge_state::StateIo;

use crate::{
    Counter, Pad, Pak, Picture, PowerOn, Probe, Region, SETTINGS, Stops, Unknown,
    joined::{self, Joined},
    machine::{Batteries, Machine},
    parts::RspCounts,
    settings::{CPU_HLE, MEMORY, PAK, RDP_HLE, REGION, RSP_HLE},
};

pub use n64_pif::boot::{ChosenBy, Cic, KeptCic};

/// Which GPU the RDP uses. It is opened when the console is made. **The core never takes the first one that it finds.**
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Graphics {
    /// The name of a Vulkan device, as [`graphics_devices`](crate::graphics_devices) gives it, or a part of it that only one device has.
    /// Without one, it is a device that runs on the CPU, such as Mesa's llvmpipe.
    pub device: Option<String>,
}

/// How a console is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// A value for each of [`SETTINGS`]. One that it does not have is the default.
    pub settings: Vec<usize>,
    /// What else has to be the same for two runs to be the same.
    pub power_on: PowerOn,
    /// The game's id, as the front end has it. With it, the security chip that was found out is kept in the save.
    pub game: String,
    /// What [`Console::battery`] gave, if there is a save.
    pub battery: Option<Vec<u8>>,
    /// What [`Console::pak`] gave for each port, if there is something. It is also kept while another pak is plugged in.
    pub paks: [Option<Vec<u8>>; 4],
    /// Which GPU it uses. It changes nothing that comes out.
    pub graphics: Graphics,
    /// **For developers, and never a setting for players:** what the console has when the game's boot code begins, where no source says it.
    pub unknown: Unknown,
    /// **For developers, and never a setting for players:** which way the console goes where no source says it.
    pub guesses: Guesses,
    /// **For developers, and never a setting for players:** how many cycles our own start waits before the game begins, in place of its
    /// guess ([`n64_pif::boot::OwnStart::wait`]). It is so that a game can be compared with its own boot code at the same time.
    pub own_start_wait: Option<u64>,
    /// **For developers, and never a setting for players:** parts of our own start with other values, by their names
    /// ([`n64_pif::boot::OwnStart::try_value`]), to find what the boot code of other chips leaves.
    pub own_start_tries: Vec<(String, u64)>,
    /// **The RSP's recompiler** (`n64-rsp-jit`): on by default. It changes nothing that comes out, only the speed. Off runs the RSP's
    /// interpreter alone, for developers.
    pub rsp_recompiler: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            settings: SETTINGS.iter().map(|setting| setting.default).collect(),
            power_on: PowerOn::default(),
            game: String::new(),
            battery: None,
            paks: [const { None }; 4],
            graphics: Graphics::default(),
            unknown: Unknown::default(),
            guesses: Guesses::default(),
            own_start_wait: None,
            own_start_tries: Vec::new(),
            rsp_recompiler: true,
        }
    }
}

impl Options {
    /// The value of a setting.
    pub(crate) fn value(&self, at: usize) -> usize {
        let Some(setting) = SETTINGS.get(at) else { return 0 };
        let value = self.settings.get(at).copied();
        value.filter(|&value| value < setting.values.len()).unwrap_or(setting.default)
    }

    /// Which console it is, or `None` when the game says it.
    pub(crate) fn region(&self) -> Option<Region> {
        [None, Some(Region::Ntsc), Some(Region::Pal), Some(Region::Mpal)][self.value(REGION)]
    }

    /// How many bytes of memory it has.
    pub(crate) fn memory(&self) -> u32 {
        [8 << 20, 4 << 20][self.value(MEMORY)]
    }

    /// Whether fast HLE CPU mode (direct-RDRAM dynarec + coarse RCP sync) is enabled.
    pub(crate) fn cpu_hle(&self) -> bool {
        self.value(CPU_HLE) == 1
    }

    /// Whether fast HLE RSP mode (native audio & graphics microcode HLE feeding `RealRdp`) is enabled.
    pub(crate) fn rsp_hle(&self) -> bool {
        self.value(RSP_HLE) == 1
    }

    /// Whether the scaled pictures are drawn with the GPU's triangle hardware.
    pub(crate) fn rdp_hle(&self) -> bool {
        self.value(RDP_HLE) == 1
    }
}

/// What a 32-bit write in the MI's normal mode puts in the other half of the bus, which a chip takes for a register at 4 in its 8 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OddRegisterWrites {
    /// The same word.
    Both,
    /// Zeros.
    Zeros,
    /// What the last write to a chip's register had in that half.
    Before,
}

/// What a write that is not the RDP's puts in the ninth bits of the bytes that it writes. Both ways fit what was measured on the owner's
/// console (`timing.rs`, [`crate::timing`]'s `NINTH_BITS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NinthBits {
    /// Each byte that is written gets bit 0 of the second byte of its 16 bits, as it is on the bus. A byte that is not written keeps its own.
    OddByte,
    /// Both bytes of each 16 bits that a write touches get their own bit 0, as it is on the bus, also the one that is not written.
    OwnByte,
}

/// **For developers, and never a setting for players:** the way chosen for things that no source says, where one could make a game hang. The
/// defaults are those that the sources make likelier (`timing.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guesses {
    /// A read of an RDRAM chip's register that no chip answers never gets an answer, and is not 0.
    pub registers_without_chip_hang: bool,
    /// A read of a cache line in the range of RDRAM's registers never gets an answer.
    pub register_lines_hang: bool,
    /// A chip whose Delay is late takes what is late as the next register's, so that a write to DeviceId is one to Delay after a reset.
    pub late_writes_take_next_register: bool,
    /// What a chip gets for a register at 4 in its 8 bytes, from a write in the MI's normal mode.
    pub odd_register_writes: OddRegisterWrites,
    /// What a write that is not the RDP's puts in the ninth bits.
    pub ninth_bits: NinthBits,
}

impl Default for Guesses {
    fn default() -> Self {
        Self {
            registers_without_chip_hang: crate::timing::REGISTERS_WITHOUT_CHIP_HANG,
            register_lines_hang: crate::timing::REGISTER_LINES_HANG,
            late_writes_take_next_register: crate::timing::LATE_WRITES_TAKE_NEXT_REGISTER,
            odd_register_writes: crate::timing::ODD_REGISTER_WRITES,
            ninth_bits: crate::timing::NINTH_BITS,
        }
    }
}

/// Why a console cannot be made, in words for the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The file is not a game.
    Game(String),
    /// **What batteries kept cannot be read.** It can be damaged, or from a newer build. The front end keeps that file as it is. It may
    /// start the game without it only if it does not write over it.
    Save(String),
    /// The GPU that [`Graphics`] names is not there, or cannot be used.
    Graphics(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Game(why) | Self::Save(why) | Self::Graphics(why)) = self;
        f.write_str(why)
    }
}

impl std::error::Error for StartError {}

/// What [`Console::load_state`] replaced. **It is not anywhere else.** The front end keeps copies of all that is here before it writes
/// what the console has now over the old saves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use = "the saves from before the state can be in it, and are nowhere else"]
pub struct Loaded {
    /// What [`Console::battery`] gave before, if the state changed it.
    pub battery_before: Option<Vec<u8>>,
    /// The Controller Pak that was in each port before, if the state changed it or took it out.
    pub paks_before: [Option<Vec<u8>>; 4],
}

/// What is kept for a cartridge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Save {
    pub(crate) cartridge: Vec<u8>,
    pub(crate) joybus: Vec<u8>,
    /// The security chip that a trial found.
    pub(crate) cic: Option<KeptCic>,
}

impl Save {
    fn section(&mut self, io: &mut StateIo) {
        let Self { cartridge, joybus, cic } = self;
        io.section(*b"SAVE", 1, |io, _| {
            io.blob(cartridge);
            io.blob(joybus);
            io.io(cic);
        });
    }

    pub(crate) fn read(kept: &[u8]) -> Result<Self, String> {
        if forge_state::check(kept)? != [*b"SAVE"] {
            return Err("this is not a save of n64emu".into());
        }
        let mut save = Self::default();
        let mut io = StateIo::load(kept.to_vec());
        save.section(&mut io);
        io.failed().map_or(Ok(save), |why| Err(why.into()))
    }

    fn write(mut self) -> Vec<u8> {
        let mut io = StateIo::save();
        self.section(&mut io);
        io.into_bytes()
    }
}

/// A Nintendo 64 with a game in it. Its RDP runs on the GPU that [`Graphics`] names.
pub struct Console {
    machine: Box<Machine<Joined>>,
    cic: (Cic, ChosenBy),
    kept_cic: Option<KeptCic>,
    /// The Controller Paks that are not plugged in.
    paks: [Option<Vec<u8>>; 4],
    /// The game's first 64 bytes, for developers.
    header: [u8; 64],
    own_start: bool,
    /// The setting `pak`: a Controller Pak in every controller.
    pak_on: bool,
    /// The app's Rumble setting ([`Console::set_rumble`]).
    rumble_on: bool,
    /// **The lists of hot code that the front end gave** ([`Console::use_hot_code`]), kept to be given back: the RSP's recompiler, when it
    /// is on, replaces its own list with that of this run ([`Console::hot_code`]). It is in no state.
    #[cfg(not(target_arch = "wasm32"))]
    hot: Vec<n64_jit::HotList>,
}

impl Console {
    /// Turns a console on with a game, whose file can have any of the usual orders of its bytes. The first controller is
    /// plugged in. **The first start of a game can take some seconds,** while it is found out which security chip it has.
    ///
    /// # Errors
    /// Why it cannot be started. When it is [`StartError::Save`], the saves have to be left as they are.
    pub fn new(game: &[u8], options: &Options) -> Result<Self, StartError> {
        let joined::Start { set, cic, by, kept, header, own } = joined::start(game, options)?;
        let mut machine = Box::new(Machine::new(set));
        machine.bus.guesses = options.guesses;
        machine.bus.rcp.memory.ninth_bits = options.guesses.ninth_bits;
        let paks = options.paks.clone();
        let mut new = Self {
            machine,
            cic: (cic, by),
            kept_cic: kept,
            paks,
            header,
            own_start: own,
            pak_on: options.value(PAK) == 1,
            rumble_on: true,
            #[cfg(not(target_arch = "wasm32"))]
            hot: Vec::new(),
        };
        // Where Cranelift cannot compile for the host, the interpreters run alone
        if options.rsp_recompiler {
            let _ = new.use_rsp_recompiler(false);
        }
        if options.cpu_hle() {
            let _ = new.use_cpu_hle();
        }
        if options.rsp_hle() {
            new.set_rsp_hle(true);
        }
        // Where the GPU cannot, the exact pictures are shown
        if options.rdp_hle() {
            let _ = new.set_rdp_hle(true);
        }
        new.plug(0, true);
        // All paks are looked at first, so that a bad one is not found after something has run
        for (port, data) in options.paks.iter().enumerate() {
            let data = data.clone().unwrap_or_default();
            new.machine.insert(port, Pak::Memory(data)).map_err(StartError::Save)?;
            new.machine.insert(port, Pak::None).map_err(StartError::Save)?;
        }
        for port in 0..4 {
            new.set_pak(port).map_err(StartError::Save)?;
        }
        Ok(new)
    }

    /// Runs one frame, which is one field of the picture, with what is held. **It ends where the picture ends,** so the
    /// game's work after that is in the next call, with newer buttons. While there is no picture, a frame takes as long
    /// as the region's usual one. It never takes more than 50 ms of the console's time.
    ///
    /// Without `sound`, there is none for this frame. It changes nothing else.
    ///
    /// # Errors
    /// Why the console cannot go on, in words for the player. It can go on with a state that is loaded then.
    pub fn run_frame(&mut self, pads: [Pad; 4], sound: bool) -> Result<(), String> {
        self.machine.run_frame(pads, sound)
    }

    /// Puts the last frame's picture into `rgba`, with four bytes for each dot. **An interlaced picture has only its own field's
    /// rows:** [`Weaver`](crate::Weaver) puts two together. It depends only on the console as it is now, and changes nothing. When there is
    /// none, it is black: 640 by 240 dots, or 640 by 288 on PAL.
    ///
    /// # Errors
    /// As [`Console::run_frame`].
    pub fn picture(&mut self, rgba: &mut Vec<u8>) -> Result<Picture, String> {
        let picture = self.machine.picture(rgba)?;
        Ok(picture.unwrap_or_else(|| black(self.machine.bus.region(), rgba)))
    }

    /// As [`Console::previous_picture`], at the render scale ([`Console::set_render_scale`]): one frame later, without waiting.
    ///
    /// # Errors
    /// As [`Console::run_frame`].
    pub fn previous_picture_scaled(&mut self, rgba: &mut Vec<u8>) -> Result<Picture, String> {
        let picture = self.machine.previous_picture(rgba, true)?;
        Ok(picture.unwrap_or_else(|| black(self.machine.bus.region(), rgba)))
    }

    /// The RDP's GPU and its driver, by their UUIDs (`VkPhysicalDeviceIDProperties`), for a front end that shares pictures with it
    /// ([`Console::shared_picture`]). None without a GPU.
    #[must_use]
    pub fn gpu_uuids(&self) -> Option<([u8; 16], [u8; 16])> {
        crate::parts::Rdp::uuids(&self.machine.bus.rcp.memory.rdp)
    }

    /// Turns shared pictures on or off. **It changes nothing exact,** and it is no part of a state.
    ///
    /// # Errors
    /// There is no GPU, or it cannot export its memory: then the front end takes pixels, and the console goes on.
    pub fn share_pictures(&mut self, on: bool) -> Result<(), String> {
        crate::parts::Rdp::share(&mut self.machine.bus.rcp.memory.rdp, on)
    }

    /// **One frame later, without waiting, and with no copy:** as [`Console::previous_picture`], but the picture stays in the GPU's memory,
    /// which the front end reads (`n64-rdp`'s `Shared` says how). It is at the render scale when `scaled` ([`Console::set_render_scale`]),
    /// and woven with the last field when `follows`: this call is for the frame right after the last call's. **It changes nothing exact.**
    /// [`Console::share_pictures`] comes first.
    ///
    /// # Errors
    /// As [`Console::run_frame`], or sharing is off.
    #[cfg(unix)]
    pub fn shared_picture(
        &mut self,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::SharedFrame, String> {
        self.machine.shared_picture(scaled, follows)
    }

    /// Whether the system can show the GPU's pictures from where they are ([`Console::show_picture`]).
    #[cfg(any(target_os = "android", target_os = "macos"))]
    #[must_use]
    pub fn shows_pictures(&self) -> bool {
        crate::parts::Rdp::shows_pictures(&self.machine.bus.rcp.memory.rdp)
    }

    /// **Without waiting, and with no copy through the host's memory:** starts the picture of the frame that ended last in an image that
    /// Android or macOS shows from where it is, `scaled` and woven as [`Console::shared_picture`] says. On Android it is this frame's, with a
    /// fence that says when the GPU is done. On macOS it is the one that the call before started. **It changes nothing exact.**
    ///
    /// # Errors
    /// As [`Console::run_frame`].
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn show_picture(
        &mut self,
        scaled: bool,
        follows: bool,
    ) -> Result<crate::GpuPicture, String> {
        self.machine.show_picture(scaled, follows)
    }

    /// Starts this frame's picture into a 3-slot linear DMA-BUF ring without blocking on the GPU
    /// and passes the completed previous frame (plus slot wait barriers) to `f`.
    ///
    /// # Errors
    /// There is no GPU, DMA-BUF export is unavailable, or `f` returned an error.
    #[cfg(unix)]
    pub fn dmabuf_picture(
        &mut self,
        scaled: bool,
        follows: bool,
        f: impl FnMut(crate::DmabufEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        self.machine.dmabuf_picture(scaled, follows, f)
    }

    /// **One frame later, without waiting:** puts the picture into `rgba` that the GPU made when this was last called, and starts the
    /// picture of the frame that ended last, as [`Console::picture`] would make it now. The GPU had a whole frame for it, so the console
    /// hardly ever waits. It is the same picture as [`Console::picture`] gave then, and changes nothing else. The first call, and a call
    /// after the VI showed nothing, give a black one. **After [`Console::load_state`], it is the state's picture,** as it was when the state
    /// was saved.
    ///
    /// # Errors
    /// As [`Console::run_frame`].
    pub fn previous_picture(&mut self, rgba: &mut Vec<u8>) -> Result<Picture, String> {
        let picture = self.machine.previous_picture(rgba, false)?;
        Ok(picture.unwrap_or_else(|| black(self.machine.bus.region(), rgba)))
    }

    /// The last frame's sound, left and right in turn, with [`SOUND_RATE`](crate::SOUND_RATE) samples a second for each side.
    /// A frame has no fixed number of them.
    #[must_use]
    pub fn sound(&self) -> &[i16] {
        self.machine.sound()
    }

    /// How many frames there are in a second now, as a fraction. The game can change it.
    #[must_use]
    pub fn frame_rate(&self) -> (u64, u64) {
        self.machine.frame_rate()
    }

    /// Which console it is.
    #[must_use]
    pub fn region(&self) -> Region {
        self.machine.bus.region()
    }

    /// The security chip, and who chose it. **When nobody did, no candidate started the game,** and the player should be told.
    #[must_use]
    pub fn cic(&self) -> (Cic, ChosenBy) {
        self.cic
    }

    /// Whether the game began with our own start, which does what its boot code would leave, and not with its own boot code (the
    /// setting `own_start`, and `docs/hw/controllers-and-pif.md`).
    #[must_use]
    pub const fn own_start(&self) -> bool {
        self.own_start
    }

    /// Presses the reset button, or lets it go. The game is warned first, and it starts again after the button was let go.
    pub fn press_reset(&mut self, pressed: bool) {
        self.machine.press_reset(pressed);
    }

    /// Plugs a controller into a port (0 to 3), or takes it out. Its pak stays with the port.
    pub fn plug(&mut self, port: usize, plugged: bool) {
        self.machine.plug(port, plugged);
    }

    /// Whether the controller in this port rumbles now.
    #[must_use]
    pub fn rumbles(&self, port: usize) -> bool {
        self.machine.rumbles(port)
    }

    /// Changes one of [`SETTINGS`], by its place in the list, while the game runs. It says whether it did: those that
    /// need a restart only count in [`Options`], and a value that the setting does not have does nothing. A Controller Pak that is taken out
    /// keeps its data, and [`Console::pak`] still gives it.
    pub fn set(&mut self, setting: usize, value: usize) -> bool {
        let Some(of) = SETTINGS.get(setting) else { return false };
        if of.restart || value >= of.values.len() {
            return false;
        }
        match setting {
            PAK => {
                self.pak_on = value == 1;
                (0..4).all(|port| self.set_pak(port).is_ok())
            }
            CPU_HLE => self.set_cpu_hle(value == 1).is_ok(),
            RSP_HLE => {
                self.set_rsp_hle(value == 1);
                true
            }
            RDP_HLE => self.set_rdp_hle(value == 1).is_ok(),
            _ => false,
        }
    }

    /// Sets the pak plugged into a single controller port (`0..4`):
    /// `0` = None, `1` = Controller Pak (preserving the player's saved pak bytes), `2` = Rumble Pak.
    ///
    /// Returns `true` when the port and kind are valid and the pak was applied.
    pub fn set_port_pak(&mut self, port: usize, kind: usize) -> bool {
        if port >= 4 || kind > 2 {
            return false;
        }
        let has_memory = self.machine.bus.rcp.pif_pak(port).is_some();
        if kind == 1 && has_memory {
            return true;
        }
        let pak = match kind {
            1 => Pak::Memory(self.paks[port].clone().unwrap_or_default()),
            2 => Pak::Rumble,
            _ => Pak::None,
        };
        match self.machine.insert(port, pak) {
            Ok(Some(data)) => {
                self.paks[port] = Some(data);
                true
            }
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Sets the optional VI display filter override (`0` = Authentic, `1` = Deblur, `2` = Unfiltered).
    ///
    /// Changes only what is sent to the RDP's VI display pass; memory, states, sound, and gameplay
    /// stay identical.
    pub fn set_vi_filter(&mut self, mode: u8) {
        self.machine.set_vi_filter(mode);
    }

    /// Sets the optional counter-factor timing override (`2` = stock hardware, `1` = faster CPU per
    /// VI frame, `3`/`4` = slower). Not stored in savestates.
    pub fn set_count_per_op(&mut self, factor: u32) {
        self.machine.set_count_per_op(factor);
        self.machine.processor.count_per_op = factor.max(1);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(fastmem) = self.machine.processor.fastmem.as_mut() {
            fastmem.set_count_per_op(factor);
        }
    }

    /// Output `(width, height)` for an `"N64R"` GPU command packet when backed by `PacketRdp`.
    #[must_use]
    pub fn gpu_packet_size(&self) -> Option<(u32, u32)> {
        self.machine.gpu_packet_size()
    }

    /// Writes this frame's `"N64R"` GPU command packet into `out`, returning `(width, height)`.
    pub fn write_gpu_packet(&mut self, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        self.machine.write_gpu_packet(out)
    }

    /// Enables or disables FXAA in GPU command-packet presentation when backed by `PacketRdp`.
    pub fn set_packet_fxaa(&mut self, on: bool) {
        self.machine.set_packet_fxaa(on);
    }

    /// Delivers an asynchronous GPU feedback payload (such as `"N64F"` 1x framebuffer writeback
    /// into RDRAM for CPU-readback effects like Mario Kart 64's jumbotron).
    pub fn apply_gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        self.machine.apply_gpu_feedback(format, data);
    }

    /// **For developers:** enables recording of all 64-bit RDP commands submitted to the RDP.
    pub fn enable_rdp_tap(&mut self) {
        if self.machine.bus.rcp.memory.rdp_tap.is_none() {
            self.machine.bus.rcp.memory.rdp_tap = Some((Vec::new(), Vec::new()));
        }
    }

    /// **For developers:** drains all 64-bit RDP command words captured since the last call.
    pub fn take_rdp_tap(&mut self) -> Vec<u64> {
        if let Some((words, lens)) = self.machine.bus.rcp.memory.rdp_tap.as_mut() {
            lens.clear();
            std::mem::take(words)
        } else {
            Vec::new()
        }
    }

    /// **For developers:** returns the current 14 VI registers used for picture scanout.
    #[must_use]
    pub fn vi_registers(&self) -> [u32; 14] {
        self.machine.bus.rcp.devices.vi.for_picture().0
    }

    /// **For developers:** enables the portable direct-RDRAM fast HLE interpreter (`fast_hle.rs`)
    /// even on hosts that have a native dynarec, for headless parity sweeps.
    pub fn use_fast_hle_cpu(&mut self) {
        self.machine.bus.catch_up();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.machine.processor.fastmem = None;
        }
        self.machine.bus.rcp.memory.hle = true;
        self.machine.bus.quantum = 4096;
        self.machine.bus.rcp.look_at(crate::time::Event::Line);
        self.machine.bus.look_at_rsp();
        self.machine.processor.fast_hle = true;
    }

    /// **For developers:** enables the portable direct-RDRAM fast HLE interpreter in lockstep
    /// verification mode against the exact LLE `Vr4300` interpreter.
    pub fn use_fast_hle_lockstep(&mut self) {
        self.use_fast_hle_cpu();
        self.machine.processor.fast_hle_lockstep = true;
        self.machine.processor.fast_hle_lockstep_error = None;
    }

    /// **For developers:** first `fast_hle` lockstep divergence observed, if any.
    #[must_use]
    pub fn fast_hle_lockstep_error(&self) -> Option<&str> {
        self.machine.processor.fast_hle_lockstep_error.as_deref()
    }

    /// **The app's Rumble setting:** on, every controller without a Controller Pak has a Rumble Pak; off, it has nothing. It is on
    /// until the app says otherwise. The app turns the setting `pak` off when Rumble is turned on, and the other way round.
    pub fn set_rumble(&mut self, on: bool) {
        self.rumble_on = on;
        for port in 0..4 {
            let _ = self.set_pak(port);
        }
    }

    /// Puts into a port what the settings say: the player's Controller Pak for that port when `pak` is on, else a Rumble Pak when
    /// Rumble is on, else nothing. Its own again changes nothing.
    fn set_pak(&mut self, port: usize) -> Result<(), String> {
        let has = self.machine.bus.rcp.pif_pak(port);
        if self.pak_on && has.is_some() {
            return Ok(());
        }
        let pak = if self.pak_on {
            Pak::Memory(self.paks[port].clone().unwrap_or_default())
        } else if self.rumble_on {
            Pak::Rumble
        } else {
            Pak::None
        };
        if let Some(data) = self.machine.insert(port, pak)? {
            self.paks[port] = Some(data);
        }
        Ok(())
    }

    /// What has to be kept for the game when the console is off: the cartridge's save, its clock, and the security chip that
    /// was found out.
    #[must_use]
    pub fn battery(&self) -> Vec<u8> {
        self.save(self.machine.batteries())
    }

    fn save(&self, batteries: Batteries) -> Vec<u8> {
        let Batteries { cartridge, joybus, .. } = batteries;
        Save { cartridge, joybus, cic: self.kept_cic.clone() }.write()
    }

    /// A number that changes when [`Console::battery`] has changed, but for the clock's time. Loading a state changes it too.
    #[must_use]
    pub fn battery_changes(&self) -> u64 {
        self.machine.battery_changes()
    }

    /// The data of a port's Controller Pak, if it ever had one. **It is the player's and not the game's,** so it is
    /// kept apart from [`Console::battery`].
    #[must_use]
    pub fn pak(&self, port: usize) -> Option<&[u8]> {
        self.machine.bus.rcp.pif_pak(port).or(self.paks.get(port)?.as_deref())
    }

    /// A number that changes while [`Console::pak`] is changed by a game or a state. The front end looks again after [`Console::set`] too.
    #[must_use]
    pub fn pak_changes(&self, port: usize) -> u64 {
        self.machine.bus.rcp.pif_pak_changes(port)
    }

    /// Its whole state. The same console, game and settings can go on from it, on any machine and GPU.
    ///
    /// # Errors
    /// Why the console cannot go on.
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        self.machine.save_state()
    }

    /// Goes on from a state. **What batteries keep is a part of it,** as games also work with that memory. So it can change,
    /// and [`Loaded`] has what there was before.
    ///
    /// # Errors
    /// Why it cannot be used. Then nothing changed, unless the GPU failed: then the console does not run any more, and
    /// what batteries keep is that of the state.
    pub fn load_state(&mut self, state: &[u8]) -> Result<Loaded, String> {
        let before = self.machine.batteries();
        self.machine.load_state(state)?;
        let now = self.machine.batteries();
        let same = (&before.cartridge, &before.joybus) == (&now.cartridge, &now.joybus);
        let mut loaded = Loaded::default();
        for (port, (old, new)) in before.paks.iter().zip(&now.paks).enumerate() {
            if old != new {
                loaded.paks_before[port].clone_from(old);
            }
        }
        // A clock has moved on, so it is always another one with a clock
        loaded.battery_before = (!same).then(|| self.save(before));
        Ok(loaded)
    }

    /// The main memory, for tools.
    pub fn memory(&mut self) -> &[u8] {
        self.machine.memory()
    }

    /// Mutable access to main RDRAM (for cheat engines and memory tools).
    pub fn memory_mut(&mut self) -> &mut [u8] {
        self.machine.memory_mut()
    }

    /// How often the processor had to stop, and for what. It is for work on speed, and starts at 0 with the console.
    #[must_use]
    pub fn stops(&self) -> &[Stops] {
        self.machine.stops()
    }

    /// How often the cartridge and the PIF were used in ways whose meaning is not clear, and what the RCP did.
    #[must_use]
    pub fn counters(&self) -> Vec<Counter> {
        self.machine.counters()
    }

    /// **For developers:** notes each exception that the processor takes from now on (up to a thousand), or stops that and gives what was noted. It runs one
    /// instruction at a time then, which is slower and changes nothing else.
    pub fn watch_exceptions(&mut self, on: bool) -> Option<Vec<crate::Exception>> {
        std::mem::replace(&mut self.machine.processor.watch, on.then(Vec::new))
    }

    /// **For developers, and only for test programs:** IS-Viewer 64 in the cartridge's space from now on, or not. It is in no state.
    pub fn isviewer(&mut self, on: bool) {
        self.machine.bus.rcp.isviewer = on.then(crate::rcp::IsViewer::default);
    }

    /// **For developers:** the text that a program gave to IS-Viewer since this was last asked. It is what the program wrote, and nothing
    /// else.
    pub fn isviewer_text(&mut self) -> Vec<u8> {
        self.machine
            .bus
            .rcp
            .isviewer
            .as_mut()
            .map(|viewer| std::mem::take(&mut viewer.text))
            .unwrap_or_default()
    }

    /// **For developers:** each change of the processor's Status while exceptions were watched, up to a thousand: the cycle, the address of the
    /// instruction that changed it (or that was interrupted) and the new value. It gives them and forgets them.
    pub fn status_changes(&mut self) -> Vec<(u64, u64, u64)> {
        std::mem::take(&mut self.machine.processor.statuses)
    }

    /// The RSP's program runs with its recompiler (`n64-rsp-jit`) from now on, between the
    /// steps that use the rest of the console, which its interpreter still runs. Nothing may differ but the speed. With `lockstep`, each
    /// block of compiled code is compared with the interpreter, which is much slower; the first difference stops the recompiler and is in
    /// [`Console::rsp_recompiler_report`]. [`Console::new`] calls it without `lockstep` unless [`Options::rsp_recompiler`] is off.
    ///
    /// # Errors
    /// The recompiler cannot run on this host.
    pub fn use_rsp_recompiler(&mut self, lockstep: bool) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = lockstep;
            Err("RSP recompiler is not available on wasm32".into())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let check = if lockstep { n64_jit::Check::Lockstep } else { n64_jit::Check::Off };
            let jit = n64_rsp_jit::RspJit::new(n64_rsp_jit::Options { check, verify: lockstep })
                .map_err(|why| why.to_string())?;
            self.machine.bus.rsp.set_recompiler(Some(Box::new(jit)));
            // Its list of hot code, from `use_hot_code`, is compiled now, before the next frame.
            if let Some(list) = self.hot.iter().find(|list| list.front_end == *b"RSP ") {
                self.machine.bus.rsp.prepare_recompiler(&list.to_bytes())?;
            }
            Ok(())
        }
    }

    /// **For developers:** what the RSP's recompiler did, and what the RSP's program accessed, as lines that start with `rsp_jit` and
    /// `rsp_accesses`, if it is used.
    #[must_use]
    pub fn rsp_recompiler_report(&self) -> Option<String> {
        self.machine.bus.rsp.recompiler_report()
    }

    /// Enables fast HLE CPU mode: direct-RDRAM dynarec on native hosts (or the portable direct-RDRAM
    /// fast HLE interpreter on `wasm32`) and coarse RCP synchronization (`quantum = 4096`), trading
    /// away cycle-exact cache timing for much lower CPU use.
    ///
    /// # Errors
    /// The fast HLE dynarec cannot run on this host.
    pub fn use_cpu_hle(&mut self) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            self.machine.bus.rcp.memory.hle = true;
            self.machine.bus.quantum = 4096;
            self.machine.bus.rcp.look_at(crate::time::Event::Line);
            self.machine.bus.look_at_rsp();
            self.machine.processor.fast_hle = true;
            Ok(())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.machine.processor.fastmem.is_some() {
                return Ok(());
            }
            let mut fastmem = n64_vr4300_jit::FastmemJit::new().map_err(|why| why.to_string())?;
            fastmem.set_count_per_op(self.machine.processor.count_per_op);
            self.machine.bus.rcp.memory.hle = true;
            self.machine.bus.quantum = 4096;
            self.machine.bus.rcp.look_at(crate::time::Event::Line);
            self.machine.bus.look_at_rsp();
            self.machine.processor.fastmem = Some(fastmem);
            Ok(())
        }
    }

    /// Enables fast HLE CPU mode in block-by-block lockstep verification against the LLE VR4300 interpreter.
    ///
    /// # Errors
    /// The fast HLE dynarec cannot run on this host.
    pub fn use_cpu_hle_lockstep(&mut self) -> Result<(), String> {
        #[cfg(target_arch = "wasm32")]
        {
            Err("CPU HLE lockstep is not available on wasm32".into())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let fastmem =
                n64_vr4300_jit::FastmemJit::new_lockstep().map_err(|why| why.to_string())?;
            self.machine.bus.rcp.memory.hle = true;
            self.machine.bus.quantum = 4096;
            self.machine.bus.rcp.look_at(crate::time::Event::Line);
            self.machine.bus.look_at_rsp();
            self.machine.processor.fastmem = Some(fastmem);
            Ok(())
        }
    }

    /// **For developers:** first CPU HLE lockstep divergence observed, if any.
    #[must_use]
    pub fn cpu_hle_lockstep_error(&self) -> Option<&str> {
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.machine.processor.fastmem.as_ref()?.lockstep_error()
        }
    }

    /// Toggles fast HLE CPU mode live at runtime.
    ///
    /// # Errors
    /// The fast HLE dynarec cannot run on this host.
    pub fn set_cpu_hle(&mut self, on: bool) -> Result<(), String> {
        if on {
            self.use_cpu_hle()
        } else {
            self.machine.bus.catch_up();
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.machine.processor.fastmem = None;
            }
            self.machine.processor.fast_hle = false;
            self.machine.bus.rcp.memory.hle = false;
            self.machine.bus.quantum = 0;
            self.machine.bus.rcp.look_at(crate::time::Event::Line);
            self.machine.bus.look_at_rsp();
            Ok(())
        }
    }

    /// Toggles fast HLE RSP mode live at runtime (standard audio/graphics microcodes run natively feeding `RealRdp`,
    /// with automatic per-task fallback to LLE RSP for unrecognized microcodes).
    pub fn set_rsp_hle(&mut self, on: bool) {
        if on {
            if self.machine.bus.rsp.hle.is_none() {
                self.machine.bus.rsp.hle = Some(Box::new(n64_rsp_hle::RspHle::new()));
            }
        } else {
            self.machine.bus.catch_up();
            let cycle = self.machine.bus.rcp.cycle();
            crate::parts::Rsp::drain_hle(
                &mut self.machine.bus.rsp,
                cycle,
                &mut self.machine.bus.rcp,
            );
            self.machine.bus.look_at_rsp();
            self.machine.bus.rsp.hle = None;
        }
    }

    /// **For developers:** counters and observed microcodes for RSP HLE, if enabled.
    #[must_use]
    pub fn rsp_hle_report(&self) -> Option<String> {
        Some(self.machine.bus.rsp.hle.as_ref()?.report())
    }

    /// **For developers:** enables per-task zero-drift RSP HLE vs LLE comparison while running
    /// the console in LLE RSP mode. Off by default and never enabled in published builds.
    pub fn use_rsp_hle_compare(&mut self) {
        self.set_rsp_hle(false);
        self.machine.bus.rsp.compare = Some(Box::default());
        self.machine.bus.rcp.memory.rdp_tap = Some((Vec::new(), Vec::new()));
    }

    /// **For developers:** as [`Self::use_rsp_hle_compare`], and graphics tasks get the display lists of a probe file in place of the game's
    /// (`n64_rsp_hle::probe`).
    ///
    /// # Errors
    /// When the file is not in the probe format.
    pub fn use_gfx_probe(&mut self, text: &str) -> Result<(), String> {
        let probe = n64_rsp_hle::probe::GfxProbe::parse(text)?;
        self.use_rsp_hle_compare();
        if let Some(cmp) = self.machine.bus.rsp.compare.as_mut() {
            cmp.probe = Some(probe);
        }
        Ok(())
    }

    /// **For developers:** finalizes any in-flight compared tasks and returns the RSP HLE vs LLE
    /// comparison report, if [`Self::use_rsp_hle_compare`] was enabled.
    pub fn rsp_hle_compare_report(&mut self) -> Option<String> {
        self.machine.bus.catch_up();
        let halted = (self.machine.bus.rsp.rsp.status() & 1) != 0;
        let cmp = self.machine.bus.rsp.compare.as_mut()?;
        cmp.finish_all(halted, &mut self.machine.bus.rcp);
        let mut out = cmp.hle.report();
        if let Some(probe) = &cmp.probe {
            out.push_str(&probe.report());
        }
        out.push_str(&cmp.stats.report());
        Some(out)
    }

    /// **For developers:** counters for the VR4300 fast HLE dynarec, if enabled.
    #[must_use]
    pub fn cpu_recompiler_report(&self) -> Option<String> {
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let fm = self.machine.processor.fastmem.as_ref()?;
            let c = fm.counts();
            let mut out = format!(
                "cpu_hle runs {} entries {} compiled_insns {} passed_insns {} interp_steps {} blocks_compiled {} page_invals {} limit_hits {} mem_slow {} tlb_changes {} compile_ms {:.1} code_bytes {}\n",
                c.runs,
                c.entries,
                c.compiled_instructions,
                c.passed_instructions,
                c.interp_steps,
                c.blocks_compiled,
                c.page_invalidations,
                c.limit_hits,
                c.mem_slow_calls,
                c.tlb_changes,
                c.compile_nanos as f64 / 1e6,
                c.code_bytes,
            );
            if fm.lockstep_checked_blocks() > 0 || fm.lockstep_error().is_some() {
                out.push_str(&format!(
                    "cpu_hle_lockstep checked {} error {}\n",
                    fm.lockstep_checked_blocks(),
                    fm.lockstep_error().unwrap_or("none"),
                ));
            }
            Some(out)
        }
    }

    /// **For developers:** counts how often the RSP would stop the processor with each of its bounds, from now on. It makes the console slower,
    /// and changes nothing else.
    pub fn count_rsp(&mut self, on: bool) {
        self.machine.bus.rsp_counts = on.then(RspCounts::default);
    }

    /// **For developers:** the processor stops at each of the RSP's steps and DMA rows, and not only where it could signal. Nothing may differ but
    /// the speed. It is so that both can be compared.
    pub fn stop_for_each_rsp_step(&mut self, on: bool) {
        self.machine.bus.exact_rsp = on;
        self.machine.bus.look_at_rsp();
    }

    /// **For developers, and inexact:** the RSP stops the processor no earlier than `cycles` RCP cycles after the last stop or access,
    /// whatever its signals say, so that both run in pieces at least that long. Games run otherwise then. 0, the default, is off. It is for
    /// measuring how much longer pieces could give.
    pub fn set_quantum(&mut self, cycles: u64) {
        self.machine.bus.quantum = cycles;
        self.machine.bus.look_at_rsp();
    }

    /// **For developers:** starts a trace of the RSP's calls, the processor's accesses and the events (as hashes), with lines kept for
    /// the RCP's cycles in `window`.
    pub fn trace(&mut self, window: (u64, u64)) {
        self.machine.bus.rcp.trace =
            Some(Box::new(crate::rcp::Trace { window, ..Default::default() }));
    }

    /// The trace so far, and its lines, which are taken.
    pub fn take_trace(&mut self) -> Option<(u64, u64, Vec<String>)> {
        let trace = self.machine.bus.rcp.trace.as_mut()?;
        Some((trace.hash, trace.count, std::mem::take(&mut trace.lines)))
    }

    /// **For developers:** whether the RSP may lead the processor up to its next call of the bus (the default), and how often it led and had
    /// to be undone. Nothing may differ but the speed.
    pub fn lead_rsp(&mut self, on: bool) {
        self.machine.bus.leads = on;
        self.machine.bus.behind(crate::calls::Cause::Developer);
    }

    /// **For developers:** how often the RSP led, and how often that was undone.
    #[must_use]
    pub fn lead_counts(&self) -> [u64; 2] {
        self.machine.bus.lead_counts
    }

    /// **For developers:** counts from now on how long the scheduler's calls into each part run, or stops counting
    /// (`docs/hw/scheduler.md`). It changes nothing that comes out. Turned on again, it starts from nothing.
    pub fn count_calls(&mut self, on: bool) {
        self.machine.bus.rcp.calls = on.then(Box::default);
    }

    /// **Why the calls of the processor and the RSP ended,** while the counters are on (`docs/hw/scheduler.md`).
    #[must_use]
    pub fn calls_ended(&self) -> Option<Vec<crate::CallsEnded>> {
        self.machine.bus.rcp.calls.as_ref().map(|calls| calls.why())
    }

    /// What was counted, for each part, while it is on.
    #[must_use]
    pub fn calls(&self) -> Option<Vec<crate::PartCalls>> {
        self.machine.bus.rcp.calls.as_ref().map(|calls| calls.parts())
    }

    /// **For developers:** whether the processor's loops that wait are passed (the default), or each of their steps is run. Nothing may differ
    /// but the speed. It is so that both can be compared.
    pub fn pass_waits(&mut self, passes: bool) {
        self.machine.processor.processor.pass_waits(passes);
        self.machine.bus.parks = passes;
    }

    /// **For developers:** how much the processor waited in loops, and how much of that was passed, since the console was made.
    #[must_use]
    pub fn wait_counts(&self) -> crate::WaitCounts {
        self.machine.processor.processor.wait_counts()
    }

    /// Sets the scale of the upscaled picture, an extra: 1 (none), 2 or 4. **It changes nothing exact:** memory, states, sound and
    /// [`Console::picture`] are the same at every scale. Only [`Console::picture_scaled`] shows it.
    ///
    /// # Errors
    /// Another scale, or the RDP cannot make it.
    pub fn set_render_scale(&mut self, scale: u32) -> Result<(), String> {
        crate::parts::Rdp::set_render_scale(&mut self.machine.bus.rcp.memory.rdp, scale)
    }

    /// Whether the scaled pictures ([`Console::picture_scaled`] and the others at the render scale, which can be 1 then) are drawn with the
    /// GPU's triangle hardware, by `n64-rdp-raster`. **It changes nothing exact:** the RDP still does each command for memory, states and
    /// [`Console::picture`]. The first pictures after it is turned on, or after a state is loaded, can lack what the game drew before.
    ///
    /// # Errors
    /// The GPU cannot do it. The scaled pictures stay the RDP's own, and the console goes on.
    pub fn set_rdp_hle(&mut self, on: bool) -> Result<(), String> {
        let memory = &mut self.machine.bus.rcp.memory;
        // Commands from before belong to the way that was on until now
        memory.hand_over();
        crate::parts::Rdp::set_raster(&mut memory.rdp, on)
    }

    /// Why [`Console::set_rdp_hle`] was turned off by an error since the last call. The console goes on with the RDP's own pictures.
    pub fn rdp_hle_stopped(&mut self) -> Option<String> {
        crate::parts::Rdp::raster_stopped(&mut self.machine.bus.rcp.memory.rdp)
    }

    /// The last frame's picture at the scale of [`Console::set_render_scale`]: not exact, and with that many times as many dots across
    /// and down. A blank picture is as in [`Console::picture`], at the exact size.
    ///
    /// # Errors
    /// As [`Console::picture`].
    pub fn picture_scaled(&mut self, rgba: &mut Vec<u8>) -> Result<Picture, String> {
        let picture = self.machine.picture_at(rgba, true)?;
        Ok(picture.unwrap_or_else(|| black(self.machine.bus.region(), rgba)))
    }

    /// The shaders that the RDP used, as bytes for the front end to keep for this game. [`Console::compile_ahead`] takes them in a later run.
    #[must_use]
    pub fn shader_list(&self) -> Vec<u8> {
        crate::parts::Rdp::shader_list(&self.machine.bus.rcp.memory.rdp)
    }

    /// Compiles the shaders of a list that [`Console::shader_list`] gave, on threads of their own, so that the game does not wait for
    /// them later. **It changes no result,** only how long the first use of a shader takes. Bytes that are no such list are ignored.
    pub fn compile_ahead(&mut self, list: &[u8]) {
        crate::parts::Rdp::compile_ahead(&mut self.machine.bus.rcp.memory.rdp, list);
    }

    /// **For developers:** measures the GPU's time in each of the RDP's passes, or stops. It changes no result.
    pub fn time_rdp_passes(&mut self, on: bool) {
        crate::parts::Rdp::time_passes(&mut self.machine.bus.rcp.memory.rdp, on);
    }

    /// **For developers:** what was measured: each pass's name, milliseconds and how often.
    #[must_use]
    pub fn rdp_pass_times(&self) -> Vec<(String, f64, u64)> {
        crate::parts::Rdp::pass_times(&self.machine.bus.rcp.memory.rdp)
    }

    /// **For developers:** why the RDP waited for the GPU since the console was made: by name, how often, and the host's nanoseconds
    /// while [`Console::time_rdp_waits`] is on. It is in no state.
    #[must_use]
    pub fn rdp_waits(&self) -> Vec<(&'static str, u64, u64)> {
        crate::parts::Rdp::waits(&self.machine.bus.rcp.memory.rdp)
    }

    /// **For developers:** the host's time in each part of the RDP's work on the core's thread, while [`Console::time_rdp_waits`] is on:
    /// name, calls and nanoseconds, each without the parts inside of it.
    #[must_use]
    pub fn rdp_host_times(&self) -> Vec<(&'static str, u64, u64)> {
        crate::parts::Rdp::host_times(&self.machine.bus.rcp.memory.rdp)
    }

    /// **For developers:** measures the host's time in each of the RDP's waits for the GPU, and in its work, or stops. It changes no result.
    pub fn time_rdp_waits(&mut self, on: bool) {
        crate::parts::Rdp::time_waits(&mut self.machine.bus.rcp.memory.rdp, on);
    }

    /// **The code that was hot in this game, as bytes for the front end to keep for it** (one file per game), and to give to
    /// [`Console::use_hot_code`] at the next start, so that the recompilers compile it before the first frame (a load of
    /// some seconds is fine, and nothing should be compiled during play). It has a list for each recompiler
    /// (`n64_jit::HotList::join`). The RSP's recompiler, when it is on, gives its own list of this run; the other lists are given back as
    /// they were given.
    #[must_use]
    pub fn hot_code(&self) -> Vec<u8> {
        #[cfg(target_arch = "wasm32")]
        {
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut lists = self.hot.clone();
            // The RSP's recompiler, if it is on, has its own list of this run.
            if let Some(list) = self
                .machine
                .bus
                .rsp
                .recompiler_hot_code()
                .and_then(|bytes| n64_jit::HotList::from_bytes(&bytes))
            {
                lists.retain(|other| other.front_end != list.front_end);
                lists.push(list);
            }
            n64_jit::HotList::join(&lists)
        }
    }

    /// **Takes the bytes that [`Console::hot_code`] gave in an earlier run,** before the first frame: each recompiler that is on compiles its
    /// list then. It changes no result, only how soon code runs compiled. Lists of recompilers that are off, or of front ends that this build
    /// does not know, are kept and given back. `false`: the bytes are no such lists, and nothing was taken.
    pub fn use_hot_code(&mut self, bytes: &[u8]) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = bytes;
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            match n64_jit::HotList::split(bytes) {
                Some(lists) => {
                    self.hot = lists;
                    // The RSP's recompiler, if it is on already, compiles its list now.
                    if let Some(list) = self.hot.iter().find(|list| list.front_end == *b"RSP ") {
                        let _ = self.machine.bus.rsp.prepare_recompiler(&list.to_bytes());
                    }
                    true
                }
                None => false,
            }
        }
    }

    /// **For developers:** how the core used the RDP since the console was made.
    #[must_use]
    pub fn rdp_counts(&self) -> crate::RdpCounts {
        self.machine.bus.rcp.memory.counts
    }

    /// **For developers:** estimates how many of the RSP's cycles are in loops that wait, from now on. The processor stops at each of the
    /// RSP's steps then, which is slower and changes nothing else.
    pub fn count_rsp_spins(&mut self, on: bool) {
        self.machine.bus.rsp_spins = on.then(Box::default);
        self.stop_for_each_rsp_step(on);
    }

    /// What was estimated, while it is on: the cycles looked at, those in loops, and those of them while the RSP's DMA ran.
    #[must_use]
    pub fn rsp_spins(&self) -> Option<(u64, u64, u64)> {
        self.machine
            .bus
            .rsp_spins
            .as_ref()
            .map(|spins| (spins.cycles, spins.spinning, spins.with_dma))
    }

    /// What was counted, while it is on.
    #[must_use]
    pub fn rsp_counts(&self) -> Option<RspCounts> {
        self.machine.bus.rsp_counts
    }

    /// **For developers:** notes the processor's accesses from now on, or stops that and gives what was noted. It never has values.
    pub fn probe(&mut self, probe: Option<Probe>) -> Option<Probe> {
        std::mem::replace(&mut self.machine.bus.probe, probe.map(Box::new)).map(|probe| *probe)
    }

    /// **For developers:** what was noted so far, if anything is.
    #[must_use]
    pub fn probed(&self) -> Option<&Probe> {
        self.machine.bus.probe.as_deref()
    }

    /// **For developers:** what the model has of each RDRAM chip now. It has no values of their registers.
    #[must_use]
    pub fn rdram_chips(&self) -> Vec<crate::ChipState> {
        self.machine.bus.rcp.devices.bank.chips.states()
    }

    /// The processor's cycle now. It is the time since the console was turned on.
    #[must_use]
    pub fn cycle(&self) -> u64 {
        self.machine.bus.rcp.devices.now / crate::time::PROCESSOR
    }

    /// **For developers:** the virtual address of the processor's next instruction, to see where a game waits. An address, and no value.
    #[must_use]
    pub fn processor_place(&self) -> u64 {
        self.machine.processor.processor.pc()
    }

    /// The game ended its boot, so it runs.
    #[must_use]
    pub fn boot_ended(&self) -> bool {
        self.machine.bus.rcp.pif.boot_ended()
    }
}

/// **For developers and compare labs:** a native console backed by [`crate::packet_rdp::PacketRdp`]
/// and the portable `fast_hle` CPU interpreter, mirroring the exact `wasm32` execution path
/// (RDRAM is never populated by desktop `n64-rdp`, only by CPU/RSP/DMA and optional `"N64F"` GPU
/// framebuffer writebacks).
#[cfg(not(target_arch = "wasm32"))]
pub struct PacketConsole {
    machine: Box<Machine<joined::Real<crate::packet_rdp::PacketRdp>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PacketConsole {
    /// Starts a `PacketRdp` console using the portable `fast_hle` CPU + `n64-rsp-hle` stack.
    ///
    /// # Errors
    /// Returns [`StartError`] if the ROM cannot be parsed or booted.
    pub fn new(game: &[u8], options: &Options) -> Result<Self, StartError> {
        let joined::Start { set, .. } =
            joined::start_with::<crate::packet_rdp::PacketRdp>(game, options)?;
        let mut machine = Box::new(Machine::new(set));
        machine.bus.guesses = options.guesses;
        machine.bus.rcp.memory.ninth_bits = options.guesses.ninth_bits;
        machine.bus.rcp.memory.hle = true;
        machine.bus.quantum = 4096;
        machine.bus.rcp.look_at(crate::time::Event::Line);
        machine.bus.look_at_rsp();
        machine.processor.fast_hle = true;
        machine.bus.rsp.hle = Some(Box::new(n64_rsp_hle::RspHle::new()));
        machine.plug(0, true);
        Ok(Self { machine })
    }

    /// Runs one video frame with controller inputs `pads`.
    ///
    /// # Errors
    /// Returns an error if the console stops.
    pub fn run_frame(&mut self, pads: [Pad; 4], mute: bool) -> Result<(), String> {
        self.machine.run_frame(pads, mute)
    }

    /// Captures a raw savestate blob compatible with both desktop `Console` and `PacketConsole`.
    ///
    /// # Errors
    /// Returns an error if the savestate cannot be captured.
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        self.machine.save_state()
    }

    /// Loads a raw savestate blob produced by `Console::save_state` or `PacketConsole::save_state`.
    ///
    /// # Errors
    /// Returns an error if the savestate cannot be loaded.
    pub fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.machine.load_state(state)
    }

    /// Sets render scale (`1 | 2 | 4 | 8`) on `PacketRdp`.
    ///
    /// # Errors
    /// Returns an error for unsupported scales.
    pub fn set_render_scale(&mut self, scale: u32) -> Result<(), String> {
        crate::parts::Rdp::set_render_scale(&mut self.machine.bus.rcp.memory.rdp, scale)
    }

    /// Serializes this frame's `"N64R"` GPU command packet into `out`.
    pub fn write_gpu_packet(&mut self, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        self.machine.write_gpu_packet(out)
    }

    /// Delivers an asynchronous GPU feedback payload (`"N64F"` 1x framebuffer writeback) into RDRAM.
    pub fn apply_gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        self.machine.apply_gpu_feedback(format, data);
    }

    /// Mutable access to main RDRAM (for lab tools).
    pub fn memory_mut(&mut self) -> &mut [u8] {
        self.machine.memory_mut()
    }

    /// Read-only access to main RDRAM (for lab tools).
    pub fn memory(&mut self) -> &[u8] {
        self.machine.memory()
    }

    /// **For developers:** enables recording of all 64-bit RDP commands submitted to `PacketRdp`.
    pub fn enable_rdp_tap(&mut self) {
        if self.machine.bus.rcp.memory.rdp_tap.is_none() {
            self.machine.bus.rcp.memory.rdp_tap = Some((Vec::new(), Vec::new()));
        }
    }

    /// **For developers:** drains all 64-bit RDP command words captured since the last call.
    pub fn take_rdp_tap(&mut self) -> Vec<u64> {
        if let Some((words, lens)) = self.machine.bus.rcp.memory.rdp_tap.as_mut() {
            lens.clear();
            std::mem::take(words)
        } else {
            Vec::new()
        }
    }

    /// Returns the current 14 VI registers.
    #[must_use]
    pub fn vi_registers(&self) -> [u32; 14] {
        self.machine.bus.rcp.devices.vi.for_picture().0
    }

    /// Returns the processor's next instruction PC.
    #[must_use]
    pub fn processor_place(&self) -> u64 {
        self.machine.processor.processor.pc()
    }

    /// Returns hardware counters (RDP commands, full syncs, RSP tasks, sound buffers, etc.).
    #[must_use]
    pub fn counters(&self) -> Vec<Counter> {
        self.machine.counters()
    }

    /// Returns the RSP HLE summary report, if RSP HLE is active.
    #[must_use]
    pub fn rsp_hle_report(&self) -> Option<String> {
        self.machine.bus.rsp.hle.as_ref().map(|h| h.report())
    }

    /// Switches CPU execution to the native fast HLE dynarec (`FastmemJit`) instead of `fast_hle`.
    ///
    /// # Errors
    /// Returns an error if the dynarec cannot be initialized on this host.
    pub fn use_fastmem_jit(&mut self) -> Result<(), String> {
        self.machine.bus.catch_up();
        self.machine.processor.fast_hle = false;
        if self.machine.processor.fastmem.is_none() {
            let fastmem = n64_vr4300_jit::FastmemJit::new().map_err(|why| why.to_string())?;
            self.machine.processor.fastmem = Some(fastmem);
        }
        self.machine.bus.rcp.memory.hle = true;
        self.machine.bus.quantum = 4096;
        self.machine.bus.rcp.look_at(crate::time::Event::Line);
        self.machine.bus.look_at_rsp();
        Ok(())
    }

    /// Switches CPU execution to the cycle-accurate LLE VR4300 interpreter.
    pub fn use_accurate_cpu(&mut self) {
        self.machine.bus.catch_up();
        self.machine.processor.fastmem = None;
        self.machine.processor.fast_hle = false;
        self.machine.bus.rcp.memory.hle = false;
        self.machine.bus.quantum = 0;
        self.machine.bus.rcp.look_at(crate::time::Event::Line);
        self.machine.bus.look_at_rsp();
    }

    /// Enables or disables RSP HLE (enabling the RSP recompiler when falling back to LLE RSP).
    pub fn set_rsp_hle(&mut self, on: bool) {
        if on {
            if self.machine.bus.rsp.hle.is_none() {
                self.machine.bus.rsp.hle = Some(Box::new(n64_rsp_hle::RspHle::new()));
            }
        } else {
            self.machine.bus.catch_up();
            let cycle = self.machine.bus.rcp.cycle();
            crate::parts::Rsp::drain_hle(
                &mut self.machine.bus.rsp,
                cycle,
                &mut self.machine.bus.rcp,
            );
            self.machine.bus.look_at_rsp();
            self.machine.bus.rsp.hle = None;
            if let Ok(jit) = n64_rsp_jit::RspJit::new(n64_rsp_jit::Options {
                check: n64_jit::Check::Off,
                verify: false,
            }) {
                self.machine.bus.rsp.set_recompiler(Some(Box::new(jit)));
            }
        }
    }
}

/// What is shown when there is no picture.
pub(crate) fn black(region: Region, rgba: &mut Vec<u8>) -> Picture {
    let (width, height) = (640, if region == Region::Pal { 288 } else { 240 });
    rgba.clear();
    rgba.resize(width as usize * height as usize * 4, 0);
    rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|dot| dot[3] = 0xFF);
    Picture { width, height, field: None, whole: [width, height], at: [0, 0] }
}

#[cfg(test)]
mod own_start_tests;
mod snapshot;
#[cfg(test)]
mod tests;

pub use snapshot::{GENERAL, Snapshot};
