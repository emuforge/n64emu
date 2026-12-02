//! **The thin layer between n64emu's core and forge-app.** It turns what is held into the console's controller, the core's settings into
//! [`Options`], and its fields into whole pictures ([`Weaver`]). It decides nothing about the console.
//!
//! - **Saves:** the game's save is the core's [`Console::battery`]. **Controller Paks are the player's own,** one for each port, whatever game
//!   is played: forge keeps them as the player's saves ([`App::card`]).
//! - **A save of an older build** had the paks in the game's save. Such a pak becomes the player's own for its port when that port has
//!   none yet. When it has one that differs, the console does not start, and both files are left as they are, so that the player chooses.
//! - The console is made once, with all of them ([`Start`]).
//! - **The recompilers' hot code** ([`Console::hot_code`]) is kept in one file for each game, `hot/<game id>.hot` in forge-app's default
//!   data folder for n64emu ([`default_data_dir`]). It is read before the first frame, and written when the game is closed if it changed. A
//!   file that cannot be read or written is only logged: it changes no result, only how soon code runs compiled. **A data folder given to
//!   forge-app with `--data-dir` is not seen here,** as forge-app does not give it to the emulator; the default is used then too.
//! - **The RDP's shaders** ([`Console::shader_list`]) are kept the same way, in `shaders/<game id>.shaders`, and compiled on threads of their
//!   own before the first frame ([`Console::compile_ahead`]), so that a shader that the game used before costs nothing when it is first
//!   used again. As the list may have only the shaders that this run used, it is written only when it is not shorter than the one read,
//!   so that a short run does not make it smaller.

use forge_app::clock::local_time;
use std::path::{Path, PathBuf};

use forge_app::files::{default_data_dir, game_id, replace};
use forge_app::standalone::{AXES, Axis, Console as App, Input, PLAYERS, Start};
use forge_state::{StateIo, Stateful};
use n64_cart::Rom;
use n64emu_core::{
    Console, LocalTime, Options, PLAYER_SETTINGS, Pad, Picture, SETTINGS, SOUND_RATE, StartError,
    Weaver,
};

use crate::{BEST, DEVICES, GPU};

/// The N64's stick from forge's axis, which is -32767 to 32767: 256 of forge's are one of the N64's. **The N64's range is -128 to 127**
/// (n64brew, Joybus Protocol). This gives -127 to 127, the same for both ways, so -128 is never given.
pub(crate) fn stick(axis: i16) -> i8 {
    (axis / 256) as i8
}

/// The core's controller from what forge holds for one player. The buttons are in the core's order already ([`crate::BUTTONS`]).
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

/// A game in the console, as forge-app has it.
pub(crate) struct Game {
    /// The game's data in the console's byte order. Its id is made from it.
    data: Vec<u8>,
    pub(crate) console: Console,
    /// What [`App::battery`] gives, and the number of changes that it is from.
    battery: Vec<u8>,
    changes: u64,
    field: Vec<u8>,
    weaver: Weaver,
    sound: Vec<i16>,
    pub(crate) frame: u64,
    /// The frame whose picture the last [`App::draw`] started, which the next one shows.
    picture_frame: u64,
    /// The last picture's width for its height ([`App::square`]).
    shape: f64,
    /// The reset button is let go after the next frame.
    let_go: bool,
    /// Where the game's hot code is kept, and the bytes that were read from there.
    hot: Option<(PathBuf, Vec<u8>)>,
    /// Where the RDP's list of shaders is kept, and the bytes that were read from there.
    shaders: Option<(PathBuf, Vec<u8>)>,
    /// How many challenges of the 6105 the core had not answered when it was last looked at. It is looked at once a second, and each new one is
    /// logged, as a game that gets no answer may stop working later (`docs/hw/controllers-and-pif.md`).
    unanswered: u64,
}

impl Game {
    /// Makes the console once, with the settings and saves that [`Start`] has.
    pub(crate) fn load(file: &[u8], start: &Start) -> Result<Self, String> {
        let data = Rom::from_file(file.to_vec()).map_err(|why| why.0)?.data().to_vec();
        let mut options = options(start.settings());
        options.game = game_id(&data);
        // The player's time, which only a cartridge with a clock uses
        options.power_on.time = Some(LocalTime(local_time().try_into().unwrap_or(i64::MAX)));
        let id = options.game.clone();
        let mut game = Self::with(file, data, options, start)?;
        if let Some(folder) = default_data_dir(crate::NAME) {
            game.read_hot(hot_path(&folder, &id));
            game.read_shaders(shaders_path(&folder, &id));
        }
        // **For developers, with the feature `rsp-jit`:** the RSP's recompiler, on in such a build, after the hot code was read so that
        // it compiles that list now. Off in the standard build.
        #[cfg(feature = "rsp-jit")]
        if let Err(why) = game.console.use_rsp_recompiler(false) {
            log::warn!(target: "core", "the RSP's recompiler cannot run: {why}");
        }
        Ok(game)
    }

    /// Gives the console the hot code in this file, if it is there, and keeps where it is for [`Game::write_hot`].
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
    ) -> Result<Self, String> {
        let battery = start.battery(&data)?;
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
        Ok(Self {
            data,
            battery: console.battery(),
            changes: console.battery_changes(),
            console,
            field: Vec::new(),
            weaver: Weaver::default(),
            sound: Vec::new(),
            frame: 0,
            picture_frame: 0,
            shape: 4.0 / 3.0,
            let_go: false,
            hot: None,
            shaders: None,
            unanswered: 0,
        })
    }

    /// Logs the security chip's challenges that the core could not answer since it was last looked at.
    fn note_challenges(&mut self) {
        let now = self
            .console
            .counters()
            .iter()
            .find(|c| c.name == "unanswered_challenges")
            .map_or(0, |c| c.count);
        if now > self.unanswered {
            log::warn!(
                target: "core",
                "the game asked the security chip (6105) {} challenge(s) that n64emu cannot answer, by frame {}: it may not work from here on",
                now - self.unanswered,
                self.frame
            );
        }
        self.unanswered = now;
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

/// **Where a game's list of the RDP's shaders is kept** in a data folder: `shaders/<game id>.shaders`.
pub(crate) fn shaders_path(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("shaders").join(format!("{id}.shaders"))
}

/// **Where a game's hot code is kept** in a data folder: `hot/<game id>.hot`.
pub(crate) fn hot_path(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("hot").join(format!("{id}.hot"))
}

impl Drop for Game {
    /// The hot code is kept when the game is closed.
    fn drop(&mut self) {
        self.write_hot();
        self.write_shaders();
    }
}

/// The core's options from the values of the app's settings: the core's in their order, and then the GPU.
pub(crate) fn options(settings: &[i32]) -> Options {
    let mut options = Options::default();
    // Only those that a player sees are in the app's list; the others keep their defaults
    for (at, value) in options.settings.iter_mut().enumerate() {
        *value = settings
            .get(at)
            .filter(|_| at < PLAYER_SETTINGS)
            .and_then(|&value| usize::try_from(value).ok())
            .unwrap_or(SETTINGS[at].default);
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
        self.data.clone()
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
        let ran = self.console.run_frame(input.each_ref().map(pad), true);
        self.sound.clear();
        self.sound.extend_from_slice(self.console.sound());
        self.frame += 1;
        if std::mem::take(&mut self.let_go) {
            self.console.press_reset(false);
        }
        self.keep(false);
        if self.frame.is_multiple_of(60) {
            self.note_challenges();
        }
        ran
    }

    fn axes(&self) -> &'static [Axis] {
        const _: () = assert!(crate::AXES.len() <= AXES);
        &crate::AXES
    }

    fn rumbles(&self) -> bool {
        true
    }

    /// All of the way while a Rumble Pak's motor runs: it is on or off.
    fn rumble(&self, player: usize) -> f32 {
        if self.console.rumbles(player) { 1.0 } else { 0.0 }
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

    /// **The picture is one frame late** ([`Console::previous_picture`](n64emu_core::Console::previous_picture)): the GPU had a whole frame
    /// for it, so the console does not wait for it (`n64-bench/modern/PLAN.md`, part 5). It is the same picture that the frame before gave.
    fn draw(&mut self, rgba: &mut Vec<u8>) -> Result<(u32, u32), String> {
        let picture = self.console.previous_picture(&mut self.field)?;
        self.shape = shape(&picture);
        let of_frame = std::mem::replace(&mut self.picture_frame, self.frame);
        let (woven, size) = self.weaver.weave(picture, of_frame, &self.field);
        rgba.clear();
        rgba.extend_from_slice(woven);
        Ok(size)
    }

    /// **The picture is only what the VI shows** ([`Picture::whole`]), in a television's 4:3 dots, so its shape is that of the last
    /// picture.
    fn square(&self) -> f64 {
        self.shape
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

    /// Only the paks change while the game runs. The others wait for a reset.
    fn set(&mut self, setting: usize, value: i32) {
        if let Ok(value) = usize::try_from(value) {
            self.console.set(setting, value);
        }
        self.keep(true);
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
