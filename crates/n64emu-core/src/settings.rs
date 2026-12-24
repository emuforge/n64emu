//! The console's settings and its controller, as data. Every mode makes its menus and options from them.

/// One of the console's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    /// What it is called in files and by programs. It never changes.
    pub id: &'static str,
    /// What a player reads.
    pub name: &'static str,
    /// What it does, for a player.
    pub help: &'static str,
    /// Its values: what each is called in files, and what a player reads.
    pub values: &'static [(&'static str, &'static str)],
    /// Which of them it has at first.
    pub default: usize,
    /// A change waits until the game is started again.
    pub restart: bool,
}

/// Where the settings are.
pub(crate) const PAK: usize = 0;
pub(crate) const MEMORY: usize = 1;
pub(crate) const REGION: usize = 2;
pub(crate) const SAVE: usize = 3;
pub(crate) const CIC: usize = 4;
pub(crate) const OWN_START: usize = 5;
pub(crate) const CPU_HLE: usize = 6;
pub(crate) const RSP_HLE: usize = 7;
pub(crate) const RDP_HLE: usize = 8;
/// **How many of [`SETTINGS`] a player sees,** from the first: all settings are exposed in the
/// flat settings list, ordered from the most-used player options down to the rarer cartridge and
/// boot options.
pub const PLAYER_SETTINGS: usize = SETTINGS.len();

/// All settings, in their order. [`Console::set`](crate::Console::set) takes a place in this list.
pub const SETTINGS: &[Setting] = &[
    Setting {
        id: "pak",
        name: "Pak",
        help: "A Controller Pak in every controller, for games that save to one. It turns Rumble off, and Rumble turns it off",
        values: &[("off", "Off"), ("on", "On")],
        default: 0,
        restart: false,
    },
    Setting {
        id: "memory",
        name: "Memory",
        help: "With the Expansion Pak, the console has 8 MB",
        values: &[("8mb", "8 MB (Expansion Pak)"), ("4mb", "4 MB")],
        default: 0,
        restart: true,
    },
    Setting {
        id: "region",
        name: "Region",
        help: "Which console it is. A game for another one can refuse to run",
        values: &[("auto", "As the game says"), ("ntsc", "NTSC"), ("pal", "PAL"), ("mpal", "MPAL")],
        default: 0,
        restart: true,
    },
    Setting {
        id: "save",
        name: "Cartridge saves to",
        help: "What the cartridge has. If a game cannot save or says that something is missing, choose what it needs",
        values: &[
            ("auto", "As the game shows"),
            ("none", "Nothing"),
            ("eeprom4k", "EEPROM, 4 Kbit"),
            ("eeprom16k", "EEPROM, 16 Kbit"),
            ("sram", "SRAM"),
            ("flash", "FlashRAM"),
        ],
        default: 0,
        restart: true,
    },
    Setting {
        id: "cic",
        name: "Security chip",
        help: "Which chip the cartridge has. If it is found out, the first start can take longer",
        values: &[
            ("auto", "Find it out"),
            ("6102", "6102 or 7101"),
            ("6103", "6103 or 7103"),
            ("6105", "6105 or 7105"),
            ("6106", "6106 or 7106"),
            ("6101", "6101"),
            ("7102", "7102"),
        ],
        default: 0,
        restart: true,
    },
    Setting {
        id: "own_start",
        name: "Start the game",
        help: "Games with a 6105 chip cannot run their own boot code here, so n64emu does what it leaves itself",
        values: &[
            ("off", "Always with its own boot code"),
            ("6105", "Our own start for 6105 games"),
            ("always", "Our own start always (for developers)"),
        ],
        default: 1,
        restart: true,
    },
    Setting {
        id: "cpu_hle",
        name: "CPU mode",
        help: "Fast direct-RDRAM dynarec and coarse RCP sync for lower CPU use, trading away cycle-exact cache timing",
        values: &[("off", "Accurate"), ("on", "Fast (HLE)")],
        default: 0,
        restart: false,
    },
    Setting {
        id: "rsp_hle",
        name: "RSP mode",
        help: "High-level emulation of standard audio and graphics RSP microcodes feeding RealRdp, with automatic LLE fallback",
        values: &[("off", "Accurate"), ("on", "Fast (HLE)")],
        default: 0,
        restart: false,
    },
    Setting {
        id: "rdp_hle",
        name: "RDP mode",
        help: "Draws the picture with the GPU's triangle hardware, for GPUs that are too slow for a large render scale. It looks cleaner, and less like the console",
        values: &[("off", "Accurate"), ("on", "Fast (HLE)")],
        default: 0,
        restart: false,
    },
];

/// A button of the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Button {
    /// What it is called in files and by programs.
    pub id: &'static str,
    /// What a player reads.
    pub name: &'static str,
    /// Where it is on the standard pad by default. A name that ends with `-` or `+` is one direction of a stick.
    pub default: &'static str,
}

const fn button(id: &'static str, name: &'static str, default: &'static str) -> Button {
    Button { id, name, default }
}

/// All buttons of the controller, in the order of the bits of [`Pad::buttons`](crate::Pad::buttons).
///
/// **The defaults go by position.** A is below and to the right of B, so they are `south` and `west`. The four C
/// buttons are where the right stick is. Z is behind the middle, where a finger is when the other hand has the stick, so it is
/// `l2`. `select` is nothing.
pub const BUTTONS: &[Button] = &[
    button("a", "A", "south"),
    button("b", "B", "west"),
    button("z", "Z", "l2"),
    button("start", "Start", "start"),
    button("up", "D-pad up", "up"),
    button("down", "D-pad down", "down"),
    button("left", "D-pad left", "left"),
    button("right", "D-pad right", "right"),
    button("l", "L", "l1"),
    button("r", "R", "r1"),
    button("c_up", "C up", "right_y-"),
    button("c_down", "C down", "right_y+"),
    button("c_left", "C left", "right_x-"),
    button("c_right", "C right", "right_x+"),
];

/// The stick's two axes, in the same way.
pub const STICK: [Button; 2] =
    [button("stick_x", "Stick, across", "left_x"), button("stick_y", "Stick, up", "left_y")];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_setting_has_its_own_id_and_a_default_that_it_has() {
        for (at, setting) in SETTINGS.iter().enumerate() {
            assert!(setting.default < setting.values.len(), "{}", setting.id);
            assert!(SETTINGS[..at].iter().all(|other| other.id != setting.id), "{}", setting.id);
        }
        let places = [PAK, MEMORY, REGION, SAVE, CIC, OWN_START, CPU_HLE, RSP_HLE, RDP_HLE]
            .map(|place| SETTINGS[place].id);
        assert_eq!(
            places,
            [
                "pak",
                "memory",
                "region",
                "save",
                "cic",
                "own_start",
                "cpu_hle",
                "rsp_hle",
                "rdp_hle"
            ]
        );
        assert_eq!(PLAYER_SETTINGS, SETTINGS.len());
    }

    #[test]
    fn each_button_has_its_own_place_on_the_standard_pad_and_a_bit() {
        assert!(BUTTONS.len() <= 16);
        for (at, button) in BUTTONS.iter().enumerate() {
            let same = |other: &Button| other.default == button.default || other.id == button.id;
            assert!(!BUTTONS[..at].iter().any(same), "{}", button.id);
        }
    }
}
