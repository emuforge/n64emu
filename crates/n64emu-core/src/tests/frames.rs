//! Frames, pictures, sound and states.

use forge_state::StateIo;

use super::stand_ins::{
    Controllers, Copier, Do, Early, Late, Numbers, Script, With, boot, machine, simple,
};
use crate::{
    Pad, Pak, Parity, Region, SOUND_RATE,
    bus::Size,
    machine::{Machine, Set},
    parts::{Kept, Parts, Rdp},
    time::{Event, PROCESSOR, TICKS},
};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

/// Turns the VI on with a usual NTSC picture.
fn picture<P: Parts>(console: &mut Machine<P>, half_lines: u32) {
    let registers = [
        (6, half_lines),
        (7, 3093),
        (8, 3093 << 16 | 3093),
        (3, 2),
        (2, 320),
        (9, 108 << 16 | 748),
        (10, 0x25 << 16 | 0x1FF),
        (12, 0x200),
        (13, 0x400),
        (0, 2),
    ];
    for (register, value) in registers {
        console.bus.rcp.write_register(0x0440_0000 + register * 4, value);
    }
}

/// How long the next frame takes, in ticks.
fn frame<P: Parts>(console: &mut Machine<P>) -> u64 {
    let start = console.bus.rcp.devices.frame_began;
    console.run_frame(NO_PADS, true).unwrap();
    console.bus.rcp.devices.frame_began - start
}

#[test]
fn a_console_that_shows_nothing_has_frames_of_the_usual_length() {
    let mut console = simple(Script::default());
    let (rate, parts) = console.frame_rate();
    let length = TICKS * parts / rate;
    for _ in 0..3 {
        assert!(frame(&mut console).abs_diff(length) <= 1);
    }
    let mut rgba = vec![1];
    assert_eq!(console.picture(&mut rgba).unwrap(), None);
    assert!(rgba.is_empty());
}

#[test]
fn a_frame_is_a_field_that_ends_where_the_picture_does() {
    for half_lines in [524, 525] {
        let mut console = simple(Script::default());
        picture(&mut console, half_lines);
        console.run_frame(NO_PADS, true).unwrap();
        let (rate, parts) = console.frame_rate();
        let two = frame(&mut console) + frame(&mut console);
        assert!(two.abs_diff(2 * TICKS * parts / rate) <= 2, "{half_lines}");
        assert_eq!(console.bus.rcp.read_register(0x0440_0010) >> 1, 255);
        let mut rgba = Vec::new();
        let shown = console.picture(&mut rgba).unwrap().unwrap();
        assert_eq!(shown.field.is_some(), half_lines == 524);
        let (registers, field) = console.bus.rcp.memory.rdp.shown.unwrap();
        assert_eq!((registers[10], field), (0x25 << 16 | 0x1FF, 3));
    }
}

#[test]
fn interlaced_frames_have_their_fields_in_turn_and_do_not_depend_on_earlier_pictures() {
    let mut console = simple(Script::default());
    picture(&mut console, 524);
    let mut seen = Vec::new();
    for _ in 0..4 {
        console.run_frame(NO_PADS, false).unwrap();
        let state = console.save_state().unwrap();
        let shown = console.picture(&mut Vec::new()).unwrap().unwrap().field;
        let registers = console.bus.rcp.memory.rdp.shown;
        seen.push(shown.unwrap());
        // The same from a state, in a console that has shown nothing
        let mut other = simple(Script::default());
        other.load_state(&state).unwrap();
        assert_eq!(other.picture(&mut Vec::new()).unwrap().unwrap().field, shown);
        assert_eq!(other.bus.rcp.memory.rdp.shown, registers);
    }
    use Parity::{Even, Odd};
    assert_eq!(seen, [Even, Odd, Even, Odd]);
}

#[test]
fn every_frame_ends_whatever_the_vi_is_set_to() {
    let mut numbers = Numbers(3);
    for round in 0..60 {
        let mut console = simple(Script::default());
        picture(&mut console, 525);
        // The shortest, the longest, and anything
        let extreme = |numbers: &mut Numbers| match round {
            0 => 0,
            1 => u32::MAX,
            _ => numbers.next() as u32 >> numbers.below(32),
        };
        for register in [6, 7, 8, 10, 3] {
            let value = extreme(&mut numbers);
            console.bus.rcp.write_register(0x0440_0000 + register * 4, value);
        }
        for _ in 0..4 {
            let length = frame(&mut console);
            assert!((TICKS / 200..=TICKS / 20).contains(&length), "{round}: {length}");
        }
        let (rate, parts) = console.frame_rate();
        assert!(rate > 0 && parts > 0);
    }
    // One that is turned on and off all the time
    let todo = (0..40_000).map(|n| (n * 200, Do::Write(0x0440_0000, Size::Word, n & 2)));
    let mut console = simple(Script::new(todo.collect()));
    picture(&mut console, 525);
    for _ in 0..4 {
        assert!((TICKS / 200..=TICKS / 20).contains(&frame(&mut console)));
    }
}

#[test]
fn ten_seconds_have_ten_seconds_of_sound() {
    let mut console = simple(Script::default());
    let set = [(4, 1103), (5, 15), (2, 1), (0, 0x1000), (1, 0x3_FFF8)];
    for (register, value) in set {
        console.bus.rcp.write_register(0x0450_0000 + register * 4, value);
    }
    let (mut samples, mut time) = (0, 0);
    while time < TICKS * 10 {
        time += frame(&mut console);
        samples += console.sound().len() / 2;
    }
    let expected = time * u64::from(SOUND_RATE) / TICKS;
    assert!(samples.abs_diff(expected as usize) <= 3, "{samples} {expected}");
}

/// Saves what a console has, also what is not in a state but follows from it.
fn all<P: Parts<Processor = Script>>(console: &mut Machine<P>) -> (Vec<u8>, [u64; 8], u64) {
    let state = console.save_state().unwrap();
    let events = [
        Event::Rsp,
        Event::Rdp,
        Event::Pi,
        Event::Si,
        Event::Pif,
        Event::Ai,
        Event::Line,
        Event::Frame,
    ];
    let times = events.map(|event| console.bus.rcp.events.time(event));
    (state, times, console.processor.sum)
}

fn random<D: Rdp + Default>(seed: u64) -> Machine<With<Script, Copier, D>>
where
    With<Script, Copier, D>: Parts<
            Processor = Script,
            Rsp = Copier,
            Rdp = D,
            Cartridge = super::stand_ins::Rom,
            Pif = Controllers,
        >,
{
    let mut console: Machine<With<Script, Copier, D>> =
        machine(Script::random(seed), Copier::default(), D::default());
    // Sound plays, the memory has commands, and everything can interrupt
    let mut numbers = Numbers(seed);
    let mut bytes = Vec::new();
    for _ in 0..0x600 {
        let command = [1, 1, 1, 0x27, 0x29, 0x36, 0x24, 0x33][numbers.below(8) as usize];
        bytes.extend((command << 56 | numbers.next() >> 8).to_be_bytes());
    }
    console.bus.rcp.write_memory(0, &bytes);
    picture(&mut console, if seed.is_multiple_of(2) { 524 } else { 525 });
    for (register, value) in [(4, 1103), (5, 15), (2, 1), (0, 0x1000), (1, 0x800)] {
        console.bus.rcp.write_register(0x0450_0000 + register * 4, value);
    }
    console.bus.rcp.write_register(0x0430_000C, 0xAAA);
    console.bus.write(0, 0x0404_0010, Size::Word, 0x1234_5677 + seed);
    console
}

#[test]
fn the_same_twice_gives_the_same_state_with_any_gpu_and_with_or_without_sound_and_pictures() {
    for seed in 1..=6 {
        let mut one = random::<Late>(seed);
        let mut early = random::<Early>(seed);
        let mut silent = random::<Late>(seed);
        for frame in 0..12 {
            let pads = [Pad { buttons: frame, x: 3, y: -4 }; 4];
            one.run_frame(pads, true).unwrap();
            one.picture(&mut Vec::new()).unwrap();
            early.run_frame(pads, true).unwrap();
            silent.run_frame(pads, false).unwrap();
            let expected = all(&mut one);
            assert!(all(&mut early) == expected, "{seed} {frame}: the GPU");
            assert!(all(&mut silent) == expected, "{seed} {frame}: without sound");
            assert_eq!(one.sound(), early.sound());
            assert!(silent.sound().is_empty());
        }
        let rdp = &one.bus.rcp.memory.rdp;
        assert!(rdp.words > 500 && rdp.finished > 5, "{} {}", rdp.words, rdp.finished);
    }
}

#[test]
fn a_picture_one_frame_later_is_the_one_that_picture_gave_then_and_changes_nothing() {
    for seed in 1..=6 {
        let mut now = random::<Late>(seed);
        let mut later = random::<Late>(seed);
        let (mut rgba, mut kept) = (Vec::new(), None);
        for frame in 0..12 {
            now.run_frame(NO_PADS, true).unwrap();
            later.run_frame(NO_PADS, true).unwrap();
            let given = later.previous_picture(&mut rgba, false).unwrap();
            assert_eq!(given.map(|picture| (picture, rgba.clone())), kept, "{seed} {frame}");
            // `picture` in between changes nothing
            later.picture(&mut Vec::new()).unwrap();
            kept = now.picture(&mut rgba).unwrap().map(|picture| (picture, rgba.clone()));
            assert!(all(&mut now) == all(&mut later), "{seed} {frame}");
        }
        assert!(kept.is_some(), "{seed}: nothing was shown");
    }
}

#[test]
fn after_a_state_the_picture_one_frame_later_is_the_one_that_it_gave_when_the_state_was_saved() {
    let mut differ = 0;
    for seed in 1..=6 {
        for scaled in [false, true] {
            let mut console = random::<Late>(seed);
            let mut rgba = Vec::new();
            let mut next = |console: &mut Machine<_>| {
                console.run_frame(NO_PADS, true).unwrap();
                let given = console.previous_picture(&mut rgba, scaled).unwrap();
                given.map(|picture| (picture, rgba.clone()))
            };
            for _ in 0..3 {
                next(&mut console);
            }
            let state = console.save_state().unwrap();
            let expected = next(&mut console);
            let mut last = None;
            for _ in 0..6 {
                last = next(&mut console);
            }
            differ += usize::from(last != expected);
            console.load_state(&state).unwrap();
            assert!(next(&mut console) == expected, "{seed} {scaled}");
        }
    }
    // The picture before the state differs from the state's in most, so that the test can fail
    assert!(differ >= 6, "{differ}");
}

#[test]
fn an_rsp_that_runs_late_gives_the_same_as_one_that_stops_the_processor_at_each_of_its_events() {
    let (mut late_stops, mut exact_stops) = (0, 0);
    for seed in 1..=8 {
        let mut late = random::<Late>(seed);
        let mut exact = random::<Late>(seed);
        exact.bus.exact_rsp = true;
        exact.bus.look_at_rsp();
        for frame in 0..6 {
            late.run_frame(NO_PADS, true).unwrap();
            exact.run_frame(NO_PADS, true).unwrap();
            // The sum has the time, the value and the length of each access, and each change of the interrupt pins
            assert_eq!(late.processor.sum, exact.processor.sum, "{seed} {frame}");
            assert!(late.save_state().unwrap() == exact.save_state().unwrap(), "{seed} {frame}");
            assert_eq!(late.sound(), exact.sound());
        }
        let rsp = |console: &Machine<With<Script, Copier, Late>>| console.stops()[0].count;
        (late_stops, exact_stops) = (late_stops + rsp(&late), exact_stops + rsp(&exact));
        assert!(late.bus.rcp.devices.mi.has(crate::mi::Interrupt::Sp) || late.processor.sum != 0);
    }
    // Rows of a DMA are no signals, and the last one is
    assert!(exact_stops > late_stops && late_stops > 20, "{late_stops} {exact_stops}");
}

#[test]
fn a_processor_that_waits_and_is_not_run_for_the_rsp_s_stops_does_the_same_as_one_that_is() {
    let (mut parked, mut held) = (0, 0);
    for seed in 1..=8 {
        let mut parks = random::<Late>(seed);
        let mut runs = random::<Late>(seed);
        runs.bus.parks = false;
        // With stops at each of the RSP's events, so that there are many
        for console in [&mut parks, &mut runs] {
            console.processor.slower = seed % 4 * 8;
            console.bus.exact_rsp = seed % 2 == 0;
            console.bus.look_at_rsp();
        }
        for frame in 0..6 {
            parks.run_frame(NO_PADS, true).unwrap();
            runs.run_frame(NO_PADS, true).unwrap();
            // The sum has the time, the value and the length of each access, and each change of the interrupt pins as it was seen
            assert_eq!(parks.processor.sum, runs.processor.sum, "{seed} {frame}");
            assert_eq!(parks.processor.changes, runs.processor.changes, "{seed} {frame}");
            assert!(parks.save_state().unwrap() == runs.save_state().unwrap(), "{seed} {frame}");
            assert_eq!(parks.sound(), runs.sound());
        }
        parked += parks.stops()[0].parked;
        held += parks.processor.held;
        assert_eq!(runs.stops()[0].parked, 0);
    }
    println!("{parked} parked, {held} held");
    assert!(parked > 1000 && held > 20, "{parked} {held}");
}

#[test]
fn saving_loading_and_catching_up_at_any_time_change_nothing() {
    for seed in 1..=6 {
        let mut numbers = Numbers(seed * 77);
        let mut whole = random::<Late>(seed);
        let mut pieces = random::<Late>(seed);
        for frame in 0..8 {
            whole.run_frame(NO_PADS, true).unwrap();
            let expected = all(&mut whole);
            // Step by step, up to the same frame
            pieces.bus.rcp.sound.clear();
            pieces.bus.rcp.frame_ended = false;
            while !pieces.bus.rcp.frame_ended {
                pieces.step();
                match numbers.below(60) {
                    0 | 1 => pieces.bus.catch_up(),
                    2 => {
                        let before = all(&mut pieces);
                        let sound = pieces.bus.rcp.sound.clone();
                        let ended = pieces.bus.rcp.frame_ended;
                        if numbers.below(2) == 0 {
                            // Into a console that did something else
                            let mut other = random::<Late>(seed + 100);
                            other.run_frame(NO_PADS, true).unwrap();
                            other.processor.random = pieces.processor.random;
                            pieces = other;
                        }
                        pieces.load_state(&before.0).unwrap();
                        assert!(all(&mut pieces) == before, "{seed} {frame}: loaded");
                        pieces.bus.rcp.sound = sound;
                        pieces.bus.rcp.frame_ended = ended;
                    }
                    _ => {}
                }
            }
            pieces.bus.catch_up();
            assert!(all(&mut pieces) == expected, "{seed} {frame}");
            assert_eq!(pieces.sound(), whole.sound(), "{seed} {frame}");
        }
    }
}

#[test]
fn every_event_is_where_it_would_be_found_again() {
    let mut console = random::<Late>(9);
    for step in 0..20_000 {
        console.step();
        let before = console.bus.rcp.events.clone();
        console.bus.loaded();
        // One that was found too early is the only one that can be later when it is found again
        assert_eq!(console.bus.rcp.events, before, "{step}");
    }
}

#[test]
fn a_state_that_cannot_be_used_changes_nothing() {
    let mut console = random::<Late>(5);
    console.run_frame(NO_PADS, true).unwrap();
    let state = console.save_state().unwrap();
    console.run_frame(NO_PADS, true).unwrap();
    let now = console.save_state().unwrap();

    let mut refused = 0;
    let mut numbers = Numbers(8);
    let devices = state.windows(4).position(|tag| tag == b"TIME").unwrap();
    for round in 0..400 {
        let mut bad = state.clone();
        match round {
            0 => bad.truncate(state.len() - 1),
            1 => bad.extend_from_slice(b"MORE\x01\0\0\0\0\0\0\0\0\0\0\0"),
            2 => bad[..4].copy_from_slice(b"WHAT"),
            _ => {
                // Not in RAM, where everything is right
                let place = devices + numbers.below(3000) as usize;
                bad[place] ^= 1 << numbers.below(8);
            }
        }
        match console.load_state(&bad) {
            Err(_) => {
                refused += 1;
                assert!(console.save_state().unwrap() == now, "{round}");
            }
            Ok(()) => {
                // It can be right by chance. Then it has to run
                console.run_frame(NO_PADS, true).unwrap();
                console.load_state(&now).unwrap();
            }
        }
        assert!(refused > round.min(2), "{round} was not refused");
    }
    assert!(refused > 40, "{refused}");
}

#[test]
fn a_state_of_another_console_is_refused() {
    let state = simple(Script::default()).save_state().unwrap();
    let mut other: Machine<super::stand_ins::Simple> = Machine::new(Set {
        processor: Script::default(),
        rsp: Copier::default(),
        rdp: Late::default(),
        cartridge: Default::default(),
        pif: Controllers::default(),
        region: Region::Pal,
        size: super::stand_ins::SIZE,
        fill: 7,
        boot: boot(),
        reset: boot(),
    });
    assert!(other.load_state(&state).unwrap_err().contains("another region"));
    assert_eq!(other.memory()[..3], [7; 3]);
}

#[test]
fn the_layout_of_a_state_is_as_it_is_recorded() {
    let mut console = simple(Script::default());
    let mut io = StateIo::probe();
    io.io(&mut console.bus.rcp.devices);
    // When this changes, the section needs a new version, and the old one still has to be read. Until
    // the first release, only this number has to change.
    let sections: Vec<&str> = io.shape().split('}').filter(|part| !part.is_empty()).collect();
    let names: Vec<&str> = sections.iter().map(|section| &section[..6]).collect();
    assert_eq!(
        names,
        ["TIMEv1", "RI  v1", "MI  v1", "PI  v1", "SI  v1", "AI  v1", "VI  v1", "DPC v1"]
    );
    assert_eq!(io.shape_hash(), LAYOUT, "the layout is now {:#x}", io.shape_hash());
}

/// Of all devices, with two chips of memory.
const LAYOUT: u64 = 0xa527_e1d1_a031_c4c9;

#[test]
fn a_gpu_that_fails_stops_the_console_until_a_whole_state_is_loaded() {
    let mut console = random::<Late>(3);
    console.run_frame(NO_PADS, true).unwrap();
    let state = console.save_state().unwrap();
    console.bus.rcp.memory.rdp.broken = true;
    let why = (0..20).find_map(|_| console.run_frame(NO_PADS, true).err());
    assert_eq!(why.unwrap(), "the GPU is gone");
    assert!(console.save_state().is_err() && console.picture(&mut Vec::new()).is_err());
    assert!(console.run_frame(NO_PADS, true).is_err());
    // It is still broken, so a state does not help, and then it is not
    assert_eq!(console.load_state(&state).unwrap_err(), "no GPU");
    assert!(console.run_frame(NO_PADS, true).is_err());
    console.bus.rcp.memory.rdp.broken = false;
    console.load_state(&state).unwrap();
    console.run_frame(NO_PADS, true).unwrap();
}

#[test]
fn the_reset_button_warns_the_game_and_then_starts_it_again_with_the_devices_as_they_were() {
    let mut console = simple(Script::default());
    picture(&mut console, 525);
    console.bus.rcp.write_register(0x0460_0014, 0x12);
    console.run_frame(NO_PADS, true).unwrap();
    assert_eq!((console.processor.starts, console.bus.interrupts()), (1, 0));
    console.press_reset(true);
    console.run_frame(NO_PADS, true).unwrap();
    console.press_reset(false);
    assert_eq!(console.processor.starts, 2);
    let pins: Vec<u8> = console.processor.changes.iter().map(|&(_, pins)| pins).collect();
    assert_eq!(pins, [4, 0]);
    let apart = console.processor.changes[1].0 - console.processor.changes[0].0;
    assert!(apart.abs_diff(1000 * 3 / PROCESSOR) <= 2, "{apart}");
    // The VI goes on, and the PI has what the boot gives it
    assert!(console.bus.rcp.devices.vi.on());
    assert_eq!(console.bus.rcp.read_register(0x0460_0014), 64);
}

#[test]
fn a_processor_that_the_pif_froze_does_nothing_and_frames_go_on() {
    let mut console = simple(Script::random(4));
    console.bus.rcp.pif.freeze_at = Some(100_000);
    console.bus.loaded();
    console.run_frame(NO_PADS, true).unwrap();
    assert!(console.processor.frozen);
    let sum = console.processor.sum;
    console.run_frame(NO_PADS, true).unwrap();
    assert_eq!(console.processor.sum, sum);
}

#[test]
fn what_is_held_is_seen_when_the_game_asks_and_controllers_can_be_plugged_in() {
    let todo = vec![
        (0, Do::Write(0x0480_0000, Size::Word, 0x2000)),
        (0, Do::Write(0x0480_0004, Size::Word, 0x7C0)),
    ];
    let mut console = simple(Script::new(todo));
    console.run_frame([Pad { buttons: 0xABC, x: 0, y: 0 }; 4], true).unwrap();
    assert_eq!(console.memory()[0x2000..0x2002], [0x0A, 0xBC]);
    console.plug(2, true);
    // There is no fifth one
    console.plug(4, true);
    assert!(console.insert(4, Pak::Rumble).is_err());
    assert_eq!(
        [0, 1, 2, 3, 4].map(|port| console.rumbles(port)),
        [false, false, true, false, false]
    );
}

#[test]
fn what_batteries_keep_is_given_for_each_part_and_a_state_brings_it_back() {
    let mut console = simple(Script::default());
    let state = console.save_state().unwrap();
    let before = console.batteries();
    assert_eq!((before.cartridge.len(), &before.joybus[..3]), (0x100, &[1, 2, 3][..]));
    console.bus.rcp.cartridge.bytes[0xFF00] ^= 1;
    console.bus.rcp.pif.keeps = vec![9];
    console.insert(1, Pak::Memory(vec![7])).unwrap();
    assert_ne!(console.batteries(), before);
    assert_eq!(console.batteries().paks[1], Some(vec![7]));
    console.load_state(&state).unwrap();
    assert_eq!(console.batteries(), before);
}

#[test]
fn stops_and_counters_are_no_part_of_a_state() {
    let mut console = random::<Late>(2);
    console.run_frame(NO_PADS, true).unwrap();
    let state = console.save_state().unwrap();
    assert!(console.stops().iter().any(|stops| stops.name == "PI" && stops.count > 0));
    let lines = console.stops().iter().find(|stops| stops.name == "line of the picture");
    assert!(lines.unwrap().count > 200);
    let mut other = simple(Script::random(2));
    other.load_state(&state).unwrap();
    assert!(other.stops().iter().all(|stops| stops.count == 0));
    assert!(other.save_state().unwrap() == state);
    assert!(console.counters().iter().any(|counter| counter.name == "blocks"));
}

#[test]
fn a_part_that_is_only_data_is_read_into_a_copy() {
    let mut one = Numbers(5);
    let mut io = StateIo::save();
    Kept::save(&mut Numbers(8), &mut io);
    let read = one.read_state(&mut StateIo::load(io.into_bytes()));
    assert_eq!((one, read), (Numbers(5), Numbers(8)));
    one.replace(read).unwrap();
    assert_eq!(one, Numbers(8));
}
