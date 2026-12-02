//! **The thin layer between n64emu's core and forge-app.** It turns what is held into the console's controller, the core's settings into
//! [`Options`], its saves into one file, and its fields into whole pictures ([`Weaver`]). It decides nothing about the console.
//!
//! Where forge-app's interface does not fit the core, it is marked `GAP`, with what is done until forge has it:
//!
//! - **GAP (saves before the start):** the core takes its saves when it is made, as the security chip that a trial found is kept in them,
//!   and forge gives them after `load`. So the console is made when they come ([`Game::load_battery`]), or when it is first used.
//! - **GAP (player's saves):** Controller Paks are kept in the game's save, with the cartridge's.
//! - **GAP (`&self` pictures, failures):** the core's picture needs `&mut`, so the console is in a `RefCell`. A frame, picture or state that
//!   fails cannot be said to forge: it is logged, and the console stops ([`Game::save_state`] says what a state is then).
//! - **GAP (rumble, controllers, reset button):** the core says when a Rumble Pak's motor runs, which goes nowhere. Only the first
//!   controller is plugged in. forge's reset turns the console off and on.

use std::cell::RefCell;

use forge_app::clock::local_time;
use forge_app::files::game_id;
use forge_app::standalone::{Console as App, PLAYERS};
use forge_state::{StateIo, Stateful};
use n64_cart::Rom;
use n64emu_core::{Console, LocalTime, Options, Pad, SETTINGS, SOUND_RATE, Weaver};

use crate::{DEVICES, GPU, SHOWN};

/// **How far the stick is pushed when a button pushes it,** for each axis. n64brew's Joybus Protocol page gives each axis as a signed byte,
/// "even though a standard controller may not reach the full range". That a real stick reaches about 80 is from an agent's training, and was
/// not measured: a guess, until forge has axes (GAP).
pub(crate) const PUSHED: i8 = 80;

/// The keys of the D-pad, up, down, left and right. **GAP (16 buttons):** they are not in the Controls page.
pub(crate) const DPAD_KEYS: [&str; 4] = ["KeyT", "KeyG", "KeyF", "KeyH"];

/// The core's controller from what forge holds for one player ([`crate::BUTTONS`]' order), and the D-pad's keys (bits 0 to 3).
pub(crate) fn pad(held: u16, dpad: u16) -> Pad {
    // A, B, Z and Start are the core's first four, and L, R and the C buttons its 8 to 13, as here
    let buttons = held & 0x000F | held & 0x3F00 | (dpad & 0xF) << 4;
    let axis = |less: u16, more: u16| match (held & less != 0, held & more != 0) {
        (true, false) => -PUSHED,
        (false, true) => PUSHED,
        _ => 0,
    };
    Pad { buttons, x: axis(1 << 6, 1 << 7), y: axis(1 << 5, 1 << 4) }
}

/// What the app keeps for a game: the core's save, and the Controller Pak of each port that ever had one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Kept {
    battery: Vec<u8>,
    paks: [Option<Vec<u8>>; 4],
}

impl Stateful for Kept {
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

impl Kept {
    fn write(mut self) -> Vec<u8> {
        let mut io = StateIo::save();
        self.state(&mut io);
        io.into_bytes()
    }

    fn read(bytes: &[u8]) -> Result<Self, String> {
        if forge_state::check(bytes)? != [*b"N64S"] {
            return Err("this is not a save of n64emu's app".into());
        }
        let mut kept = Self::default();
        let mut io = StateIo::load(bytes.to_vec());
        kept.state(&mut io);
        io.failed().map_or(Ok(kept), |why| Err(why.into()))
    }
}

/// The picture, and what makes whole pictures of fields.
#[derive(Default)]
struct Shown {
    field: Vec<u8>,
    weaver: Weaver,
}

/// A game in the console, as forge-app has it.
pub(crate) struct Game {
    file: Vec<u8>,
    /// The game's data in the console's byte order. Its id is made from it.
    data: Vec<u8>,
    options: Options,
    console: RefCell<Option<Console>>,
    /// Why the console stopped. Then it runs no frames until a state is loaded.
    failed: RefCell<Option<String>>,
    /// What [`App::battery`] gives, and the numbers of changes that it is from.
    kept: Vec<u8>,
    changes: Option<(u64, [u64; 4])>,
    /// The last state that was good, so that one can always be given ([`Game::save_state`]).
    last_good: RefCell<Vec<u8>>,
    shown: RefCell<Shown>,
    sound: Vec<i16>,
    frame: u64,
    dpad: u16,
}

impl Game {
    /// Reads the game, and makes nothing yet (GAP: saves before the start).
    pub(crate) fn load(file: &[u8], settings: &[i32]) -> Result<Self, String> {
        let data = Rom::from_file(file.to_vec()).map_err(|why| why.0)?.data().to_vec();
        let mut options = Options { game: game_id(&data), ..Options::default() };
        for (at, value) in options.settings.iter_mut().enumerate().take(SHOWN) {
            *value = settings
                .get(at)
                .and_then(|&value| usize::try_from(value).ok())
                .unwrap_or(SETTINGS[at].default);
        }
        let gpu = settings.get(GPU).and_then(|&value| usize::try_from(value).ok()?.checked_sub(1));
        options.graphics.device = gpu.and_then(|at| DEVICES.get()?.get(at).cloned());
        // The player's time, which only a cartridge with a clock uses
        options.power_on.time = Some(LocalTime(local_time().try_into().unwrap_or(i64::MAX)));
        Ok(Self {
            file: file.to_vec(),
            data,
            options,
            console: RefCell::new(None),
            failed: RefCell::new(None),
            kept: Kept::default().write(),
            changes: None,
            last_good: RefCell::new(Vec::new()),
            shown: RefCell::default(),
            sound: Vec::new(),
            frame: 0,
            dpad: 0,
        })
    }

    /// Makes the console, if it is not there and nothing stopped it. Its first state is the last good one.
    fn make(&self) -> Result<(), String> {
        if self.console.borrow().is_some() {
            return Ok(());
        }
        if let Some(why) = self.failed.borrow().clone() {
            return Err(why);
        }
        let made = Console::new(&self.file, &self.options).map_err(|why| why.to_string());
        let made = made.and_then(|mut console| {
            let state = console.save_state()?;
            Ok((console, state))
        });
        match made {
            Ok((console, state)) => {
                let (cic, by) = console.cic();
                log::info!(target: "core", "security chip {} ({by:?})", cic.name(console.region().into()));
                *self.last_good.borrow_mut() = state;
                *self.console.borrow_mut() = Some(console);
                Ok(())
            }
            Err(why) => Err(self.stop(why)),
        }
    }

    /// The console stops, and the player is told in the log. **GAP (failures):** forge-app has no way to show it.
    fn stop(&self, why: String) -> String {
        log::error!(target: "core", "the console stopped: {why}");
        self.failed.borrow_mut().get_or_insert(why).clone()
    }

    /// Brings [`App::battery`] up to date, when a number of changes says that it has to be.
    fn keep(&mut self, always: bool) {
        let console = self.console.get_mut();
        let Some(console) = console else { return };
        let changes =
            (console.battery_changes(), [0, 1, 2, 3].map(|port| console.pak_changes(port)));
        if always || self.changes != Some(changes) {
            let paks = [0, 1, 2, 3].map(|port| console.pak(port).map(<[u8]>::to_vec));
            self.kept = Kept { battery: console.battery(), paks }.write();
            self.changes = Some(changes);
        }
    }

    fn running(&mut self) -> Option<&mut Console> {
        if self.failed.get_mut().is_some() || self.make().is_err() {
            return None;
        }
        self.console.get_mut().as_mut()
    }
}

impl App for Game {
    fn data(&self) -> Vec<u8> {
        self.data.clone()
    }

    fn about(&self) -> (&'static str, String) {
        let console = self.console.borrow();
        let Some(console) = console.as_ref() else { return ("Region", "Not started".into()) };
        let (cic, by) = console.cic();
        let chip = match by {
            n64emu_core::ChosenBy::Nobody => "no chip started it".into(),
            _ => format!("chip {}", cic.name(console.region().into())),
        };
        ("Region", format!("{:?}, {chip}", console.region()))
    }

    fn run_frame(&mut self, held: [u16; PLAYERS]) {
        let dpad = self.dpad;
        let pads = std::array::from_fn(|port| pad(held[port], if port == 0 { dpad } else { 0 }));
        if self.running().is_none() {
            return;
        }
        let Some(console) = self.console.get_mut() else { return };
        let ran = console.run_frame(pads, true);
        self.sound.clear();
        self.sound.extend_from_slice(console.sound());
        self.frame += 1;
        if let Err(why) = ran {
            self.stop(why);
        }
        self.keep(false);
    }

    fn keys(&self) -> &'static [&'static str] {
        &DPAD_KEYS
    }

    fn set_keys(&mut self, held: u128) {
        self.dpad = (held & 0xF) as u16;
    }

    fn picture(&self, rgba: &mut Vec<u8>) -> (u32, u32) {
        let made = self.make();
        let mut console = self.console.borrow_mut();
        let mut shown = self.shown.borrow_mut();
        let Shown { field, weaver } = &mut *shown;
        let picture = match (made, console.as_mut()) {
            (Ok(()), Some(console)) if self.failed.borrow().is_none() => console.picture(field),
            _ => Err(String::new()),
        };
        match picture {
            Ok(picture) => {
                let (woven, size) = weaver.weave(picture, self.frame, field);
                rgba.clear();
                rgba.extend_from_slice(woven);
                size
            }
            Err(why) => {
                if !why.is_empty() {
                    self.stop(why);
                }
                black(rgba)
            }
        }
    }

    /// The picture is the television's whole active area, which is 4:3.
    fn square(&self) -> f64 {
        4.0 / 3.0
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        f64::from(SOUND_RATE)
    }

    fn frame_rate(&self) -> f64 {
        let (frames, seconds) = self.console.borrow().as_ref().map_or((60, 1), Console::frame_rate);
        frames as f64 / seconds.max(1) as f64
    }

    /// Only the paks change while the game runs. The others wait for a reset.
    fn set(&mut self, setting: usize, value: i32) {
        let Ok(value) = usize::try_from(value) else { return };
        if setting >= SHOWN {
            return;
        }
        if let Some(stored) = self.options.settings.get_mut(setting) {
            *stored = value;
        }
        if let Some(console) = self.running() {
            console.set(setting, value);
        }
        self.keep(true);
    }

    /// **When the console has stopped, or its state cannot be made, this is the last good state** (the last that was saved or loaded,
    /// or the one from when it was made), which forge then keeps in the slot. **GAP (failures):** forge-app cannot be told that there is
    /// none, and writes what it gets over the slot. A state that works is better there than nothing that loads, so no slot is left with
    /// something that breaks the console.
    fn save_state(&mut self) -> Vec<u8> {
        let made = self.running().map(Console::save_state);
        match made {
            Some(Ok(state)) => {
                self.last_good.get_mut().clone_from(&state);
                state
            }
            Some(Err(why)) => {
                self.stop(why);
                log::warn!(target: "state", "the console stopped, so the last good state is saved");
                self.last_good.get_mut().clone()
            }
            None => {
                log::warn!(target: "state", "the console stopped, so the last good state is saved");
                self.last_good.get_mut().clone()
            }
        }
    }

    /// **What the state replaced of the saves ([`Loaded`](n64emu_core::Loaded)) is in what [`App::battery`] gave before,** and that differs
    /// from what it gives now, so forge copies it beside the save. That is also so for a Controller Pak that the state took out, which the
    /// core then no longer has. A console that had stopped goes on from a state.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        if self.console.get_mut().is_none() {
            self.failed.get_mut().take();
            self.make()?;
        }
        let Some(console) = self.console.get_mut() else {
            return Err("there is no console".into());
        };
        let loaded = console.load_state(state)?;
        let replaced =
            loaded.battery_before.is_some() || loaded.paks_before.iter().any(Option::is_some);
        let before = self.kept.clone();
        self.failed.get_mut().take();
        self.shown.get_mut().weaver.forget();
        self.last_good.get_mut().clear();
        self.last_good.get_mut().extend_from_slice(state);
        self.keep(true);
        if replaced && before == self.kept {
            log::error!(target: "state", "the state replaced saves, and forge will not copy them");
        } else if replaced {
            log::info!(target: "state", "the state has other saves: those from before are copied beside the save");
        }
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        Some(&self.kept)
    }

    /// The console is made now, with them. One that cannot be read is said, and forge keeps the file as it is.
    fn load_battery(&mut self, kept: &[u8]) -> bool {
        let Ok(Kept { battery, paks }) = Kept::read(kept) else { return false };
        self.options.battery = (!battery.is_empty()).then_some(battery);
        self.options.paks = paks;
        *self.console.get_mut() = None;
        match Console::new(&self.file, &self.options) {
            Err(n64emu_core::StartError::Save(why)) => {
                log::warn!(target: "app", "the save cannot be read: {why}");
                false
            }
            Err(why) => {
                self.stop(why.to_string());
                true
            }
            Ok(mut console) => {
                let (cic, by) = console.cic();
                log::info!(target: "core", "security chip {} ({by:?})", cic.name(console.region().into()));
                match console.save_state() {
                    Ok(state) => *self.last_good.get_mut() = state,
                    Err(why) => {
                        self.stop(why);
                    }
                }
                *self.console.get_mut() = Some(console);
                self.keep(true);
                true
            }
        }
    }
}

/// What is shown when there is no picture: black, as the core's own.
fn black(rgba: &mut Vec<u8>) -> (u32, u32) {
    let (width, height) = (640, 240);
    rgba.clear();
    rgba.resize(width * height * 4, 0);
    rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|dot| dot[3] = 0xFF);
    (width as u32, height as u32)
}

#[cfg(test)]
mod tests;
