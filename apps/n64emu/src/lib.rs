//! n64emu's standalone mode. **The app is forge's** (`forge-app`): this says what the Nintendo 64 is, and joins its core to it
//! through a thin layer ([`game`]). It changes nothing in forge.
//!
//! It is a library so that Android can load it, and a front end with several cores can take it ([`core`]): the desktop's `main`
//! (`main.rs`) and Android's `android_main` start forge-app with the same.
#![deny(unsafe_code)]

mod game;

use std::sync::OnceLock;

use forge_app::standalone::{Axis, Button, Core, Emulator, Opens, Setting, Values};
use n64emu_core::{SETTINGS, graphics_devices};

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

/// **How far a key pushes the stick:** full deflection (`i16::MAX`), scaled through the player's
/// `stick_range` setting (default `80` of `127`, matching a real N64 controller).
pub(crate) const KEYS_PUSH: i16 = i16::MAX;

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

/// Core setting indices in [`n64emu_core::SETTINGS`].
pub(crate) const CORE_MEMORY: usize = 1;
pub(crate) const CORE_REGION: usize = 2;
pub(crate) const CORE_SAVE: usize = 3;
pub(crate) const CORE_CIC: usize = 4;
pub(crate) const CORE_OWN_START: usize = 5;
pub(crate) const CORE_CPU_HLE: usize = 6;
pub(crate) const CORE_RSP_HLE: usize = 7;
pub(crate) const CORE_RDP_HLE: usize = 8;

/// Flat app setting indices ordered from most-used player settings down to rarer boot/cartridge
/// options.
pub(crate) const GPU: usize = 0;
/// The render scale: how many times the console's dots the RDP draws across and down, an extra beside the exact picture.
pub(crate) const SCALE: usize = 1;
/// CPU mode (Accurate / Fast HLE direct-RDRAM dynarec).
pub(crate) const CPU_HLE_IDX: usize = 2;
/// RSP mode (Accurate LLE / Fast HLE audio & graphics microcodes feeding RealRdp).
pub(crate) const RSP_HLE_IDX: usize = 3;
/// RDP mode (the exact pictures / pictures drawn with the GPU's triangle hardware).
pub(crate) const RDP_HLE_IDX: usize = 4;
/// Console memory size (8 MB Expansion Pak vs 4 MB).
pub(crate) const MEMORY_IDX: usize = 5;
/// Console TV region (Auto / NTSC / PAL / MPAL).
pub(crate) const REGION_IDX: usize = 6;

const AFTER_REGION: usize = 7;

/// VI display filter override (Authentic / Deblur / Unfiltered).
#[cfg(feature = "vi_filters")]
pub(crate) const VI_DEBLUR: usize = AFTER_REGION;
/// Interlaced deinterlacing mode (Weave / Bob).
#[cfg(feature = "vi_filters")]
pub(crate) const DEINTERLACE: usize = AFTER_REGION + 1;
const AFTER_VI: usize = AFTER_REGION + if cfg!(feature = "vi_filters") { 2 } else { 0 };

/// Post-process anti-aliasing (Off / FXAA).
#[cfg(feature = "aa")]
pub(crate) const AA: usize = AFTER_VI;
const AFTER_AA: usize = AFTER_VI + if cfg!(feature = "aa") { 1 } else { 0 };

/// 16:9 widescreen aspect framing toggle.
#[cfg(feature = "widescreen")]
pub(crate) const WIDESCREEN: usize = AFTER_AA;
const AFTER_WIDESCREEN: usize = AFTER_AA + if cfg!(feature = "widescreen") { 1 } else { 0 };

/// Overscan cropping preset.
#[cfg(feature = "overscan")]
pub(crate) const OVERSCAN: usize = AFTER_WIDESCREEN;
const AFTER_OVERSCAN: usize = AFTER_WIDESCREEN + if cfg!(feature = "overscan") { 1 } else { 0 };

/// R4300i counter factor override (Auto / 1 / 2 / 3 / 4).
#[cfg(feature = "speed")]
pub(crate) const COUNT_PER_OP: usize = AFTER_OVERSCAN;
const AFTER_SPEED: usize = AFTER_OVERSCAN + if cfg!(feature = "speed") { 1 } else { 0 };

/// High-resolution texture pack toggle (loads from companion files).
#[cfg(feature = "hd_textures")]
pub(crate) const HD_TEXTURES: usize = AFTER_SPEED;
const AFTER_HD_TEXTURES: usize = AFTER_SPEED + if cfg!(feature = "hd_textures") { 1 } else { 0 };

/// Analog stick inner deadzone percentage (`0..=35%`, default `15%`).
pub(crate) const STICK_DEADZONE: usize = AFTER_HD_TEXTURES;
/// Analog stick outer range cap (`60..=127`, default `80`).
pub(crate) const STICK_RANGE: usize = STICK_DEADZONE + 1;
/// Per-port controller pak choices (`None` / `Controller Pak` / `Rumble Pak`), shown on Controls.
pub(crate) const PAK_1: usize = STICK_RANGE + 1;
pub(crate) const PAK_2: usize = PAK_1 + 1;
pub(crate) const PAK_3: usize = PAK_2 + 1;
pub(crate) const PAK_4: usize = PAK_3 + 1;
/// Cartridge save type override.
pub(crate) const SAVE_IDX: usize = PAK_4 + 1;
/// Security chip (CIC) override.
pub(crate) const CIC_IDX: usize = SAVE_IDX + 1;
/// Boot code startup mode override.
pub(crate) const OWN_START_IDX: usize = CIC_IDX + 1;

/// Default analog stick deadzone percentage.
pub(crate) const DEFAULT_STICK_DEADZONE: i32 = 15;
/// Default analog stick range ceiling.
pub(crate) const DEFAULT_STICK_RANGE: i32 = 80;

/// The render scales, by the setting's values.
pub(crate) const SCALES: [u32; 3] = [1, 2, 4];

/// Per-port pak choices.
const PAK_CHOICES: &[&str] = &["None", "Controller Pak", "Rumble Pak"];

/// What the GPU's setting has first, and its default: the best GPU there is ([`BEST`]).
const AUTOMATIC: &str = "Automatic";
/// What it has second: a device of the CPU type (llvmpipe). It is slow, and for machines without a GPU.
const CPU: &str = "CPU (slow)";

/// Whether this host should default `CPU mode`, `RSP mode`, and `RDP mode` to `Fast (HLE)`.
///
/// Mobile devices (Android, iOS) and low-powered systems (hosts without a discrete Vulkan GPU, or
/// with at most four hardware threads) lack headroom for cycle-exact accurate emulation by default.
const fn prefer_hle(mobile: bool, has_discrete_gpu: bool, threads: usize) -> bool {
    mobile || !has_discrete_gpu || threads <= 4
}

/// **All app and core settings, as forge-app has them,** in a single flat list ordered from
/// most-used player options down to obscure cartridge/boot options. The devices are known only
/// when the app runs, so the list is made once at the start and kept for the whole run, as
/// forge-app says.
fn settings(devices: &[String], default_hle: bool) -> Vec<Setting> {
    let leak = |names: Vec<&'static str>| -> &'static [&'static str] { names.leak() };
    let from_core = |at: usize| -> Setting {
        let setting = &SETTINGS[at];
        Setting {
            name: setting.id,
            label: setting.name,
            values: Values::Choice(leak(setting.values.iter().map(|value| value.1).collect())),
            default: setting.default as i32,
            at_reset: setting.restart,
            on_controls: false,
            excludes: "",
            per_game: false,
        }
    };
    let hle_default = i32::from(default_hle);
    let from_core_default = |at: usize, default: i32| -> Setting {
        let mut setting = from_core(at);
        setting.default = default;
        setting
    };
    let names = devices.iter().map(|name| &*name.clone().leak());
    let mut all = Vec::with_capacity(OWN_START_IDX + 1);
    all.push(Setting {
        name: "gpu",
        label: "GPU",
        values: Values::Choice(leak([AUTOMATIC, CPU].into_iter().chain(names).collect())),
        default: 0,
        // The RDP is made on it
        at_reset: true,
        on_controls: false,
        excludes: "",
        per_game: false,
    });
    all.push(Setting {
        name: "render_scale",
        label: "Render scale",
        values: Values::Choice(&["1x", "2x", "4x"]),
        default: 0,
        // The RDP draws at the new scale from the next frame on
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });
    all.push(from_core_default(CORE_CPU_HLE, hle_default));
    all.push(from_core_default(CORE_RSP_HLE, hle_default));
    all.push(from_core_default(CORE_RDP_HLE, hle_default));
    all.push(from_core(CORE_MEMORY));
    all.push(from_core(CORE_REGION));

    #[cfg(feature = "vi_filters")]
    {
        all.push(Setting {
            name: "vi_deblur",
            label: "VI filter",
            values: Values::Choice(&["Authentic", "Deblur (No VI AA/Bilinear)", "Unfiltered"]),
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        });
        all.push(Setting {
            name: "deinterlace",
            label: "Deinterlace",
            values: Values::Choice(&["Weave", "Bob"]),
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        });
    }

    #[cfg(feature = "aa")]
    all.push(Setting {
        name: "aa",
        label: "Anti-aliasing",
        values: Values::Choice(&forge_extra_aa::POST_CHOICES),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });

    #[cfg(feature = "widescreen")]
    all.push(Setting {
        name: "widescreen",
        label: "Widescreen (16:9)",
        values: Values::Toggle,
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });

    #[cfg(feature = "overscan")]
    all.push(Setting {
        name: "overscan",
        label: "Overscan crop",
        values: Values::Choice(forge_extra_overscan::STANDARD_CHOICES),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });

    #[cfg(feature = "speed")]
    all.push(Setting {
        name: "count_per_op",
        label: "Counter factor",
        values: Values::Choice(&forge_extra_speed::COUNT_PER_OP_CHOICES),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });

    #[cfg(feature = "hd_textures")]
    all.push(Setting {
        name: n64emu_hd_textures::SETTING_NAME,
        label: n64emu_hd_textures::SETTING_LABEL,
        values: Values::Toggle,
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });

    all.push(Setting {
        name: "stick_deadzone",
        label: "Stick deadzone",
        values: Values::Range(0, 35, 5, "%"),
        default: DEFAULT_STICK_DEADZONE,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });
    all.push(Setting {
        name: "stick_range",
        label: "Stick range",
        values: Values::Range(60, 127, 5, ""),
        default: DEFAULT_STICK_RANGE,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    });

    for (name, label) in [
        ("pak_1", "Port 1 Pak"),
        ("pak_2", "Port 2 Pak"),
        ("pak_3", "Port 3 Pak"),
        ("pak_4", "Port 4 Pak"),
    ] {
        all.push(Setting {
            name,
            label,
            values: Values::Choice(PAK_CHOICES),
            default: 0,
            at_reset: false,
            on_controls: true,
            excludes: "",
            per_game: false,
        });
    }

    all.push(from_core(CORE_SAVE));
    all.push(from_core(CORE_CIC));
    all.push(from_core(CORE_OWN_START));
    all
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
        let has_discrete_gpu = all.iter().any(|device| device.kind == 2);
        let threads = std::thread::available_parallelism().map_or(0, std::num::NonZeroUsize::get);
        let default_hle = prefer_hle(
            cfg!(any(target_os = "android", target_os = "ios")),
            has_discrete_gpu,
            threads,
        );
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
            settings: settings(&devices, default_hle).leak(),
            own_screen: false,
            help: HELP,
            load: |game, start| Ok(game::Game::load(game, start)?),
        };
        let _ = DEVICES.set(devices);
        emulator
    });
    Core { emulator, opens: Opens::Files }
}

/// What the desktop knows the app by: its id, its icon and its desktop entry (forge-app's
/// `desktop`). A front end can show the icon too.
#[cfg(not(target_arch = "wasm32"))]
pub const DESKTOP: forge_app::desktop::App = forge_app::desktop::App {
    id: "n64emu",
    icon: Some(include_bytes!("../../../packaging/linux/n64emu.png")),
    entry: Some(include_str!("../../../packaging/linux/n64emu.desktop")),
};

/// Does all that the desktop app does.
#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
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
    fn the_settings_match_their_indices_and_defaults() {
        let all = settings(&["A GPU".into()], false);
        assert_eq!(all.len(), OWN_START_IDX + 1);

        let Values::Choice(gpus) = all[GPU].values else { panic!("gpu") };
        assert_eq!(gpus, [AUTOMATIC, CPU, "A GPU"]);
        assert_eq!((all[GPU].default, all[GPU].at_reset), (0, true));

        let Values::Choice(scales) = all[SCALE].values else { panic!("render scale") };
        assert_eq!((scales.len(), SCALES), (3, [1, 2, 4]));
        assert_eq!(
            (all[SCALE].name, all[SCALE].default, all[SCALE].at_reset),
            ("render_scale", 0, false)
        );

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
            let setting = &all[app_idx];
            let core = &SETTINGS[core_idx];
            assert_eq!(
                (setting.name, setting.label, setting.at_reset, setting.default),
                (core.id, core.name, core.restart, core.default as i32)
            );
            let Values::Choice(names) = setting.values else { panic!("{}", core.id) };
            assert_eq!(names.len(), core.values.len());
        }

        assert_eq!(
            (all[STICK_DEADZONE].name, all[STICK_DEADZONE].default),
            ("stick_deadzone", DEFAULT_STICK_DEADZONE)
        );
        assert_eq!(
            (all[STICK_RANGE].name, all[STICK_RANGE].default),
            ("stick_range", DEFAULT_STICK_RANGE)
        );
        for (idx, name) in [(PAK_1, "pak_1"), (PAK_2, "pak_2"), (PAK_3, "pak_3"), (PAK_4, "pak_4")]
        {
            assert_eq!((all[idx].name, all[idx].default, all[idx].on_controls), (name, 0, true));
        }

        #[cfg(feature = "vi_filters")]
        {
            assert_eq!((all[VI_DEBLUR].name, all[VI_DEBLUR].default), ("vi_deblur", 0));
            assert_eq!((all[DEINTERLACE].name, all[DEINTERLACE].default), ("deinterlace", 0));
        }
        #[cfg(feature = "aa")]
        assert_eq!((all[AA].name, all[AA].default), ("aa", 0));
        #[cfg(feature = "widescreen")]
        assert_eq!((all[WIDESCREEN].name, all[WIDESCREEN].default), ("widescreen", 0));
        #[cfg(feature = "overscan")]
        assert_eq!((all[OVERSCAN].name, all[OVERSCAN].default), ("overscan", 0));
        #[cfg(feature = "speed")]
        assert_eq!((all[COUNT_PER_OP].name, all[COUNT_PER_OP].default), ("count_per_op", 0));
        #[cfg(feature = "hd_textures")]
        assert_eq!((all[HD_TEXTURES].name, all[HD_TEXTURES].default), ("hd_textures", 0));

        let hle = settings(&["A GPU".into()], true);
        assert_eq!(hle[CPU_HLE_IDX].default, 1);
        assert_eq!(hle[RSP_HLE_IDX].default, 1);
        assert_eq!(hle[RDP_HLE_IDX].default, 1);
        assert_eq!(hle[MEMORY_IDX].default, SETTINGS[CORE_MEMORY].default as i32);
    }

    #[test]
    fn mobile_and_low_powered_hosts_default_to_fast_hle() {
        assert!(prefer_hle(true, true, 8), "mobile devices always default to HLE");
        assert!(prefer_hle(false, false, 16), "hosts without a discrete GPU default to HLE");
        assert!(prefer_hle(false, true, 4), "hosts with <= 4 threads default to HLE");
        assert!(
            !prefer_hle(false, true, 8),
            "desktops with a discrete GPU and > 4 threads stay on Accurate by default"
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
