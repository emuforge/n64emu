//! The console as a front end sees it.

use crate::{
    Counter, LocalTime, Pad, Pak, Picture, PowerOn, Region, SETTINGS, Stops, joined,
    machine::Machine, settings::FIRST_PAK,
};

/// Which GPU the RDP uses. It is opened when the console is made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Graphics {
    /// The name of a Vulkan device, or a part of it. Without one, the RDP's crate chooses.
    pub device: Option<String>,
}

/// How a console is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// A value for each of [`SETTINGS`]. One that it does not have is the default.
    pub settings: Vec<usize>,
    /// What else has to be the same for two runs to be the same.
    pub power_on: PowerOn,
    /// Which GPU it uses. It changes nothing that comes out.
    pub graphics: Graphics,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            settings: SETTINGS.iter().map(|setting| setting.default).collect(),
            power_on: PowerOn::default(),
            graphics: Graphics::default(),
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
        [None, Some(Region::Ntsc), Some(Region::Pal), Some(Region::Mpal)][self.value(0)]
    }

    /// How many bytes of memory it has.
    pub(crate) fn memory(&self) -> u32 {
        [8 << 20, 4 << 20][self.value(1)]
    }
}

/// What [`Console::load_state`] did to what batteries keep.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "the save from before the state can be in it, and is nowhere else"]
pub struct Loaded {
    /// **What [`Console::battery`] gave before the state was loaded, when the state changed it.** The front end
    /// keeps a copy of this before it writes the new one over the old one.
    pub battery_before: Option<Vec<u8>>,
}

/// A Nintendo 64 with a game in it.
pub struct Console {
    machine: Machine<joined::Joined>,
    /// The player's time when it was turned on.
    time: LocalTime,
}

impl Console {
    /// Turns a console on with a game, whose file can have any of the usual orders of its bytes. The first controller is
    /// plugged in.
    ///
    /// # Errors
    /// Why it cannot be started, in words for the player.
    #[allow(unreachable_code)] // until all parts are there: `joined::Missing` has no value
    pub fn new(game: &[u8], options: &Options) -> Result<Self, String> {
        let set = joined::set(game, options)?;
        let mut new = Self { machine: Machine::new(set), time: options.power_on.time };
        for port in 0..4 {
            new.plug(port, port == 0, pak(options.value(FIRST_PAK + port)));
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

    /// Presses the reset button, or lets it go. The game is warned first, and it starts again after the button was let go.
    pub fn press_reset(&mut self, pressed: bool) {
        self.machine.press_reset(pressed);
    }

    /// Plugs a controller into a port (0 to 3) with a pak, or takes it out.
    pub fn plug(&mut self, port: usize, plugged: bool, pak: Pak) {
        self.machine.plug(port, plugged, pak);
    }

    /// Whether the controller in this port rumbles now.
    #[must_use]
    pub fn rumbles(&self, port: usize) -> bool {
        self.machine.rumbles(port)
    }

    /// Changes one of [`SETTINGS`], by its place in the list, while the game runs. It says whether it did: those that
    /// need a restart only count in [`Options`], and so do values that the setting does not have. A pak also plugs in its controller.
    pub fn set(&mut self, setting: usize, value: usize) -> bool {
        let Some(of) = SETTINGS.get(setting) else { return false };
        let changes = !of.restart && value < of.values.len();
        if changes && (FIRST_PAK..FIRST_PAK + 4).contains(&setting) {
            self.plug(setting - FIRST_PAK, true, pak(value));
        }
        changes
    }

    /// What has to be kept when the console is off: the cartridge's save, its clock, and Controller Paks. `time` is the player's
    /// time now, which a clock needs when it is turned on again.
    #[must_use]
    pub fn battery(&self, time: LocalTime) -> Vec<u8> {
        self.machine.battery(time)
    }

    /// A number that changes when [`Console::battery`] has changed, but for the clock's time.
    #[must_use]
    pub fn battery_changes(&self) -> u64 {
        self.machine.battery_changes()
    }

    /// Puts back what [`Console::battery`] gave. **It comes right after [`Console::new`],** and nowhere else.
    ///
    /// # Errors
    /// Why it cannot be used. Then nothing changed.
    pub fn load_battery(&mut self, kept: &[u8]) -> Result<(), String> {
        self.machine.load_battery(kept)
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
    /// Why it cannot be used. Then nothing changed, unless the GPU failed: then the console does not run any more.
    pub fn load_state(&mut self, state: &[u8]) -> Result<Loaded, String> {
        self.machine.load_state_with_battery(state, self.time)
    }

    /// The main memory, for tools.
    pub fn memory(&mut self) -> &[u8] {
        self.machine.memory()
    }

    /// How often the processor had to stop, and for what. It is for work on speed, and starts at 0 with the console.
    #[must_use]
    pub fn stops(&self) -> &[Stops] {
        self.machine.stops()
    }

    /// How often the cartridge and the PIF were used in ways whose meaning is not clear.
    #[must_use]
    pub fn counters(&self) -> Vec<Counter> {
        self.machine.counters()
    }
}

/// The pak that a setting's value is.
fn pak(value: usize) -> Pak {
    [Pak::None, Pak::Memory, Pak::Rumble].get(value).copied().unwrap_or_default()
}

/// What is shown when there is no picture.
pub(crate) fn black(region: Region, rgba: &mut Vec<u8>) -> Picture {
    let (width, height) = (640, if region == Region::Pal { 288 } else { 240 });
    rgba.clear();
    rgba.resize(width as usize * height as usize * 4, 0);
    rgba.chunks_exact_mut(4).for_each(|dot| dot[3] = 0xFF);
    Picture { width, height, field: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_a_setting_does_not_have_is_its_default() {
        let mut options = Options::default();
        assert_eq!((options.region(), options.memory()), (None, 8 << 20));
        options.settings = vec![2, 1];
        assert_eq!((options.region(), options.memory()), (Some(Region::Pal), 4 << 20));
        options.settings = vec![9, 9];
        assert_eq!((options.region(), options.memory()), (None, 8 << 20));
        assert_eq!(options.value(99), 0);
    }

    #[test]
    fn no_picture_is_black_in_the_size_of_the_region_each_time() {
        let mut rgba = vec![9; 5];
        assert_eq!(black(Region::Pal, &mut rgba).height, 288);
        assert_eq!(black(Region::Ntsc, &mut rgba).height, 240);
        assert_eq!(rgba.len(), 640 * 240 * 4);
        assert!(rgba.chunks(4).all(|dot| dot == [0, 0, 0, 0xFF]));
    }

    #[test]
    fn a_console_cannot_be_made_until_all_parts_are_there() {
        assert!(Console::new(&[], &Options::default()).is_err());
    }
}
