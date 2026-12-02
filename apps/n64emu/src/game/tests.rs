//! Tests of the layer. Those that make a console need a Vulkan device of the CPU type, and print a note and pass without one.

use n64emu_core::{
    BUTTONS as CORE, ChosenBy, graphics_devices,
    programs::{end_boot, file},
};

use super::*;

/// The settings: the first security chip and 4 MiB, so that there is no trial.
const FIXED: [i32; 6] = [0, 1, 0, 1, 0, 0];

fn cpu_device() -> bool {
    let found = graphics_devices().is_ok_and(|all| all.iter().any(|device| device.cpu));
    if !found {
        eprintln!("note: no Vulkan device of the CPU type, so no console is made");
    }
    found
}

/// A game of our own. **The player's time is fixed,** as what is kept has the clock's time, and two consoles made in different seconds would differ.
fn game(settings: &[i32]) -> Game {
    let mut game = Game::load(&file(&end_boot()), settings).unwrap();
    game.options.power_on.time = Some(LocalTime(0));
    game
}

#[test]
fn each_button_is_the_core_s_of_the_same_name_and_the_stick_is_pushed_all_the_way() {
    for (bit, button) in crate::BUTTONS.iter().enumerate() {
        let held = pad(1 << bit, 0);
        match button.name.strip_prefix("stick_") {
            Some(way) => {
                let (x, y) = match way {
                    "up" => (0, PUSHED),
                    "down" => (0, -PUSHED),
                    "left" => (-PUSHED, 0),
                    _ => (PUSHED, 0),
                };
                assert_eq!(held, Pad { buttons: 0, x, y }, "{}", button.name);
            }
            None => {
                let at = CORE.iter().position(|core| core.id == button.name).unwrap();
                assert_eq!(held, Pad { buttons: 1 << at, x: 0, y: 0 }, "{}", button.name);
            }
        }
    }
    for (bit, id) in ["up", "down", "left", "right"].into_iter().enumerate() {
        let at = CORE.iter().position(|core| core.id == id).unwrap();
        assert_eq!(pad(0, 1 << bit).buttons, 1 << at, "{}", DPAD_KEYS[bit]);
    }
    // All of the core's buttons can be pressed, and both ways of a stick together leave it in the middle
    let all = pad(u16::MAX, 0xF);
    assert_eq!(all.buttons, (1 << CORE.len()) - 1);
    assert_eq!((all.x, all.y), (0, 0));
}

#[test]
fn what_is_kept_is_the_same_after_it_is_written_and_read_and_anything_else_is_refused() {
    let kept =
        Kept { battery: vec![1, 2, 3], paks: [None, Some(vec![4; 5]), None, Some(Vec::new())] };
    assert_eq!(Kept::read(&kept.clone().write()), Ok(kept));
    assert_eq!(Kept::read(&Kept::default().write()), Ok(Kept::default()));
    assert!(Kept::read(b"not a save").is_err());
    // No console is made for such a save, and none for one whose core's part is wrong either. Both are read before the GPU is opened.
    let mut game = game(&FIXED);
    assert!(!game.load_battery(b"not a save"));
    let wrong = Kept { battery: vec![9; 7], paks: Default::default() };
    assert!(!game.load_battery(&wrong.write()));
}

#[test]
fn a_game_runs_and_its_state_goes_back_and_forth() {
    if !cpu_device() {
        return;
    }
    let mut game = game(&FIXED);
    let mut rgba = Vec::new();
    assert_eq!(game.picture(&mut rgba), (640, 240));
    let state = game.save_state();
    game.run_frame([0; PLAYERS]);
    assert!(!game.sound().is_empty());
    let later = game.save_state();
    assert_ne!(state, later);
    game.load_state(&state).unwrap();
    game.run_frame([0; PLAYERS]);
    assert_eq!(game.save_state(), later);
    assert!(game.load_state(b"not a state").is_err());
    assert_eq!(game.save_state(), later, "a state that cannot be used changes nothing");
}

#[test]
fn a_console_that_stopped_saves_its_last_good_state_which_goes_on_when_it_is_loaded() {
    if !cpu_device() {
        return;
    }
    let mut game = game(&FIXED);
    game.run_frame([0; PLAYERS]);
    let good = game.save_state();
    game.run_frame([0; PLAYERS]);
    // As if the GPU had failed
    game.stop("the GPU failed".into());
    let saved = game.save_state();
    assert_eq!(saved, good, "never nothing, and never a state of a broken console");
    game.run_frame([0; PLAYERS]);
    assert_eq!(game.frame, 2, "it runs no frames");
    game.load_state(&saved).unwrap();
    game.run_frame([0; PLAYERS]);
    assert_eq!(game.frame, 3);
    assert!(game.failed.get_mut().is_none() && !game.sound().is_empty());
    assert_ne!(game.save_state(), good, "it goes on");

    // Also when it stopped before anything was saved: then it is the state from when it was made
    let mut game = self::game(&FIXED);
    game.make().unwrap();
    let first = game.last_good.get_mut().clone();
    game.stop("the GPU failed".into());
    let saved = game.save_state();
    assert_eq!(saved, first);
    game.load_state(&saved).unwrap();
    game.run_frame([0; PLAYERS]);
    assert!(game.failed.get_mut().is_none());
}

#[test]
fn what_is_kept_comes_back_with_the_security_chip_and_the_paks() {
    if !cpu_device() {
        return;
    }
    // A trial finds the chip
    let mut settings = FIXED;
    settings[3] = 0;
    let mut first = game(&settings);
    first.run_frame([0; PLAYERS]);
    assert_eq!(first.console.get_mut().as_ref().unwrap().cic().1, ChosenBy::Trial);
    // A Controller Pak in the first port
    first.set(4, 1);
    let kept = first.battery().unwrap().to_vec();
    assert!(Kept::read(&kept).unwrap().paks[0].is_some());

    let mut second = game(&settings);
    assert!(second.load_battery(&kept));
    assert_eq!(second.console.get_mut().as_ref().unwrap().cic().1, ChosenBy::Kept);
    assert_eq!(second.battery().unwrap(), kept);
}

#[test]
fn a_pak_that_a_state_takes_out_is_in_the_save_from_before_which_differs_so_that_forge_copies_it() {
    if !cpu_device() {
        return;
    }
    let mut game = game(&FIXED);
    let without = game.save_state();
    game.set(4, 1);
    let before = game.battery().unwrap().to_vec();
    assert!(Kept::read(&before).unwrap().paks[0].is_some());
    game.load_state(&without).unwrap();
    assert_ne!(game.battery().unwrap(), before);
    assert_eq!(Kept::read(game.battery().unwrap()).unwrap().paks[0], None);
}
