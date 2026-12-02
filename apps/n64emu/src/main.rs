//! n64emu's standalone mode. **The app is forge's** (`forge-app`): this says what the Nintendo 64 is, and joins its core to it
//! through a thin layer ([`game`]).
//!
//! **What forge-app does not have yet is marked `GAP`** here and in `docs/status.md`, with what the N64 needs from it. This crate
//! does not work around it beyond what it has to, and changes nothing in forge.
#![forbid(unsafe_code)]

mod game;

use std::process::ExitCode;
use std::sync::OnceLock;

use forge_app::standalone::{self, Button, Emulator, Setting, Values};
use n64emu_core::{SETTINGS, graphics_devices};

const fn button(name: &'static str, pad: &'static str) -> Button {
    Button { name, pad }
}

/// **The controller as forge-app can have it.** Each is a bit of what is held, in this order ([`game::pad`] turns them into the
/// core's).
///
/// - A, B, Z, Start, L and R are where the core's [`BUTTONS`](n64emu_core::BUTTONS) say.
/// - **GAP (stick):** forge-app has no analog axes, so the stick is four buttons that push it all the way. They are `up`, `down`, `left`
///   and `right`, which forge gives the gamepad's left stick and D-pad, and the arrows and W A S D.
/// - **GAP (right stick):** the C buttons are on the right stick by position, which forge's gamepads do not have. They have I K J L on the
///   keyboard, and nothing on a gamepad until one is chosen in the Controls page.
/// - **GAP (16 buttons):** so the D-pad does not fit, and is four more keys of the keyboard ([`game::DPAD_KEYS`]).
pub static BUTTONS: [Button; 14] = [
    button("a", "south"),
    button("b", "west"),
    button("z", "l2"),
    button("start", "start"),
    button("stick_up", "up"),
    button("stick_down", "down"),
    button("stick_left", "left"),
    button("stick_right", "right"),
    button("l", "l1"),
    button("r", "r1"),
    button("c_up", "right_up"),
    button("c_down", "right_down"),
    button("c_left", "right_left"),
    button("c_right", "right_right"),
];

/// The names of the Vulkan devices, as the setting for the GPU lists them after its first value.
pub(crate) static DEVICES: OnceLock<Vec<String>> = OnceLock::new();

/// **How many of the core's settings are in the menu,** from the first: all but the paks of controllers 2 to 4. **GAP (16 rows):**
/// forge's menu has at most 16 rows, and 10 of them are forge's own. Only the first controller is plugged in for now (GAP: controllers), so
/// the others' paks would change nothing that a game sees. They keep the core's defaults.
pub(crate) const SHOWN: usize = 5;

/// The GPU's setting comes after the core's that are shown.
pub(crate) const GPU: usize = SHOWN;

/// What the GPU's setting has first. It is the default: a device of the CPU type.
const CPU: &str = "CPU (slow, the default)";

/// **The core's settings, as forge-app has them,** and the GPU after them. Their names in the file are the core's ids, and their values
/// the core's names for players. **GAP (run-time values):** forge-app takes them only as `'static` data, and the names of the
/// devices are known only when the app runs, so the list is made once at the start and kept for the whole run.
fn settings(devices: &[String]) -> Vec<Setting> {
    let leak = |names: Vec<&'static str>| -> &'static [&'static str] { names.leak() };
    let mut all: Vec<Setting> = SETTINGS[..SHOWN]
        .iter()
        .map(|setting| Setting {
            name: setting.id,
            label: setting.name,
            values: Values::Choice(leak(setting.values.iter().map(|value| value.1).collect())),
            default: setting.default as i32,
            at_reset: setting.restart,
        })
        .collect();
    let names = devices.iter().map(|name| &*name.clone().leak());
    all.push(Setting {
        name: "gpu",
        label: "GPU",
        values: Values::Choice(leak([CPU].into_iter().chain(names).collect())),
        default: 0,
        // The RDP is made on it
        at_reset: true,
    });
    all
}

const HELP: &str = "\
Keys: arrows or W A S D (the stick, pushed all the way), Z (A), C (B), Q (Z),
      1 (L), 2 (R), Enter (start), I J K L (C buttons), T G F H (D-pad)
Gamepad: left stick or D-pad (the stick, pushed all the way), bottom button (A),
      left button (B), left trigger (Z), shoulders (L and R), start.
      The C buttons have no gamepad button until one is chosen in Controls.
The GPU setting chooses the Vulkan device of the RDP. The first value, a device
that runs on the CPU, is the default.";

fn main() -> ExitCode {
    let devices = graphics_devices()
        .map(|all| all.into_iter().map(|device| device.name).collect())
        .unwrap_or_else(|why| {
            eprintln!("n64emu: no Vulkan devices are listed: {why}");
            Vec::new()
        });
    let emulator: &'static Emulator = Box::leak(Box::new(Emulator {
        name: "n64emu",
        version: env!("CARGO_PKG_VERSION"),
        commit: option_env!("EMUFORGE_BUILD_COMMIT"),
        files: &["z64", "n64", "v64"],
        buttons: &BUTTONS,
        settings: settings(&devices).leak(),
        help: HELP,
        load: |game, settings| Ok(Box::new(game::Game::load(game, settings)?)),
    }));
    let _ = DEVICES.set(devices);
    standalone::main(emulator)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_are_the_core_s_in_its_order_and_the_gpu_after_them() {
        let all = settings(&["A GPU".into()]);
        assert_eq!(all.len(), GPU + 1);
        assert_eq!(SETTINGS[SHOWN - 1].id, "pak1");
        for (setting, core) in all.iter().zip(&SETTINGS[..SHOWN]) {
            assert_eq!(
                (setting.name, setting.label, setting.at_reset),
                (core.id, core.name, core.restart)
            );
            let Values::Choice(names) = setting.values else { panic!("{}", core.id) };
            assert_eq!(names.len(), core.values.len());
            assert_eq!(setting.default, core.default as i32);
        }
        let Values::Choice(gpus) = all[GPU].values else { panic!("gpu") };
        assert_eq!(gpus, [CPU, "A GPU"]);
        assert_eq!((all[GPU].default, all[GPU].at_reset), (0, true));
        // forge's menu: Resume, its own 5, these, Controls, Save states, Reset and Quit, and at most 16 rows
        assert!(1 + 5 + all.len() + 4 <= 16);
    }
}
