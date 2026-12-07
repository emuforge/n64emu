//! n64emu's standalone mode. **The app is forge's** (`forge-app`): this says what the Nintendo 64 is, and joins its core to it
//! through a thin layer ([`game`]). It changes nothing in forge.
//!
//! It is a library so that Android can load it, and a front end with several cores can take it ([`core`]): the desktop's `main`
//! (`main.rs`) and Android's `android_main` start forge-app with the same.
#![deny(unsafe_code)]

mod game;

use std::sync::OnceLock;

use forge_app::standalone::{Axis, Button, Core, Emulator, Opens, Setting, Values};
use n64emu_core::{PLAYER_SETTINGS, SETTINGS, graphics_devices};

const fn button(name: &'static str, pad: &'static str) -> Button {
    Button { name, pad }
}

/// **The controller's buttons, in the order of the core's [`BUTTONS`](n64emu_core::BUTTONS),** so that what forge holds is the core's
/// bits as they are. Each is where the core's default says, in forge's names: the D-pad is the gamepad's D-pad and the arrows, and the C
/// buttons are the right stick's directions and I K J L.
pub static BUTTONS: [Button; 14] = [
    button("a", "south"),
    button("b", "west"),
    button("z", "l2"),
    button("start", "start"),
    button("up", "up"),
    button("down", "down"),
    button("left", "left"),
    button("right", "right"),
    button("l", "l1"),
    button("r", "r1"),
    button("c_up", "right_up"),
    button("c_down", "right_down"),
    button("c_left", "right_left"),
    button("c_right", "right_right"),
];

/// **How far a key pushes the stick:** 80 of the 127 of each way. n64brew's Joybus Protocol page gives each axis as a signed byte, "even
/// though a standard controller may not reach the full range". That a real stick reaches about 80 is from an agent's training, and was not
/// measured: **a guess.** In forge's units, where 256 is one of the N64's ([`game::stick`]).
pub(crate) const KEYS_PUSH: i16 = 80 * 256;

/// The stick: the gamepad's left stick, and W A S D.
pub static AXES: [Axis; 2] = [
    Axis { names: ["stick_left", "stick_right"], pad: "left_x", keys: KEYS_PUSH },
    Axis { names: ["stick_down", "stick_up"], pad: "left_y", keys: KEYS_PUSH },
];

/// The names of the Vulkan devices, as the setting for the GPU lists them after its first two values.
pub(crate) static DEVICES: OnceLock<Vec<String>> = OnceLock::new();

/// The device that `Automatic` takes: the first discrete GPU, or else the first integrated one, or else the first other one that does not
/// run on the CPU. Without any of these, the CPU's device.
pub(crate) static BEST: OnceLock<Option<String>> = OnceLock::new();

/// The emulator's name, which is also the name of forge-app's data folder for it.
pub(crate) const NAME: &str = "n64emu";

/// The GPU's setting comes first, then the render scale, and the core's after them ([`CORE`]).
pub(crate) const GPU: usize = 0;
/// The render scale: how many times the console's dots the RDP draws across and down, an extra beside the exact picture.
pub(crate) const SCALE: usize = 1;
/// Where the core's settings begin among the app's.
pub(crate) const CORE: usize = 2;

/// The render scales, by the setting's values.
pub(crate) const SCALES: [u32; 3] = [1, 2, 4];

/// What the GPU's setting has first, and its default: the best GPU there is ([`BEST`]).
const AUTOMATIC: &str = "Automatic";
/// What it has second: a device of the CPU type (llvmpipe). It is slow, and for machines without a GPU.
const CPU: &str = "CPU (slow)";

/// **The core's settings, as forge-app has them,** and the GPU after them. Their names in the file are the core's ids, and their values
/// the core's names for players. The devices are known only when the app runs, so the list is made once at the start and kept for the
/// whole run, as forge-app says.
fn settings(devices: &[String]) -> Vec<Setting> {
    let leak = |names: Vec<&'static str>| -> &'static [&'static str] { names.leak() };
    let core = SETTINGS[..PLAYER_SETTINGS].iter().map(|setting| Setting {
        name: setting.id,
        label: setting.name,
        values: Values::Choice(leak(setting.values.iter().map(|value| value.1).collect())),
        default: setting.default as i32,
        at_reset: setting.restart,
        on_controls: false,
        // A Controller Pak in every controller, or a Rumble Pak: only one at a time
        excludes: if setting.id == "pak" { "rumble" } else { "" },
    });
    let names = devices.iter().map(|name| &*name.clone().leak());
    let gpu = Setting {
        name: "gpu",
        label: "GPU",
        values: Values::Choice(leak([AUTOMATIC, CPU].into_iter().chain(names).collect())),
        default: 0,
        // The RDP is made on it
        at_reset: true,
        on_controls: false,
        excludes: "",
    };
    let scale = Setting {
        name: "render_scale",
        label: "Render scale",
        values: Values::Choice(&["1x", "2x", "4x"]),
        default: 0,
        // The RDP draws at the new scale from the next frame on
        at_reset: false,
        on_controls: false,
        excludes: "",
    };
    [gpu, scale].into_iter().chain(core).collect()
}

const HELP: &str = "\
Keys: W A S D (the stick), arrows (D-pad), Z (A), C (B), Q (Z), 1 (L), 2 (R),
      Enter (start), I J K L (C buttons), F9 (the console's reset button)
Gamepad: left stick (the stick), D-pad, bottom button (A), left button (B),
      left trigger (Z), shoulders (L and R), start, right stick (C buttons).
      A Rumble Pak rumbles the gamepad.
Controller Paks are the player's own, one for each port, whatever game is played.
The GPU setting chooses the Vulkan device of the RDP. Automatic, the default,
takes a discrete GPU, or else an integrated one, or else the CPU (slow).
Render scale draws the picture at 2 or 4 times the console's dots. The game sees
no difference: it changes only what is shown.";

/// **The core, as a front end takes it:** what it is, and that its games are files that are read whole. The first call lists the Vulkan
/// devices, for the GPU's setting ([`DEVICES`], [`BEST`]), and makes the [`Emulator`] with them; every call after it gives the same.
pub fn core() -> Core {
    static EMULATOR: OnceLock<Emulator> = OnceLock::new();
    let emulator = EMULATOR.get_or_init(|| {
        let all = graphics_devices().unwrap_or_else(|why| {
            // Before forge-app has its log, as the app is made with it
            eprintln!("n64emu: no Vulkan devices are listed: {why}");
            Vec::new()
        });
        let best = [2, 1]
            .iter()
            .find_map(|&kind| all.iter().find(|device| device.kind == kind))
            .or_else(|| all.iter().find(|device| !device.cpu))
            .map(|device| device.name.clone());
        let _ = BEST.set(best);
        // A device that runs on the CPU (llvmpipe) is listed once, as `CPU (slow)`, and not again by its name
        let devices: Vec<String> =
            all.into_iter().filter(|device| !device.cpu).map(|device| device.name).collect();
        let emulator = Emulator {
            name: NAME,
            version: env!("CARGO_PKG_VERSION"),
            commit: option_env!("EMUFORGE_BUILD_COMMIT"),
            files: &["z64", "n64", "v64"],
            buttons: &BUTTONS,
            settings: settings(&devices).leak(),
            own_screen: false,
            help: HELP,
            load: |game, start| Ok(Box::new(game::Game::load(game, start)?)),
        };
        let _ = DEVICES.set(devices);
        emulator
    });
    Core { emulator, opens: Opens::Files }
}

/// What the desktop knows the app by: its id, its icon and its desktop entry (forge-app's
/// `desktop`). A front end can show the icon too.
pub const DESKTOP: forge_app::desktop::App = forge_app::desktop::App {
    id: "n64emu",
    icon: Some(include_bytes!("../../../packaging/linux/n64emu.png")),
    entry: Some(include_str!("../../../packaging/linux/n64emu.desktop")),
};

/// Does all that the desktop app does.
#[cfg(not(target_os = "android"))]
pub fn main() -> std::process::ExitCode {
    forge_app::desktop::set(DESKTOP);
    forge_app::standalone::main(core().emulator)
}

/// Where Android starts the app (forge-app's NativeActivity). Without the `activity` feature, a front end that has several cores in one
/// library has its own.
#[cfg(all(target_os = "android", feature = "activity"))]
#[allow(unsafe_code, reason = "the activity finds the app by this name")]
#[unsafe(no_mangle)]
fn android_main(app: forge_app::standalone::AndroidApp) {
    forge_app::standalone::android_main(core().emulator, app);
}

#[cfg(test)]
mod tests {
    use n64emu_core::BUTTONS as CORE;

    use super::*;

    #[test]
    fn the_settings_are_the_gpu_and_then_the_core_s_in_its_order() {
        let all = settings(&["A GPU".into()]);
        assert_eq!(all.len(), crate::CORE + PLAYER_SETTINGS);
        for (setting, core) in all[crate::CORE..].iter().zip(&SETTINGS[..PLAYER_SETTINGS]) {
            assert_eq!(
                (setting.name, setting.label, setting.at_reset),
                (core.id, core.name, core.restart)
            );
            let Values::Choice(names) = setting.values else { panic!("{}", core.id) };
            assert_eq!(names.len(), core.values.len());
            assert_eq!(setting.default, core.default as i32);
        }
        let Values::Choice(gpus) = all[GPU].values else { panic!("gpu") };
        assert_eq!(gpus, [AUTOMATIC, CPU, "A GPU"]);
        assert_eq!((all[GPU].default, all[GPU].at_reset), (0, true));
        let Values::Choice(scales) = all[SCALE].values else { panic!("render scale") };
        assert_eq!((scales.len(), SCALES), (3, [1, 2, 4]));
        assert_eq!(
            (all[SCALE].name, all[SCALE].default, all[SCALE].at_reset),
            ("render_scale", 0, false)
        );
    }

    #[test]
    fn the_buttons_are_the_core_s_in_its_order_where_its_defaults_say() {
        assert_eq!(BUTTONS.len(), CORE.len());
        for (button, core) in BUTTONS.iter().zip(CORE) {
            assert_eq!(button.name, core.id);
            // The core names the right stick's directions by their axis, with up below zero as on most gamepads
            let pad = match core.default {
                "right_y-" => "right_up",
                "right_y+" => "right_down",
                "right_x-" => "right_left",
                "right_x+" => "right_right",
                other => other,
            };
            assert_eq!(button.pad, pad, "{}", core.id);
        }
    }
}
