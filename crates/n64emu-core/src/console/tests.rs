use super::*;
use crate::{
    LocalTime,
    programs::{NOP, ZERO, beq, end_boot, file, store},
    settings::{CIC, MEMORY, PAK, REGION, SAVE},
};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

/// Options for a game whose chip is known, so that there is no trial.
fn options() -> Options {
    let mut options = Options { game: "a game".into(), ..Options::default() };
    options.settings[CIC] = 1;
    options.settings[MEMORY] = 1;
    options
}

#[test]
fn a_value_that_a_setting_does_not_have_is_its_default() {
    let mut options = Options::default();
    assert_eq!((options.region(), options.memory()), (None, 8 << 20));
    options.settings[REGION] = 2;
    options.settings[MEMORY] = 1;
    assert_eq!((options.region(), options.memory()), (Some(Region::Pal), 4 << 20));
    options.settings[REGION] = 9;
    options.settings[MEMORY] = 9;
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
fn a_game_starts_and_runs_and_its_chip_is_found_and_kept() {
    let game = file(&end_boot());
    let mut options = options();
    options.settings[CIC] = 0;
    let mut console = Console::new(&game, &options).unwrap();
    assert_eq!(console.cic(), (Cic::C6102, ChosenBy::Trial));
    console.run_frame(NO_PADS, true).unwrap();
    assert!(console.boot_ended() && console.sound().len() > 1000);
    assert_eq!(console.picture(&mut Vec::new()).unwrap().height, 240);

    options.battery = Some(console.battery());
    let again = Console::new(&game, &options).unwrap();
    assert_eq!(again.cic(), (Cic::C6102, ChosenBy::Kept));
    assert_eq!(again.battery(), console.battery());
    // Not for another game, and the setting comes first. What was kept stays with the save.
    let other = Options { game: "another".into(), ..options.clone() };
    assert_eq!(Console::new(&game, &other).unwrap().cic().1, ChosenBy::Trial);
    options.settings[CIC] = 3;
    let set = Console::new(&game, &options).unwrap();
    assert_eq!(set.cic(), (Cic::C6105, ChosenBy::Setting));
    assert_eq!(set.battery(), console.battery());
}

#[test]
fn a_game_that_no_chip_starts_says_so() {
    let mut options = options();
    options.settings[CIC] = 0;
    let console = Console::new(&file(&[beq(ZERO, ZERO, -1), NOP]), &options).unwrap();
    assert_eq!(console.cic(), (Cic::C6102, ChosenBy::Nobody));
    // It is tried again the next time
    options.battery = Some(console.battery());
    assert_eq!(Save::read(&console.battery()).unwrap().cic, None);
}

#[test]
fn a_file_that_is_no_game_and_a_save_that_cannot_be_read_are_two_errors() {
    assert!(matches!(Console::new(&[], &options()), Err(StartError::Game(_))));
    let game = file(&end_boot());
    let console = Console::new(&game, &options()).unwrap();
    let battery = console.battery();
    let saves = [
        battery[..battery.len() - 1].to_vec(),
        battery[1..].to_vec(),
        Vec::new(),
        Save { cartridge: vec![1], joybus: vec![], cic: None }.write(),
        Save { joybus: vec![1], ..Save::read(&battery).unwrap() }.write(),
    ];
    for (n, save) in saves.into_iter().enumerate() {
        let options = Options { battery: Some(save), ..options() };
        let error = Console::new(&game, &options).err();
        assert!(matches!(error, Some(StartError::Save(_))), "{n}");
    }
    // Also a pak that is too large, in a port that has another pak now
    let mut paks = [const { None }; 4];
    paks[3] = Some(vec![0; 0x8001]);
    let error = Console::new(&game, &Options { paks, ..options() }).err();
    assert!(matches!(error, Some(StartError::Save(_))));
}

#[test]
fn a_controller_pak_keeps_its_data_while_another_pak_is_in_its_place() {
    let game = file(&end_boot());
    let mut options = options();
    options.paks[1] = Some(vec![1, 2, 3]);
    let mut console = Console::new(&game, &options).unwrap();
    assert_eq!(console.pak(1), Some(&[1, 2, 3][..]));
    assert_eq!([console.pak(0), console.pak(4)], [None; 2]);
    assert!(console.set(PAK, 1));
    let plugged = console.pak(1).unwrap().to_vec();
    assert_eq!((plugged.len(), &plugged[..4]), (0x8000, &[1, 2, 3, 0][..]));
    // The same again changes nothing
    let changes = console.pak_changes(1);
    assert!(console.set(PAK, 1));
    assert_eq!(console.pak_changes(1), changes);
    // A Rumble Pak in its place, then nothing with Rumble off: the Controller Pak keeps its data
    assert!(console.set(PAK, 0));
    console.set_rumble(false);
    assert_eq!(console.pak(1), Some(&plugged[..]));
    // Others wait for a restart, or are not there
    assert!(!console.set(SAVE, 1) && !console.set(PAK, 2) && !console.set(99, 0));
}

#[test]
fn a_state_gives_back_all_the_saves_that_it_replaced() {
    let game = file(&end_boot());
    let mut options = options();
    options.settings[SAVE] = 4;
    options.settings[PAK] = 1;
    let mut console = Console::new(&game, &options).unwrap();
    let state = console.save_state().unwrap();
    assert_eq!(console.load_state(&state).unwrap(), Loaded::default());

    // SRAM is written to, and the pak is another one
    console.machine.bus.rcp.write_bus(0x0800_0000, 0x1234_5678);
    console.machine.insert(0, Pak::Memory(vec![9; 5])).unwrap();
    let (battery, pak) = (console.battery(), console.pak(0).unwrap().to_vec());
    let changes = console.battery_changes();
    let refused = console.load_state(&state[1..]);
    assert!(refused.is_err());
    assert_eq!((console.battery(), console.battery_changes()), (battery.clone(), changes));

    let Loaded { battery_before, paks_before } = console.load_state(&state).unwrap();
    assert_eq!(battery_before.as_ref(), Some(&battery));
    assert_eq!(paks_before, [Some(pak.clone()), None, None, None]);
    assert_ne!(console.battery(), battery);
    assert_ne!(console.battery_changes(), changes);
    assert_ne!(console.pak(0), Some(&pak[..]));
    // It can be used as before
    let before = Options { battery: battery_before, ..options };
    assert_eq!(Console::new(&game, &before).unwrap().battery(), battery);
}

#[test]
fn exceptions_are_noted_with_what_the_processor_s_registers_say_and_watching_changes_nothing() {
    use crate::programs::{T0, T1, lw, set};
    // A load of a word from an address that is not a multiple of 4: AdEL, with BEV off, as Status is at the start
    let program = [&set(T0, 0xA400_0F01)[..], &[lw(T1, 0, T0)], &end_boot()].concat();
    let game = file(&program);
    let mut watched = Console::new(&game, &options()).unwrap();
    let mut plain = Console::new(&game, &options()).unwrap();
    watched.watch_exceptions(true);
    for _ in 0..3 {
        watched.run_frame(NO_PADS, true).unwrap();
        plain.run_frame(NO_PADS, true).unwrap();
    }
    assert!(watched.save_state().unwrap() == plain.save_state().unwrap());
    let noted = watched.watch_exceptions(false).unwrap();
    let first = noted[0];
    assert_eq!((first.name, first.code), ("AdEL", Some(4)));
    // The load is the third instruction, at 40h of DMEM
    assert_eq!(first.epc, 0xFFFF_FFFF_A400_0048);
    assert_eq!(first.bad_vaddr, Some(0xFFFF_FFFF_A400_0F01));
    assert_eq!(first.vector, 0xFFFF_FFFF_8000_0180);
    assert!(!first.bev && first.exl && !first.delay_slot);
}

#[test]
fn a_value_of_cop0_s_that_is_given_is_where_the_boot_code_begins() {
    let mut options = options();
    options.unknown.cop0[11] = Some(0x1234);
    let console = Console::new(&file(&end_boot()), &options).unwrap();
    assert_eq!(console.machine.processor.processor.system(11), 0x1234);
}

#[test]
fn two_runs_with_the_same_options_are_the_same_also_with_a_clock() {
    let mut program = store(0xA430_000C, 0xAAA);
    program.extend(end_boot());
    let game = file(&program);
    let mut options = options();
    options.power_on.time = Some(LocalTime(1_000_000_000));
    let run = || {
        let mut console = Console::new(&game, &options).unwrap();
        (0..5).for_each(|_| console.run_frame(NO_PADS, true).unwrap());
        (console.save_state().unwrap(), console.battery(), console.memory().to_vec())
    };
    assert!(run() == run());
}

#[test]
fn status_at_the_boot_code_s_start_is_the_measured_one_and_after_a_reset_also_has_sr() {
    let console = Console::new(&file(&end_boot()), &options()).unwrap();
    assert_eq!(console.machine.processor.processor.system(12), 0x3400_0000);
    let mut cpu = crate::joined::Cpu::default();
    let start = crate::parts::Start {
        pc: 0xFFFF_FFFF_A400_0040,
        registers: [0; 32],
        cop0: Unknown::default().cop0,
        wait: 0,
    };
    <crate::joined::Cpu as crate::parts::Processor<crate::joined::Joined>>::start(
        &mut cpu, &start, true,
    );
    assert_eq!(cpu.processor.system(12), 0x3410_0000);
}

#[test]
fn isviewer_gives_what_a_program_wrote_and_only_while_it_is_on() {
    // "hi\n" in its buffer, then its length, with time between them for the PI's write to end
    let wait = vec![NOP; 300];
    let program =
        [store(0xB3FF_0020, 0x6869_0A00), wait.clone(), store(0xB3FF_0014, 3), wait, end_boot()]
            .concat();
    let game = file(&program);
    let run = |on: bool| {
        let mut console = Console::new(&game, &options()).unwrap();
        console.isviewer(on);
        (0..3).for_each(|_| console.run_frame(NO_PADS, true).unwrap());
        console.isviewer_text()
    };
    assert_eq!(run(true), b"hi\n");
    assert_eq!(run(false), b"");
}

#[test]
fn loading_a_state_keeps_the_rsp_recompiler() {
    let mut console = Console::new(&file(&end_boot()), &options()).unwrap();
    assert!(console.rsp_recompiler_report().is_some());
    let state = console.save_state().unwrap();
    let _ = console.load_state(&state).unwrap();
    assert!(console.rsp_recompiler_report().is_some());
}

#[test]
fn a_console_starts_on_a_thread_with_a_small_stack() {
    let game = file(&end_boot());
    let handle = std::thread::Builder::new()
        .name("small-stack-console".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut console = Console::new(&game, &options()).unwrap();
            console.run_frame(NO_PADS, false).unwrap();
        })
        .unwrap();
    handle.join().unwrap();
}
