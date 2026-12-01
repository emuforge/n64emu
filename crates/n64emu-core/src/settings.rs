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
    help: "What is plugged into this controller",
    values: PAKS,
    default: 0,
    restart: false,
};

/// Where the settings of the four controllers' paks begin.
pub(crate) const FIRST_PAK: usize = 2;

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
    Setting { id: "pak1", name: "Controller 1", ..PAK },
    Setting { id: "pak2", name: "Controller 2", ..PAK },
    Setting { id: "pak3", name: "Controller 3", ..PAK },
    Setting { id: "pak4", name: "Controller 4", ..PAK },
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
        assert_eq!(SETTINGS[FIRST_PAK].id, "pak1");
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
