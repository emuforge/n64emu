//! Tests of the layer. Those that make a console need a Vulkan device of the CPU type, and print a note and pass without one.

use n64emu_core::{
    graphics_devices,
    programs::{end_boot, file},
};

use super::*;
use crate::KEYS_PUSH;

fn cpu_device() -> bool {
    let found = graphics_devices().is_ok_and(|all| all.iter().any(|device| device.cpu));
    if !found {
        eprintln!("note: no Vulkan device of the CPU type, so no console is made");
    }
    found
}

/// A game of our own, with the first security chip, 4 MiB and no saves. **The player's time is fixed,** as the save has the clock's time.
fn game() -> Box<Game> {
    let made = file(&end_boot());
    let mut options = options(&[]);
    // 4 MiB, and the first security chip (6102)
    options.settings[CORE_MEMORY] = 1;
    options.settings[CORE_CIC] = 1;
    options.power_on.time = Some(LocalTime(0));
    let data = Rom::from_file(made.clone()).unwrap().data().to_vec();
    Game::with(&made, data, options, &Start::for_tests(&[])).unwrap()
}

#[test]
fn the_stick_is_the_n64_s_at_its_edges_and_centre_and_a_key_pushes_it_to_80() {
    assert_eq!([i16::MAX, -i16::MAX, 0].map(stick), [127, -127, 0]);
    assert_eq!([255, -255, 256, -256].map(stick), [0, 0, 1, -1]);
    assert_eq!(calibrate_stick(0, DEFAULT_STICK_DEADZONE, DEFAULT_STICK_RANGE), 0);
    assert_eq!(calibrate_stick(4000, DEFAULT_STICK_DEADZONE, DEFAULT_STICK_RANGE), 0);
    assert_eq!(calibrate_stick(KEYS_PUSH, DEFAULT_STICK_DEADZONE, DEFAULT_STICK_RANGE), 80);
    assert_eq!(calibrate_stick(-KEYS_PUSH, DEFAULT_STICK_DEADZONE, DEFAULT_STICK_RANGE), -80);
    assert_eq!(calibrate_stick(i16::MAX, 0, 127), 127);
    assert_eq!(calibrate_stick(-i16::MAX, 0, 127), -127);
    let input =
        Input { buttons: 0b10_0000_0001, axes: [KEYS_PUSH, -i16::MAX, 5, 6], ..Input::default() };
    assert_eq!(pad(&input), Pad { buttons: 0b10_0000_0001, x: 127, y: -127 });
    assert_eq!(
        pad_calibrated(&input, DEFAULT_STICK_DEADZONE, DEFAULT_STICK_RANGE),
        Pad { buttons: 0b10_0000_0001, x: 80, y: -80 }
    );
}

#[test]
fn the_settings_are_mapped_to_core_options_and_omitted_ones_take_defaults() {
    let mut vals = vec![0i32; OWN_START_IDX + 1];
    vals[GPU] = 1;
    vals[CPU_HLE_IDX] = 1;
    vals[RSP_HLE_IDX] = 1;
    vals[MEMORY_IDX] = 1;
    vals[REGION_IDX] = 2;
    vals[SAVE_IDX] = 4;
    vals[CIC_IDX] = 3;
    vals[OWN_START_IDX] = 2;
    let opts = options(&vals);
    assert_eq!(opts.settings[CORE_CPU_HLE], 1);
    assert_eq!(opts.settings[CORE_RSP_HLE], 1);
    assert_eq!(opts.settings[CORE_MEMORY], 1);
    assert_eq!(opts.settings[CORE_REGION], 2);
    assert_eq!(opts.settings[CORE_SAVE], 4);
    assert_eq!(opts.settings[CORE_CIC], 3);
    assert_eq!(opts.settings[CORE_OWN_START], 2);
    assert_eq!(opts.graphics.device, None, "value 1 of GPU is a CPU device");

    let empty = options(&[]);
    let defaults: Vec<usize> = SETTINGS.iter().map(|setting| setting.default).collect();
    assert_eq!(empty.settings, defaults);
}

#[test]
fn an_older_save_gives_its_paks_to_the_ports_that_have_none_and_stops_where_one_differs() {
    let older =
        Older { battery: vec![1, 2], paks: [Some(vec![7]), None, Some(vec![8]), None] }.write();
    let cards = [None, Some(vec![5]), Some(vec![8]), None];
    let (battery, paks) = saves(Some(older.clone()), cards).unwrap();
    assert_eq!(battery, Some(vec![1, 2]));
    assert_eq!(paks, [Some(vec![7]), Some(vec![5]), Some(vec![8]), None]);
    assert_eq!(saves(Some(older), [None, None, Some(vec![9]), None]), Err(2));
    // A save of today is the core's, and is given as it is
    assert_eq!(saves(Some(vec![3]), Default::default()), Ok((Some(vec![3]), Default::default())));
    let empty = Older::default().write();
    assert_eq!(saves(Some(empty), Default::default()), Ok((None, Default::default())));
}

#[test]
fn a_game_runs_and_its_state_goes_back_and_forth() {
    if !cpu_device() {
        return;
    }
    let mut game = game();
    let (mut memory, mut scratch) = (Vec::new(), Vec::new());
    let mut screen = Screen::in_memory(&mut memory, &mut scratch);
    game.present(&mut screen).unwrap();
    assert_eq!(memory.len(), 640 * 240 * 4);
    let state = game.save().unwrap();
    game.step(&[Input::default(); PLAYERS]).unwrap();
    assert!(!game.sound().is_empty());
    let later = game.save().unwrap();
    assert_ne!(state, later);
    game.load_state(&state).unwrap();
    game.step(&[Input::default(); PLAYERS]).unwrap();
    assert_eq!(game.save().unwrap(), later);
    assert!(game.load_state(b"not a state").is_err());
    assert_eq!(game.save().unwrap(), later, "a state that cannot be used changes nothing");
}

#[test]
fn the_reset_button_is_the_console_s_and_is_let_go_after_a_frame() {
    if !cpu_device() {
        return;
    }
    let mut game = game();
    game.step(&[Input::default(); PLAYERS]).unwrap();
    assert!(game.reset());
    assert!(game.let_go);
    game.step(&[Input::default(); PLAYERS]).unwrap();
    assert!(!game.let_go);
    // The game ended its boot, so the press was not too early
    let counters = game.console.counters();
    assert_eq!(counters.iter().find(|c| c.name == "resets_too_early").map(|c| c.count), Some(0));
}

#[test]
fn a_controller_pak_is_the_player_s_and_a_rumble_pak_is_still_until_its_motor_runs() {
    if !cpu_device() {
        return;
    }
    let mut game = game();
    assert_eq!(game.card(0), None, "a Rumble Pak, and no Controller Pak before");
    game.set(PAK_1, 1);
    assert!(game.card(0).is_some_and(|pak| pak.len() == 32 * 1024));
    game.set(PAK_1, 2);
    game.plug(1, true);
    game.step(&[Input::default(); PLAYERS]).unwrap();
    assert!(game.rumbles());
    assert_eq!((game.rumble(0), game.rumble(1)), (0.0, 0.0));
}

#[test]
fn hot_code_is_read_from_the_game_s_file_and_written_back_when_it_changed() {
    if !cpu_device() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("n64emu-hot-test-{}", std::process::id()));
    let path = hot_path(&folder.join(HOT), "abc");
    assert_eq!(path, folder.join("hot").join("abc.hot"));
    // No file: nothing is read, and an empty list is written at the end
    let mut first = game();
    first.read_hot(path.clone());
    drop(first);
    let empty = std::fs::read(&path).unwrap();
    // A file that cannot be read is made again
    std::fs::write(&path, b"junk").unwrap();
    let mut second = game();
    second.read_hot(path.clone());
    drop(second);
    assert_eq!(std::fs::read(&path).unwrap(), empty);
    // What was read is given back, and the file is not written when nothing changed
    let mut third = game();
    third.read_hot(path.clone());
    assert_eq!(third.console.hot_code(), empty);
    std::fs::remove_file(&path).unwrap();
    drop(third);
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn the_shader_list_is_kept_per_game_and_a_shorter_one_never_replaces_it() {
    if !cpu_device() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("n64emu-shaders-test-{}", std::process::id()));
    let path = shaders_path(&folder.join(SHADERS), "abc");
    assert_eq!(path, folder.join("shaders").join("abc.shaders"));
    // A list that is longer than what this run makes (and no real one: the RDP ignores it) stays as it is
    let long = vec![0x5a; 4096];
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &long).unwrap();
    let mut short = game();
    short.read_shaders(path.clone());
    assert!(short.console.shader_list().len() < long.len());
    drop(short);
    assert_eq!(std::fs::read(&path).unwrap(), long);
    // Without a file, nothing is compiled ahead, and a run's list is written when it has something
    std::fs::remove_file(&path).unwrap();
    let mut fresh = game();
    fresh.read_shaders(path.clone());
    let made = fresh.console.shader_list();
    drop(fresh);
    assert_eq!(path.exists(), !made.is_empty());
    let _ = std::fs::remove_dir_all(&folder);
}
