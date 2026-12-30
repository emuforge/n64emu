//! **The thin layer between n64emu's core and forge-app.** It turns what is held into the console's controller, the core's settings into
//! [`Options`], and its fields into whole pictures ([`Weaver`]). It decides nothing about the console.
//!
//! - **Saves:** the game's save is the core's [`Console::battery`]. **Controller Paks are the player's own,** one for each port, whatever game
//!   is played: forge keeps them as the player's saves ([`App::card`]).
//! - **A save of an older build** had the paks in the game's save. Such a pak becomes the player's own for its port when that port has
//!   none yet. When it has one that differs, the console does not start, and both files are left as they are, so that the player chooses.
//! - The console is made once, with all of them ([`Start`]).
//! - **The picture is not copied** where that can be avoided ([`App::present`]): when the RDP's GPU is the one that forge-app's OpenGL
//!   draws with, the RDP writes each picture into a buffer that OpenGL reads, and weaves the fields there. Otherwise it is read back into
//!   memory once, woven ([`Weaver`]) and written where forge-app gives it.
//! - **The render scale** ([`crate::SCALE`]) is an extra: the RDP draws a second, larger copy beside the exact picture. Nothing exact changes.
//! - **The recompilers' hot code** ([`Console::hot_code`]) is kept in one file for each game, `hot/<game id>.hot` in the app's data folder
//!   ([`Start::folder`], which `--data-dir` moves, and which is the app's own folder on Android). It is read before the first frame, and
//!   written when the game is closed if it changed. A file that cannot be read or written is only logged: it changes no result, only how
//!   soon code runs compiled.
//! - **The RDP's shaders** ([`Console::shader_list`]) are kept the same way, in `shaders/<game id>.shaders`, and compiled on threads of their
//!   own before the first frame ([`Console::compile_ahead`]), so that a shader that the game used before costs nothing when it is first
//!   used again. As the list may have only the shaders that this run used, it is written only when it is not shorter than the one read,
//!   so that a short run does not make it smaller.

use forge_app::clock::local_time;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use forge_app::files::game_id;
#[cfg(not(target_arch = "wasm32"))]
use forge_app::files::replace;
use forge_app::screen::Screen;
#[cfg(unix)]
use forge_app::screen::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, DmabufPicture, SharedBuffer, SharedPicture,
};
#[cfg(feature = "hd_textures")]
use forge_app::standalone::CompanionFiles;
use forge_app::standalone::{AXES, Axis, Console as App, Input, PLAYERS, Start};
#[cfg(feature = "aa")]
use forge_extra_aa::{AaMode, FxaaScratch};
#[cfg(feature = "overscan")]
use forge_extra_overscan::{OverscanPreset, crop_rgba};
#[cfg(feature = "speed")]
use forge_extra_speed::CountPerOp;
use forge_state::{StateIo, Stateful};
use n64_cart::Rom;
use n64emu_core::{
    Console, LocalTime, Options, Pad, Picture, SETTINGS, SOUND_RATE, StartError, Weaver,
};
#[cfg(feature = "hd_textures")]
use n64emu_hd_textures::HdTextures;

#[cfg(feature = "aa")]
use crate::AA;
#[cfg(feature = "speed")]
use crate::COUNT_PER_OP;
#[cfg(feature = "hd_textures")]
use crate::HD_TEXTURES;
#[cfg(feature = "overscan")]
use crate::OVERSCAN;
#[cfg(feature = "widescreen")]
use crate::WIDESCREEN;
use crate::{
    BEST, CIC_IDX, CORE_CIC, CORE_CPU_HLE, CORE_MEMORY, CORE_OWN_START, CORE_RDP_HLE, CORE_REGION,
    CORE_RSP_HLE, CORE_SAVE, CPU_HLE_IDX, DEFAULT_STICK_DEADZONE, DEFAULT_STICK_RANGE, DEVICES,
    GPU, MEMORY_IDX, OWN_START_IDX, PAK_1, PAK_2, PAK_3, PAK_4, RDP_HLE_IDX, REGION_IDX,
    RSP_HLE_IDX, SAVE_IDX, SCALE, SCALES, STICK_DEADZONE, STICK_RANGE,
};
#[cfg(feature = "vi_filters")]
use crate::{DEINTERLACE, VI_DEBLUR};

/// The N64's raw stick from forge's axis, which is -32767 to 32767: 256 of forge's are one of the N64's.
#[cfg(test)]
pub(crate) fn stick(axis: i16) -> i8 {
    (axis / 256) as i8
}

/// Maps a forge axis (`-32767..=32767`) onto the N64 stick (`-127..=127`) with a configurable
/// inner deadzone (`0..=35%`) and outer range cap (`60..=127`).
pub(crate) fn calibrate_stick(axis: i16, deadzone_pct: i32, range: i32) -> i8 {
    let deadzone = f64::from(deadzone_pct.clamp(0, 35)) / 100.0;
    let max_out = f64::from(range.clamp(60, 127));
    let raw = (f64::from(axis) / f64::from(i16::MAX)).clamp(-1.0, 1.0);
    let mag = raw.abs();
    if mag <= deadzone {
        return 0;
    }
    let scaled = (mag - deadzone) / (1.0 - deadzone);
    let out = (scaled * max_out).round().clamp(0.0, 127.0) as i8;
    if raw < 0.0 { -out } else { out }
}

/// The core's controller from what forge holds for one player with stick calibration applied.
pub(crate) fn pad_calibrated(input: &Input, deadzone_pct: i32, range: i32) -> Pad {
    Pad {
        buttons: input.buttons as u16,
        x: calibrate_stick(input.axes[0], deadzone_pct, range),
        y: calibrate_stick(input.axes[1], deadzone_pct, range),
    }
}

/// The core's controller from what forge holds for one player without calibration.
#[cfg(test)]
pub(crate) fn pad(input: &Input) -> Pad {
    Pad { buttons: input.buttons as u16, x: stick(input.axes[0]), y: stick(input.axes[1]) }
}

/// What the app kept for a game before the Controller Paks were the player's own: the core's save, and the pak of each port that had one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Older {
    pub(crate) battery: Vec<u8>,
    pub(crate) paks: [Option<Vec<u8>>; 4],
}

impl Stateful for Older {
    fn state(&mut self, io: &mut StateIo) {
        let Self { battery, paks } = self;
        io.section(*b"N64S", 1, |io, _| {
            io.blob(battery);
            for pak in paks {
                let mut has = pak.is_some();
                has.state(io);
                let mut data = pak.take().unwrap_or_default();
                io.blob(&mut data);
                *pak = has.then_some(data);
            }
        });
    }
}

impl Older {
    /// It, if the save is one.
    fn read(bytes: &[u8]) -> Option<Self> {
        if forge_state::check(bytes).ok()? != [*b"N64S"] {
            return None;
        }
        let mut older = Self::default();
        let mut io = StateIo::load(bytes.to_vec());
        older.state(&mut io);
        io.failed().is_none().then_some(older)
    }

    #[cfg(test)]
    pub(crate) fn write(mut self) -> Vec<u8> {
        let mut io = StateIo::save();
        self.state(&mut io);
        io.into_bytes()
    }
}

/// What the game's save and each port's pak are, from what was kept. A save of an older build gives its paks to the ports that have none.
///
/// # Errors
/// An older save has a pak for a port whose own differs: that port.
pub(crate) type Saves = (Option<Vec<u8>>, [Option<Vec<u8>>; 4]);

/// See [`Saves`].
pub(crate) fn saves(
    battery: Option<Vec<u8>>,
    mut paks: [Option<Vec<u8>>; 4],
) -> Result<Saves, usize> {
    let Some(older) = battery.as_deref().and_then(Older::read) else { return Ok((battery, paks)) };
    for (port, (pak, before)) in paks.iter_mut().zip(older.paks).enumerate() {
        match (pak.as_ref(), before) {
            (Some(now), Some(before)) if *now != before => return Err(port),
            (None, Some(before)) => *pak = Some(before),
            _ => {}
        }
    }
    let battery = Some(older.battery).filter(|battery| !battery.is_empty());
    Ok((battery, paks))
}

/// Whether pictures are shared with forge-app's OpenGL.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sharing {
    /// Not known yet: there is no window, or no picture was given since there is one.
    Unknown,
    On,
    /// They go through memory: OpenGL is on another GPU, or one of them cannot share.
    Off,
}

/// A game in the console, as forge-app has it.
pub(crate) struct Game {
    /// Cached SHA-1 game id computed from the big-endian ROM bytes (avoids keeping a duplicate
    /// up-to-64 MiB ROM copy in memory).
    id: String,
    pub(crate) console: Console,
    /// What [`App::battery`] gives, and the number of changes that it is from.
    battery: Vec<u8>,
    changes: u64,
    field: Vec<u8>,
    weaver: Weaver,
    sound: Vec<i16>,
    pub(crate) frame: u64,
    /// The frame whose picture the last [`App::present`] started, which the next one shows.
    picture_frame: u64,
    /// The last picture was started before a state was loaded, so the next is not woven with it.
    forgot: bool,
    /// The render scale.
    scale: u32,
    /// The RDP mode is Fast (HLE), whose pictures are the scaled ones at every scale.
    raster: bool,
    /// Whether the pictures are shared with forge-app's OpenGL.
    #[cfg_attr(not(unix), allow(dead_code))]
    sharing: Sharing,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: forge_app::gpu_picture::GpuPictures,
    /// The last picture's width for its height ([`App::square`]).
    shape: f64,
    /// The reset button is let go after the next frame.
    let_go: bool,
    /// Where the game's hot code is kept, and the bytes that were read from there.
    #[cfg(not(target_arch = "wasm32"))]
    hot: Option<(PathBuf, Vec<u8>)>,
    /// Where the RDP's list of shaders is kept, and the bytes that were read from there.
    #[cfg(not(target_arch = "wasm32"))]
    shaders: Option<(PathBuf, Vec<u8>)>,
    /// Whether host gamepad rumble output is enabled by the app.
    rumble_allowed: bool,
    /// Analog stick inner deadzone percentage (`0..=35`).
    stick_deadzone: i32,
    /// Analog stick outer range cap (`60..=127`).
    stick_range: i32,
    /// When enabled, use Bob deinterlacing instead of Weave.
    #[cfg(feature = "vi_filters")]
    bob_deinterlace: bool,
    /// Selected post-process anti-aliasing mode (zero cost when `Off`).
    #[cfg(feature = "aa")]
    aa: AaMode,
    /// Reusable scratch buffer for FXAA (allocated only when FXAA is active).
    #[cfg(feature = "aa")]
    fxaa: FxaaScratch,
    /// Reusable RGBA buffer for CPU post-processing (allocated only when FXAA is active).
    #[cfg(feature = "aa")]
    post_buf: Vec<u8>,
    /// When enabled, present at 16:9 widescreen aspect ratio.
    #[cfg(feature = "widescreen")]
    widescreen: bool,
    /// Selected overscan crop preset (zero cost when `Off`).
    #[cfg(feature = "overscan")]
    overscan: OverscanPreset,
    /// Reusable RGBA buffer for overscan cropping (allocated only when overscan is active).
    #[cfg(feature = "overscan")]
    crop_buf: Vec<u8>,
    /// Companion files mounted alongside the ROM (for lazy HD texture pack loading).
    #[cfg(feature = "hd_textures")]
    companions: CompanionFiles,
    /// Optional high-resolution texture pack controller (zero cost when Off).
    #[cfg(feature = "hd_textures")]
    hd_textures: HdTextures,
}

impl Game {
    /// Makes the console once, with the settings and saves that [`Start`] has.
    pub(crate) fn load(file: &[u8], start: &Start) -> Result<Box<Self>, String> {
        let data = Rom::from_file(file.to_vec()).map_err(|why| why.0)?.data().to_vec();
        let mut options = options(start.settings());
        options.game = game_id(&data);
        // The player's time, which only a cartridge with a clock uses
        options.power_on.time = Some(LocalTime(local_time().try_into().unwrap_or(i64::MAX)));
        let id = options.game.clone();
        let mut game = Self::with(file, data, options, start)?;
        let initial = start.settings();
        for (idx, &value) in initial.iter().enumerate() {
            game.apply_setting(idx, value);
        }
        // Apply per-port pak defaults if `start.settings()` was shorter than the pak indices.
        for (port, idx) in [PAK_1, PAK_2, PAK_3, PAK_4].into_iter().enumerate() {
            if idx >= initial.len() {
                let _ = game.console.set_port_pak(port, 0);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            match start.folder(HOT) {
                Ok(folder) => game.read_hot(hot_path(&folder, &id)),
                Err(why) => log::warn!(target: "core", "the hot code is not kept: {why}"),
            }
            match start.folder(SHADERS) {
                Ok(folder) => game.read_shaders(shaders_path(&folder, &id)),
                Err(why) => log::warn!(target: "core", "the shaders are not kept: {why}"),
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = id;
        Ok(game)
    }

    /// Gives the console the hot code in this file, if it is there, and keeps where it is for [`Game::write_hot`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn read_hot(&mut self, path: PathBuf) {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) if self.console.use_hot_code(&bytes) => bytes,
            Ok(_) => {
                log::warn!(target: "core", "the hot code in {} cannot be read, and is made again", path.display());
                Vec::new()
            }
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(why) => {
                log::warn!(target: "core", "the hot code in {} cannot be read: {why}", path.display());
                Vec::new()
            }
        };
        self.hot = Some((path, bytes));
    }

    /// Writes the console's hot code to the file that it was read from, if it changed.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn write_hot(&mut self) {
        let Some((path, before)) = &mut self.hot else { return };
        let now = self.console.hot_code();
        if now == *before {
            return;
        }
        match replace(path, &now) {
            Ok(()) => *before = now,
            Err(why) => {
                log::warn!(target: "core", "the hot code could not be written to {}: {why}", path.display())
            }
        }
    }

    /// Compiles the RDP's shaders in this file ahead, if it is there, and keeps where it is for [`Game::write_shaders`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn read_shaders(&mut self, path: PathBuf) {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(why) => {
                log::warn!(target: "core", "the shaders in {} cannot be read: {why}", path.display());
                Vec::new()
            }
        };
        if !bytes.is_empty() {
            self.console.compile_ahead(&bytes);
        }
        self.shaders = Some((path, bytes));
    }

    /// Writes the RDP's list of shaders to the file that it was read from, if it changed and is not shorter.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn write_shaders(&mut self) {
        let Some((path, before)) = &mut self.shaders else { return };
        let now = self.console.shader_list();
        if now == *before || now.len() < before.len() {
            return;
        }
        match replace(path, &now) {
            Ok(()) => *before = now,
            Err(why) => {
                log::warn!(target: "core", "the shaders could not be written to {}: {why}", path.display())
            }
        }
    }

    /// The same, with these options.
    pub(crate) fn with(
        file: &[u8],
        data: Vec<u8>,
        mut options: Options,
        start: &Start,
    ) -> Result<Box<Self>, String> {
        let id = if options.game.is_empty() { game_id(&data) } else { options.game.clone() };
        let battery = start.battery(&data)?;
        // Drop the temporary big-endian ROM copy before constructing the console to avoid holding
        // two full ROM copies (up to 64 MiB each) in memory simultaneously.
        drop(data);
        let mut paks: [Option<Vec<u8>>; 4] = Default::default();
        for (port, pak) in paks.iter_mut().enumerate() {
            *pak = start.card(port)?;
        }
        let (battery, paks) = saves(battery, paks).map_err(|port| {
            start.wrong_save(&format!(
                "it is from an older build and has a Controller Pak for port {}, whose own is another",
                port + 1
            ))
        })?;
        options.battery = battery;
        let given = paks.clone();
        options.paks = paks;
        let console = match Console::new(file, &options) {
            Ok(console) => console,
            Err(StartError::Save(why)) => {
                // Which one it is, as far as can be said: the game's own first
                let port = given.iter().position(Option::is_some);
                return Err(match (&options.battery, port) {
                    (None, Some(port)) => start.wrong_card(port, &why),
                    _ => start.wrong_save(&why),
                });
            }
            Err(why) => return Err(why.to_string()),
        };
        let (cic, by) = console.cic();
        log::info!(target: "core", "security chip {} ({by:?})", cic.name(console.region().into()));
        Ok(Box::new(Self {
            id,
            battery: console.battery(),
            changes: console.battery_changes(),
            console,
            field: Vec::new(),
            weaver: Weaver::default(),
            sound: Vec::new(),
            frame: 0,
            picture_frame: 0,
            forgot: true,
            scale: 1,
            raster: false,
            sharing: Sharing::Unknown,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures: forge_app::gpu_picture::GpuPictures::default(),
            shape: 4.0 / 3.0,
            let_go: false,
            #[cfg(not(target_arch = "wasm32"))]
            hot: None,
            #[cfg(not(target_arch = "wasm32"))]
            shaders: None,
            rumble_allowed: true,
            stick_deadzone: DEFAULT_STICK_DEADZONE,
            stick_range: DEFAULT_STICK_RANGE,
            #[cfg(feature = "vi_filters")]
            bob_deinterlace: false,
            #[cfg(feature = "aa")]
            aa: AaMode::Off,
            #[cfg(feature = "aa")]
            fxaa: FxaaScratch::new(),
            #[cfg(feature = "aa")]
            post_buf: Vec::new(),
            #[cfg(feature = "widescreen")]
            widescreen: false,
            #[cfg(feature = "overscan")]
            overscan: OverscanPreset::Off,
            #[cfg(feature = "overscan")]
            crop_buf: Vec::new(),
            #[cfg(feature = "hd_textures")]
            companions: start.companions().clone(),
            #[cfg(feature = "hd_textures")]
            hd_textures: HdTextures::new(),
        }))
    }

    /// Whether any active CPU pixel post-pass requires reading back into memory instead of using
    /// zero-copy shared GPU buffers. Always `false` under default stock settings.
    fn needs_cpu_post(&self) -> bool {
        #[cfg(feature = "aa")]
        if self.aa.is_fxaa() {
            return true;
        }
        #[cfg(feature = "overscan")]
        if !self.overscan.is_off() {
            return true;
        }
        false
    }

    /// Whether Bob deinterlacing is active (instead of stock Weave).
    fn bob_deinterlace(&self) -> bool {
        #[cfg(feature = "vi_filters")]
        {
            self.bob_deinterlace
        }
        #[cfg(not(feature = "vi_filters"))]
        {
            false
        }
    }

    /// Applies one live setting by its index in [`crate::settings`].
    #[allow(clippy::needless_return)]
    fn apply_setting(&mut self, setting: usize, value: i32) {
        if setting == SCALE {
            self.set_scale(value);
            return;
        }
        if setting == CPU_HLE_IDX {
            let on = value != 0;
            if let Err(why) = self.console.set_cpu_hle(on) {
                log::warn!(target: "core", "cpu_hle failed: {why}");
            } else {
                log::info!(target: "core", "cpu_hle {}", if on { "on" } else { "off" });
            }
            return;
        }
        if setting == RSP_HLE_IDX {
            let on = value != 0;
            self.console.set_rsp_hle(on);
            log::info!(target: "core", "rsp_hle {}", if on { "on" } else { "off" });
            return;
        }
        if setting == RDP_HLE_IDX {
            let on = value != 0;
            match self.console.set_rdp_hle(on) {
                Ok(()) => {
                    self.raster = on;
                    log::info!(target: "core", "rdp_hle {}", if on { "on" } else { "off" });
                }
                Err(why) => {
                    self.raster = false;
                    log::warn!(target: "core", "rdp_hle failed, so the pictures stay the exact RDP's: {why}");
                }
            }
            return;
        }
        if setting == STICK_DEADZONE {
            self.stick_deadzone = value.clamp(0, 35);
            return;
        }
        if setting == STICK_RANGE {
            self.stick_range = value.clamp(60, 127);
            return;
        }
        if (PAK_1..=PAK_4).contains(&setting) {
            if let Ok(kind) = usize::try_from(value) {
                let _ = self.console.set_port_pak(setting - PAK_1, kind);
            }
            return;
        }
        #[cfg(feature = "vi_filters")]
        if setting == VI_DEBLUR {
            self.console.set_vi_filter(value.clamp(0, 2) as u8);
            return;
        }
        #[cfg(feature = "vi_filters")]
        if setting == DEINTERLACE {
            self.bob_deinterlace = value == 1;
            if self.bob_deinterlace {
                self.weaver.forget();
            }
            return;
        }
        #[cfg(feature = "aa")]
        if setting == AA {
            self.aa = usize::try_from(value).map_or(AaMode::Off, AaMode::from_post_index);
            return;
        }
        #[cfg(feature = "widescreen")]
        if setting == WIDESCREEN {
            self.widescreen = value != 0;
            return;
        }
        #[cfg(feature = "overscan")]
        if setting == OVERSCAN {
            self.overscan = usize::try_from(value)
                .map_or(OverscanPreset::Off, OverscanPreset::from_standard_index);
            return;
        }
        #[cfg(feature = "speed")]
        if setting == COUNT_PER_OP {
            let mode = usize::try_from(value).map_or(CountPerOp::Auto, CountPerOp::from_index);
            self.console.set_count_per_op(mode.resolve(2));
            return;
        }
        #[cfg(feature = "hd_textures")]
        if setting == HD_TEXTURES {
            let enabled = value != 0;
            let companions = &self.companions;
            self.hd_textures.set_enabled(
                enabled,
                || companions.list(),
                |name| companions.read(name).map(|bytes| bytes.to_vec()),
            );
            if self.hd_textures.is_active()
                && let Some(pack) = self.hd_textures.pack()
            {
                log::info!(
                    target: "video",
                    "HD texture pack active ({} textures indexed)",
                    pack.textures.len()
                );
            }
        }
    }

    /// Whether the pictures shown are the scaled ones.
    fn scaled(&self) -> bool {
        self.scale > 1 || self.raster
    }

    /// Sets the render scale by the setting's value. One that the RDP cannot draw is logged, and the scale stays.
    fn set_scale(&mut self, value: i32) {
        let Some(&scale) = usize::try_from(value).ok().and_then(|at| SCALES.get(at)) else {
            return;
        };
        match self.console.set_render_scale(scale) {
            Ok(()) => self.scale = scale,
            Err(why) => log::warn!(target: "core", "no render scale of {scale}: {why}"),
        }
    }

    /// Whether pictures are shared with forge-app's OpenGL: it is found out once there is a window, and then stays.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn shares(&mut self, screen: &Screen<'_>) -> bool {
        if self.sharing != Sharing::Unknown {
            return self.sharing == Sharing::On;
        }
        let Some(gl) = screen.sharing() else { return false };
        let same =
            self.console.gpu_uuids().is_some_and(|(device, driver)| gl.accepts(device, driver));
        self.sharing = if !same {
            log::info!(target: "video", "the RDP's GPU is not OpenGL's, so each picture goes through memory");
            Sharing::Off
        } else {
            match self.console.share_pictures(true) {
                Ok(()) => {
                    log::info!(target: "video", "the RDP's pictures are shared with OpenGL, with no copy");
                    Sharing::On
                }
                Err(why) => {
                    log::info!(target: "video", "the RDP's pictures cannot be shared ({why}), so each goes through memory");
                    Sharing::Off
                }
            }
        };
        self.sharing == Sharing::On
    }

    /// Shows the GPU's picture from where it is. It says whether it could; when it cannot, pictures go another way from then on.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn present_picture(&mut self, screen: &mut Screen<'_>, follows: bool) -> Result<bool, String> {
        use n64emu_core::GpuPicture;
        let failed = match self.console.show_picture(self.scaled(), follows)? {
            GpuPicture::New(frame, mut field) => {
                if field.field.is_some() {
                    field.height /= 2;
                }
                self.shape = shape(&field);
                self.pictures.show(screen, frame).err()
            }
            GpuPicture::Same => None,
            GpuPicture::Blank => {
                self.shape = 4.0 / 3.0;
                screen.pixels(4, 3).copy_from_slice(&[0, 0, 0, 255].repeat(12));
                None
            }
            GpuPicture::Gone(why) => {
                self.pictures.give_up(screen);
                Some(why)
            }
        };
        if let Some(why) = &failed {
            log::warn!(target: "video", "the RDP's pictures are no longer shown from the GPU: {why}");
        }
        Ok(failed.is_none())
    }

    /// Presents this frame directly via a 3-slot linear DMA-BUF ring for zero-copy streaming hosts.
    #[cfg(unix)]
    fn present_dmabuf(&mut self, screen: &mut Screen<'_>, follows: bool) -> Result<bool, String> {
        let mut presented_shape = None;
        let use_ring = screen.accepts_dmabuf_ring();
        let res = self.console.dmabuf_picture(self.scaled(), follows, |event| match event {
            n64emu_core::DmabufEvent::Wait(id) => {
                if use_ring {
                    screen.dmabuf_wait(id);
                }
                Ok(())
            }
            n64emu_core::DmabufEvent::Present(Some(shown)) => {
                let mut field = shown.picture;
                if field.field.is_some() {
                    field.height /= 2;
                }
                presented_shape = Some(shape(&field));
                let pic = DmabufPicture {
                    fd: shown.fd,
                    size: (shown.picture.width, shown.picture.height),
                    offset: shown.offset,
                    stride: shown.stride,
                    drm_format: DRM_FORMAT_ABGR8888,
                    modifier: DRM_FORMAT_MOD_LINEAR,
                };
                if use_ring { screen.dmabuf_push(shown.id, pic) } else { screen.dmabuf(pic) }
            }
            n64emu_core::DmabufEvent::Present(None) => {
                presented_shape = Some(4.0 / 3.0);
                screen.pixels(4, 3).copy_from_slice(&[0, 0, 0, 255].repeat(12));
                Ok(())
            }
        });
        match res {
            Ok(()) => {
                if let Some(s) = presented_shape {
                    self.shape = s;
                }
                Ok(true)
            }
            Err(why) => {
                log::warn!(target: "video", "DMA-BUF zero-copy unavailable ({why}), falling back to memory");
                self.sharing = Sharing::Off;
                Ok(false)
            }
        }
    }

    /// Shares the picture that the last call started, and starts this frame's. `follows`: the last call was for the frame before.
    /// It says whether it could; when it cannot, sharing stops, and the picture goes through memory.
    #[cfg(unix)]
    fn present_shared(&mut self, screen: &mut Screen<'_>, follows: bool) -> Result<bool, String> {
        let shared = self.console.shared_picture(self.scaled(), follows)?;
        let given = (!shared.buffers.is_empty())
            .then(|| screen.share(shared.buffers.into_iter().map(buffer).collect()));
        let shown = match (given, shared.picture) {
            (Some(Err(why)), _) => Err(why),
            (_, Some(shown)) => {
                let mut field = shown.picture;
                // Woven: `whole` counts a field's rows
                if field.field.is_some() {
                    field.height /= 2;
                }
                self.shape = shape(&field);
                screen.shared(SharedPicture {
                    id: shown.id,
                    size: (shown.picture.width, shown.picture.height),
                    offset: shown.offset,
                    stride: shown.stride,
                })
            }
            (_, None) => {
                // The VI shows nothing
                self.shape = 4.0 / 3.0;
                screen.pixels(4, 3).copy_from_slice(&[0, 0, 0, 255].repeat(12));
                Ok(())
            }
        };
        if let Err(why) = shown {
            log::warn!(target: "video", "the RDP's pictures are no longer shared: {why}");
            // A state of the console that could not be shared goes on through memory
            let _ = self.console.share_pictures(false);
            self.sharing = Sharing::Off;
            return Ok(false);
        }
        Ok(true)
    }

    /// The picture through memory: the late one, read back from the GPU, woven, and written where forge-app gives it.
    fn present_pixels(&mut self, screen: &mut Screen<'_>, of_frame: u64) -> Result<(), String> {
        let picture = if self.scaled() {
            self.console.previous_picture_scaled(&mut self.field)?
        } else {
            self.console.previous_picture(&mut self.field)?
        };
        self.shape = shape(&picture);
        if self.bob_deinterlace() {
            self.weaver.forget();
        }
        let cpu_post = self.needs_cpu_post();
        let (woven, (width, height)) = self.weaver.weave(picture, of_frame, &self.field);
        if !cpu_post {
            screen.pixels(width, height).copy_from_slice(woven);
            return Ok(());
        }

        #[cfg(feature = "aa")]
        let src: &[u8] = if self.aa.is_fxaa() {
            self.post_buf.clear();
            self.post_buf.extend_from_slice(woven);
            self.fxaa.apply_mode(self.aa, &mut self.post_buf, width as usize, height as usize);
            &self.post_buf
        } else {
            woven
        };
        #[cfg(not(feature = "aa"))]
        let src: &[u8] = woven;

        #[cfg(feature = "overscan")]
        if !self.overscan.is_off() {
            let crop = self.overscan.crop();
            let (new_w, new_h) =
                crop_rgba(src, width as usize, height as usize, crop, &mut self.crop_buf);
            if new_w > 0 && new_h > 0 {
                if width > 0 && height > 0 {
                    self.shape *=
                        (new_w as f64 / f64::from(width)) / (new_h as f64 / f64::from(height));
                }
                screen.pixels(new_w as u32, new_h as u32).copy_from_slice(&self.crop_buf);
                return Ok(());
            }
        }

        screen.pixels(width, height).copy_from_slice(src);
        Ok(())
    }

    /// Brings [`App::battery`] up to date, when its number of changes says that it has to be.
    fn keep(&mut self, always: bool) {
        let changes = self.console.battery_changes();
        if always || changes != self.changes {
            self.battery = self.console.battery();
            self.changes = changes;
        }
    }
}

/// The folder of the data folder that has the lists of the RDP's shaders ([`Start::folder`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const SHADERS: &str = "shaders";

/// The folder of the data folder that has the hot code ([`Start::folder`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const HOT: &str = "hot";

/// **Where a game's list of the RDP's shaders is kept** in its folder ([`SHADERS`]): `<game id>.shaders`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shaders_path(folder: &Path, id: &str) -> PathBuf {
    folder.join(format!("{id}.shaders"))
}

/// **Where a game's hot code is kept** in its folder ([`HOT`]): `<game id>.hot`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn hot_path(folder: &Path, id: &str) -> PathBuf {
    folder.join(format!("{id}.hot"))
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Game {
    /// The hot code is kept when the game is closed.
    fn drop(&mut self) {
        self.write_hot();
        self.write_shaders();
    }
}

/// The core's options from the values of the app's settings.
pub(crate) fn options(settings: &[i32]) -> Options {
    let mut options = Options::default();
    for (app_idx, core_idx) in [
        (CPU_HLE_IDX, CORE_CPU_HLE),
        (RSP_HLE_IDX, CORE_RSP_HLE),
        (RDP_HLE_IDX, CORE_RDP_HLE),
        (MEMORY_IDX, CORE_MEMORY),
        (REGION_IDX, CORE_REGION),
        (SAVE_IDX, CORE_SAVE),
        (CIC_IDX, CORE_CIC),
        (OWN_START_IDX, CORE_OWN_START),
    ] {
        options.settings[core_idx] = settings
            .get(app_idx)
            .and_then(|&value| usize::try_from(value).ok())
            .unwrap_or(SETTINGS[core_idx].default);
    }
    // 0 is Automatic, 1 the CPU's device, and from 2 on each device by its name
    options.graphics.device = match settings.get(GPU).copied().unwrap_or(0) {
        0 => BEST.get().cloned().flatten(),
        1 => None,
        value => usize::try_from(value - 2).ok().and_then(|at| DEVICES.get()?.get(at).cloned()),
    };
    options
}

impl App for Game {
    fn data(&self) -> Vec<u8> {
        Vec::new()
    }

    fn game_id(&self) -> Option<String> {
        Some(self.id.clone())
    }

    fn about(&self) -> (&'static str, String) {
        let (cic, by) = self.console.cic();
        let region = self.console.region();
        let chip = match by {
            n64emu_core::ChosenBy::Nobody if !self.console.own_start() => {
                "no chip started it".into()
            }
            _ if self.console.own_start() => {
                format!("chip {}, our own start", cic.name(region.into()))
            }
            _ => format!("chip {}", cic.name(region.into())),
        };
        ("Region", format!("{region:?}, {chip}"))
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let deadzone = self.stick_deadzone;
        let range = self.stick_range;
        let pads = input.each_ref().map(|i| pad_calibrated(i, deadzone, range));
        let ran = self.console.run_frame(pads, true);
        if let Some(why) = self.console.rdp_hle_stopped() {
            self.raster = false;
            log::warn!(target: "video", "rdp_hle stopped, so the pictures are the exact RDP's again: {why}");
        }
        self.sound.clear();
        self.sound.extend_from_slice(self.console.sound());
        self.frame += 1;
        if std::mem::take(&mut self.let_go) {
            self.console.press_reset(false);
        }
        self.keep(false);
        ran
    }

    fn axes(&self) -> &'static [Axis] {
        const _: () = assert!(crate::AXES.len() <= AXES);
        &crate::AXES
    }

    fn rumbles(&self) -> bool {
        true
    }

    /// Enables or silences host gamepad rumble output without replacing per-port paks.
    fn set_rumble(&mut self, on: bool) {
        self.rumble_allowed = on;
    }

    /// All of the way while a Rumble Pak's motor runs: it is on or off.
    fn rumble(&self, player: usize) -> f32 {
        if self.rumble_allowed && self.console.rumbles(player) { 1.0 } else { 0.0 }
    }

    fn plug(&mut self, player: usize, plugged: bool) {
        self.console.plug(player, plugged);
    }

    /// The button is held for one frame. The game is warned at once, and starts again after it is let go.
    fn reset(&mut self) -> bool {
        self.console.press_reset(true);
        self.let_go = true;
        true
    }

    fn gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        self.console.apply_gpu_feedback(format, data);
    }

    /// **The picture is one frame late** ([`Console::previous_picture`](n64emu_core::Console::previous_picture)): the GPU had a whole frame
    /// for it, so the console does not wait for it. It is the same picture that the frame before gave.
    /// **It is not copied** where the RDP's GPU is OpenGL's ([`Console::shared_picture`](n64emu_core::Console::shared_picture)).
    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        if screen.accepts_gpu_packet(n64_rdp_packet::N64R_FORMAT)
            && let Some(size) = self.console.gpu_packet_size()
            && let Some(buf) = screen.gpu_packet(n64_rdp_packet::N64R_FORMAT, size)
        {
            #[cfg(feature = "aa")]
            self.console.set_packet_fxaa(self.aa.is_fxaa());
            self.console.write_gpu_packet(buf);
            self.shape = 4.0 / 3.0;
            return Ok(());
        }
        let of_frame = std::mem::replace(&mut self.picture_frame, self.frame);
        let follows = !std::mem::take(&mut self.forgot)
            && !self.bob_deinterlace()
            && of_frame.wrapping_add(1) == self.frame;
        #[cfg(any(target_os = "android", target_os = "macos"))]
        if !self.needs_cpu_post()
            && self.pictures.wanted(screen)
            && self.console.shows_pictures()
            && self.present_picture(screen, follows)?
        {
            return Ok(());
        }
        #[cfg(unix)]
        if !self.needs_cpu_post()
            && self.sharing != Sharing::Off
            && screen.accepts_dmabuf()
            && self.present_dmabuf(screen, follows)?
        {
            return Ok(());
        }
        #[cfg(unix)]
        if !self.needs_cpu_post() && self.shares(screen) && self.present_shared(screen, follows)? {
            return Ok(());
        }
        #[cfg(not(unix))]
        let _ = follows;
        self.present_pixels(screen, of_frame)
    }

    /// **The picture is only what the VI shows** ([`Picture::whole`]), in a television's 4:3 dots,
    /// or 16:9 when widescreen framing is enabled.
    fn square(&self) -> f64 {
        #[cfg(feature = "widescreen")]
        if self.widescreen {
            return 16.0 / 9.0;
        }
        self.shape
    }

    fn preferred_shape(&self) -> Option<f64> {
        #[cfg(feature = "widescreen")]
        if self.widescreen {
            return Some(16.0 / 9.0);
        }
        None
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        f64::from(SOUND_RATE)
    }

    fn frame_rate(&self) -> f64 {
        let (frames, seconds) = self.console.frame_rate();
        frames as f64 / seconds.max(1) as f64
    }

    /// Live settings (render scale, VI/post filters, paks, stick calibration, speed, HD textures)
    /// change immediately; hardware configuration settings wait for a reset.
    fn set(&mut self, setting: usize, value: i32) {
        self.apply_setting(setting, value);
        self.keep(true);
    }

    fn system_ram(&mut self) -> Option<&mut [u8]> {
        Some(self.console.memory_mut())
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        self.console.save_state()
    }

    /// **What the state replaced of the saves ([`Loaded`](n64emu_core::Loaded)) is what [`App::battery`] and [`App::card`] gave before,**
    /// which forge copies before a state that changes them.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        let loaded = self.console.load_state(state)?;
        if loaded.battery_before.is_some() || loaded.paks_before.iter().any(Option::is_some) {
            log::info!(target: "state", "the state has other saves: those from before are copied beside them");
        }
        self.weaver.forget();
        self.forgot = true;
        self.let_go = false;
        self.keep(true);
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        Some(&self.battery)
    }

    fn card(&self, port: usize) -> Option<&[u8]> {
        self.console.pak(port)
    }
}

/// forge-app's buffer for the RDP's.
#[cfg(unix)]
fn buffer(shared: n64emu_core::SharedBuffer) -> SharedBuffer {
    let n64emu_core::SharedBuffer { id, memory, allocation, size, dedicated, ready, released } =
        shared;
    SharedBuffer { id, memory, allocation, size, dedicated, ready, released }
}

/// A picture's width for its height on a television: it is `width / whole[0]` of the 4:3 picture's width, and `height / whole[1]` of
/// its height. Woven fields double both heights, so one field's numbers give the same shape. 4:3 when it has no size.
fn shape(picture: &Picture) -> f64 {
    let Picture { width, height, whole: [all_wide, all_high], .. } = *picture;
    if width == 0 || height == 0 || all_wide == 0 || all_high == 0 {
        return 4.0 / 3.0;
    }
    (4.0 * f64::from(width) * f64::from(all_high)) / (3.0 * f64::from(height) * f64::from(all_wide))
}

#[cfg(test)]
mod tests;
