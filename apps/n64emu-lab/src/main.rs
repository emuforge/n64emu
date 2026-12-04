//! The n64emu compatibility lab: forge's lab of stepped consoles (`forge-sweep`), with what it needs to know of the Nintendo 64.
//!
//! ```text
//! n64emu-lab help
//! n64emu-lab identify GAME|FOLDER...
//! n64emu-lab sweep GAME|FOLDER... --jobs N
//! ```
//!
//! - **A game is known by the SHA-1 of its data in the console's byte order,** whatever the order of its file, so a `.z64`, `.v64` and `.n64` of
//!   the same game are one release. `games.tsv` has the releases that it runs. **It is empty** until it is made from the owner's files.
//! - Each game runs in its own process, without saves, with 8 MiB, the region that the game says, and the security chip that a trial finds.
//! - **The RDP runs on the machine's GPU:** a discrete one first, then an integrated one, and a device of the CPU type (llvmpipe) only
//!   when there is neither, as a sweep on the CPU takes many times as long. Whoever runs it sets `MESA_SHADER_CACHE_DIR`, so that
//!   Mesa's cache is the lab's own.
//! - **Pictures are 4:3,** as a television shows them: the core's field of 240 rows (288 on PAL) is made 480 rows high.
//! - **Pictures are 4:3,** as a television shows them: the core's field of 240 rows (288 on PAL) is made 480 rows high.
//! - Directions are the stick, pushed as far as the app pushes it, and the D-pad, together.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::path::Path;
use std::process::ExitCode;

use forge_app::files;
use forge_sweep::{Buttons, Lab, Machine, NotStarted, Picture};
use n64_cart::Rom;
use n64emu_core::{BUTTONS, Console as N64, Options, Pad};

/// The ends of the names of games' files.
const GAMES: &[&str] = &["z64", "n64", "v64"];

/// How far a direction pushes the stick: the app's value, a guess (`apps/n64emu`).
const PUSHED: i8 = 80;

static LAB: Lab = Lab {
    emulator: "n64emu",
    system: "n64",
    commit: env!("LAB_COMMIT"),
    games: include_str!("../games.tsv"),
    kinds: GAMES,
    identify,
    start,
};

/// The game's data in the console's order.
fn data(path: &Path) -> Result<Vec<u8>, String> {
    let file = files::read_game(path, GAMES)?;
    Ok(Rom::from_file(file).map_err(|why| why.0)?.data().to_vec())
}

fn identify(path: &Path) -> Result<String, String> {
    Ok(files::game_id(&data(path)?))
}

fn start(path: &Path) -> Result<Box<dyn Machine>, NotStarted> {
    let data = data(path).map_err(|_| NotStarted::File)?;
    let mut options = Options { game: files::game_id(&data), ..Options::default() };
    options.graphics.device = gpu();
    let console = N64::new(&data, &options).map_err(|why| NotStarted::Game(why.to_string()))?;
    Ok(Box::new(Console(RefCell::new(console))))
}

/// The name of the device that the RDP runs on: a discrete GPU, else an integrated one. None means the core's own choice, a device of
/// the CPU type.
fn gpu() -> Option<String> {
    let all = n64emu_core::graphics_devices().ok()?;
    [2, 1]
        .iter()
        .find_map(|kind| all.iter().find(|device| device.kind == *kind))
        .map(|device| device.name.clone())
}

/// The picture at the shape that a television shows, 4:3, by repeating or leaving out rows. The core gives one field: 640 dots by 240 rows
/// (288 on PAL), so as it is, it would be half as high as it should be.
fn four_by_three(width: usize, height: usize, rgb: &[u8]) -> Picture {
    let rows = width * 3 / 4;
    if width == 0 || height == 0 || rows == height {
        return Picture { width, height, rgb: rgb.to_vec() };
    }
    let row = width * 3;
    let rgb = (0..rows).flat_map(|y| &rgb[y * height / rows * row..][..row]).copied().collect();
    Picture { width, height: rows, rgb }
}

/// The console. **Its picture needs `&mut`,** and forge-sweep asks for it with `&self`.
struct Console(RefCell<N64>);

/// The core's bit of the button with this id.
fn bit(id: &str) -> u16 {
    BUTTONS.iter().position(|button| button.id == id).map_or(0, |at| 1 << at)
}

/// The controller: Start, A goes on in most games and B is the other one, and directions are the stick and the D-pad.
fn pad(held: Buttons) -> Pad {
    let Buttons { start, yes, no, right, left, up, down } = held;
    let buttons = [
        (start, "start"),
        (yes, "a"),
        (no, "b"),
        (right, "right"),
        (left, "left"),
        (up, "up"),
        (down, "down"),
    ]
    .into_iter()
    .fold(0, |all, (on, id)| if on { all | bit(id) } else { all });
    let axis = |less: bool, more: bool| match (less, more) {
        (true, false) => -PUSHED,
        (false, true) => PUSHED,
        _ => 0,
    };
    Pad { buttons, x: axis(left, right), y: axis(down, up) }
}

impl Machine for Console {
    fn rate(&self) -> f64 {
        let (frames, seconds) = self.0.borrow().frame_rate();
        frames as f64 / seconds.max(1) as f64
    }

    fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
        let pads = [pad(held), Pad::default(), Pad::default(), Pad::default()];
        self.0.get_mut().run_frame(pads, false)
    }

    /// One field, as the core gives it: an interlaced game's pictures have half their rows.
    fn picture(&self) -> Picture {
        let mut rgba = Vec::new();
        let Ok(picture) = self.0.borrow_mut().picture(&mut rgba) else { return Picture::default() };
        let (width, height) = (picture.width as usize, picture.height as usize);
        let rgb: Vec<u8> =
            rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
        four_by_three(width, height, &rgb)
    }

    /// When the GPU has failed there is none, and the next frame says why.
    fn save_state(&mut self) -> Vec<u8> {
        self.0.get_mut().save_state().unwrap_or_default()
    }

    /// The lab has no saves, so what a state replaced of them does not matter.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.0.get_mut().load_state(state).map(|_| ())
    }
}

fn main() -> ExitCode {
    forge_sweep::main(&LAB)
}

#[cfg(test)]
mod tests {
    use n64emu_core::{
        graphics_devices,
        programs::{end_boot, file},
    };

    use super::*;

    #[test]
    fn a_field_of_240_rows_becomes_a_picture_of_480_and_each_row_is_shown_twice() {
        let (width, height) = (640, 240);
        let rgb: Vec<u8> = (0..width * height * 3).map(|n| (n / (width * 3)) as u8).collect();
        let picture = four_by_three(width, height, &rgb);
        assert_eq!((picture.width, picture.height), (640, 480));
        assert_eq!(picture.rgb.len(), 640 * 480 * 3);
        for y in 0..480 {
            assert_eq!(picture.rgb[y * 640 * 3], (y / 2) as u8);
        }
        assert_eq!(four_by_three(640, 480, &vec![7; 640 * 480 * 3]).rgb, vec![7; 640 * 480 * 3]);
    }

    #[test]
    fn the_list_of_games_is_as_it_should_be() {
        forge_sweep::games::check(LAB.games).unwrap();
    }

    #[test]
    fn each_button_is_its_own_and_directions_move_the_stick_too() {
        let press = |change: fn(&mut Buttons)| {
            let mut buttons = Buttons::default();
            change(&mut buttons);
            pad(buttons)
        };
        let all = [
            press(|b| b.start = true),
            press(|b| b.yes = true),
            press(|b| b.no = true),
            press(|b| b.right = true),
            press(|b| b.left = true),
            press(|b| b.up = true),
            press(|b| b.down = true),
        ];
        assert_eq!(all.map(|pad| pad.buttons.count_ones()), [1; 7]);
        assert_eq!(all.iter().fold(0, |all, pad| all | pad.buttons).count_ones(), 7);
        assert_eq!(
            all[3..].iter().map(|pad| (pad.x, pad.y)).collect::<Vec<_>>(),
            [(PUSHED, 0), (-PUSHED, 0), (0, PUSHED), (0, -PUSHED)]
        );
        assert_eq!(pad(Buttons::default()), Pad::default());
    }

    #[test]
    fn a_game_is_known_by_its_data_in_any_byte_order_and_runs() {
        let folder = std::env::temp_dir().join(format!("n64emu-lab-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let made = file(&end_boot());
        let swapped: Vec<u8> = made.chunks(2).flat_map(|pair| [pair[1], pair[0]]).collect();
        let (plain, other) = (folder.join("made.z64"), folder.join("made.v64"));
        std::fs::write(&plain, &made).unwrap();
        std::fs::write(&other, &swapped).unwrap();
        assert_eq!(identify(&plain), Ok(files::game_id(&made)));
        assert_eq!(identify(&plain), identify(&other));
        assert!(start(&folder.join("none.z64")).is_err_and(|why| why == NotStarted::File));
        if graphics_devices().is_ok_and(|all| all.iter().any(|device| device.cpu)) {
            let mut console = start(&plain).unwrap_or_else(|_| panic!("it does not start"));
            console.run_frame(Buttons { start: true, ..Buttons::default() }).unwrap();
            let picture = console.picture();
            assert_eq!((picture.width, picture.height), (640, 480));
            assert_eq!(picture.rgb.len(), picture.width * picture.height * 3);
            let state = console.save_state();
            console.run_frame(Buttons::default()).unwrap();
            assert!(console.save_state() != state);
            console.load_state(&state).unwrap();
            assert!(console.save_state() == state);
            assert!((59.0..61.0).contains(&console.rate()), "{}", console.rate());
        } else {
            eprintln!("note: no Vulkan device of the CPU type, so no console is made");
        }
        let _ = std::fs::remove_dir_all(folder);
    }
}
