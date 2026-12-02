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

const PAKS: &[(&str, &str)] =
    &[("none", "Nothing"), ("memory", "Controller Pak"), ("rumble", "Rumble Pak")];
const PAK: Setting = Setting {
    id: "",
    name: "",
    help: "What is plugged into this controller: a Rumble Pak rumbles, a Controller Pak keeps the saves of games that use one",
    values: PAKS,
    // A Rumble Pak, as most players want; a game that saves only to a Controller Pak needs one in its controller
    default: 2,
    restart: false,
};

/// Where some settings are, and where those of the four controllers' paks begin.
pub(crate) const REGION: usize = 0;
pub(crate) const MEMORY: usize = 1;
pub(crate) const SAVE: usize = 2;
pub(crate) const FIRST_PAK: usize = 3;
pub(crate) const CIC: usize = 7;
pub(crate) const OWN_START: usize = 8;
/// **How many of [`SETTINGS`] a player sees,** from the first: the rest are for developers (`n64emu-dev` sets them by their ids), and keep
/// their defaults in the app. The security chip is found from the game. Our own start is one: it is always used for 6105 games, whose own boot code cannot run here, and only a
/// developer compares a game's own boot code with it.
pub const PLAYER_SETTINGS: usize = CIC;

/// All settings, in their order. [`Console::set`](crate::Console::set) takes a place in this list.
pub const SETTINGS: &[Setting] = &[
    Setting {
        id: "region",
        name: "Region",
        help: "Which console it is. A game for another one can refuse to run",
        values: &[("auto", "As the game says"), ("ntsc", "NTSC"), ("pal", "PAL"), ("mpal", "MPAL")],
        default: 0,
        restart: true,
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
    Setting { id: "pak1", name: "Player 1", ..PAK },
    Setting { id: "pak2", name: "Player 2", ..PAK },
    Setting { id: "pak3", name: "Player 3", ..PAK },
    Setting { id: "pak4", name: "Player 4", ..PAK },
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
        let places =
            [REGION, MEMORY, SAVE, FIRST_PAK, CIC, OWN_START].map(|place| SETTINGS[place].id);
        assert_eq!(places, ["region", "memory", "save", "pak1", "cic", "own_start"]);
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
