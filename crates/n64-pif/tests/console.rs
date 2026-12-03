//! Starting a game, the reset button, the security chip, and what is saved.

mod common;

use common::{
    Asked, COMMAND, RAM, Random, ask, block, end_boot, load, pif, read_pak, state, write_pak,
};
use forge_state::{StateIo, Stateful};
use n64_pif::boot::{
    Choice, ChosenBy, Cic, KeptCic, Known, PiSettings, Region, TRIAL_CYCLES, Trial, Unknown, begin,
    choose,
};
use n64_pif::{
    ClockSetup, Eeprom, Event, HZ, LocalTime, MemoryPak, NoPads, Outside, Pad, Pak, Pif, PowerOn,
    RumblePak,
};

fn on() -> Pif {
    let mut pif = Pif::new();
    pif.power_on(PowerOn::default());
    pif
}

#[test]
fn a_game_that_does_not_end_the_boot_in_5_seconds_is_frozen() {
    let mut pif = on();
    assert_eq!((pif.next_event(), pif.boot_ended()), (5 * HZ, false));
    assert_eq!(pif.event(5 * HZ - 1), None);
    assert_eq!(pif.event(5 * HZ), Some(Event::Freeze));
    assert_eq!((pif.event(u64::MAX), pif.next_event(), pif.frozen()), (None, u64::MAX, true));
    pif.reset_button(6 * HZ, true);
    assert_eq!(pif.event(u64::MAX), None);
    pif.power_on(PowerOn::default());
    end_boot(&mut pif, 5 * HZ - 1);
    assert_eq!(pif.read_word(0, COMMAND), 0);
    assert_eq!((pif.next_event(), pif.event(u64::MAX), pif.frozen()), (u64::MAX, None, false));
}

#[test]
fn a_frame_from_before_the_end_of_the_boot_waits_for_it() {
    let mut pif = on();
    pif.plug(0, true);
    pif.write_block(0, RAM, &block(&[1, 3, 0, 0, 0, 0], 1));
    let read = pif.read_block(0, RAM, &mut NoPads);
    assert_eq!((&read.data[..6], read.data[63], read.wait), (&[1, 3, 0, 0, 0, 0][..], 1, 0));
    assert_eq!(pif.counts().commands_before_boot_ended, 1);
    assert_eq!(pif.counts().reads_before_boot_ended, 1);
    // Bit 3 ends the boot here. It is not the one for the joybus.
    pif.write_word(0, COMMAND, 9);
    let read = pif.read_block(0, RAM, &mut NoPads);
    assert_eq!((&read.data[..6], read.data[63]), (&[1, 3, 0, 5, 0, 2][..], 0));
}

#[test]
fn the_reset_button_warns_for_half_a_second_and_the_nmi_waits_until_it_is_let_go() {
    for (released, nmi) in [(10, HZ / 2), (HZ / 2, HZ / 2), (3 * HZ, 3 * HZ)] {
        let mut pif = on();
        end_boot(&mut pif, 0);
        pif.reset_button(100, true);
        assert_eq!(pif.next_event(), 100);
        assert_eq!((pif.event(100), pif.event(100)), (Some(Event::ResetWarning), None));
        assert!(pif.warns_of_reset());
        if released <= HZ / 2 {
            pif.reset_button(100 + released, false);
        }
        assert_eq!(pif.event(100 + HZ / 2 - 1), None);
        if released > HZ / 2 {
            assert_eq!(pif.event(100 + released), None);
            assert_eq!(pif.next_event(), u64::MAX, "it waits for the button, however long");
            pif.reset_button(100 + released, false);
        }
        assert_eq!(pif.next_event(), 100 + nmi);
        assert_eq!(pif.event(100 + nmi), Some(Event::Nmi));
        assert!(!pif.warns_of_reset() && !pif.boot_ended());
        // The boot begins again, and has to be ended again.
        pif.reset_button(200 + nmi, true);
        assert_eq!(pif.counts().resets_too_early, 1);
        assert_eq!(pif.next_event(), 100 + nmi + 5 * HZ);
        assert_eq!(pif.event(u64::MAX - 1), Some(Event::Freeze));
    }
}

#[test]
fn more_presses_during_a_reset_change_nothing() {
    let mut pif = on();
    end_boot(&mut pif, 0);
    for n in 0..6 {
        pif.reset_button(n * 1000, n % 2 == 0);
    }
    assert_eq!(pif.event(HZ), Some(Event::ResetWarning));
    assert_eq!(pif.event(HZ), Some(Event::Nmi));
    assert_eq!(pif.event(HZ), None);
}

#[test]
fn asking_for_events_late_gives_the_same_ones_as_asking_at_each_time() {
    let mut random = Random(0x0123_4567_89AB_CDEF);
    for _ in 0..300 {
        let mut often = on();
        let mut late = on();
        let (mut first, mut second) = (Vec::new(), Vec::new());
        let mut at = 0;
        for _ in 0..30 {
            let next = at + random.below(HZ);
            // In steps, and only at the times that it names.
            while at < next {
                at = (at + HZ / 64).min(next);
                let due = often.next_event() <= at;
                let events: Vec<Event> = std::iter::from_fn(|| often.event(at)).collect();
                assert!(due || events.is_empty(), "it was too late");
                first.extend(events);
            }
            second.extend(std::iter::from_fn(|| late.event(at)));
            match random.below(4) {
                0 => [&mut often, &mut late].map(|p| p.write_word(at, COMMAND, 8)),
                n => [&mut often, &mut late].map(|p| p.reset_button(at, n != 1)),
            };
            assert_eq!(first, second);
            assert_eq!(state(&often), state(&late));
        }
    }
}

#[test]
fn a_challenge_is_turned_around_and_one_to_a_6105_gets_its_answer_in_place() {
    let mut question = [0; 64];
    (0x30..0x3F).for_each(|n| question[n] = n as u8);
    question[0x3F] = 2;
    let challenge: [u8; n64_cic_6105::LEN] = question[0x30..0x3F].try_into().unwrap();
    for cic in [Cic::C6101, Cic::C6102, Cic::C7102, Cic::C6103, Cic::C6105, Cic::C6106] {
        let mut pif = Pif::new();
        pif.power_on(PowerOn { cic, ..PowerOn::default() });
        end_boot(&mut pif, 0);
        pif.write_block(0, RAM, &question);
        let data = pif.read_block(0, RAM, &mut NoPads).data;
        assert_eq!((&data[..0x30], data[0x3F]), (&[0; 0x30][..], 0));
        let is_6105 = cic == Cic::C6105;
        let want =
            if is_6105 { n64_cic_6105::answer(&challenge) } else { challenge.map(|byte| !byte) };
        assert_eq!(data[0x30..0x3F], want);
        let counts = pif.counts();
        assert_eq!(
            (counts.challenges_6105, counts.other_challenges),
            if is_6105 { (1, 0) } else { (0, 1) }
        );
    }
}

fn rom() -> Vec<u8> {
    let mut rom: Vec<u8> = (0..0x1800).map(|n| (n % 251) as u8).collect();
    rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    rom
}

#[test]
fn the_boot_code_begins_where_it_was_copied_to_with_the_flags_and_the_seed() {
    let rom = rom();
    for (cic, seed) in Cic::CANDIDATES.into_iter().zip([0x3F, 0x78, 0x91, 0x85]) {
        for (region, number) in [(Region::Pal, 0), (Region::Ntsc, 1), (Region::Mpal, 2)] {
            for reset in [false, true] {
                let begin = begin(cic, region, reset, &rom, &Unknown::default());
                assert_eq!(begin.pc, 0xFFFF_FFFF_A400_0040);
                assert_eq!(
                    begin.registers[11], begin.pc,
                    "t3 is a guess: the boot code's own address"
                );
                assert_eq!(
                    (&begin.dmem[..0x40], &begin.dmem[0x40..]),
                    (&[0; 64][..], &rom[0x40..0x1000])
                );
                let want = PiSettings { latency: 64, pulse: 18, page: 7, release: 3 };
                assert_eq!(begin.pi, want, "as official ROMs have them");
                assert_eq!(begin.registers[19..23], [0, number, u64::from(reset), seed]);
                let known = |n| match n {
                    0 => Known::Always,
                    19..=22 => Known::Libdragon,
                    _ => Known::No,
                };
                assert!((0..32).all(|n| begin.known[n] == known(n)));
                // What is not known is 0 by default, but for t3 and the stack pointer, which are guesses of their own
                let default = |n| match n {
                    11 => n64_pif::boot::T3,
                    29 => n64_pif::boot::STACK,
                    _ => 0,
                };
                assert!((0..32).all(|n| (19..23).contains(&n) || begin.registers[n] == default(n)));
            }
        }
    }
}

#[test]
fn what_is_not_known_comes_from_one_place_and_never_changes_what_is() {
    let unknown = Unknown {
        registers: [7; 32],
        dmem: [8; 64],
        imem: [9; 4096],
        pif_ram: [10; 64],
        ..Unknown::default()
    };
    let begin = begin(Cic::C6105, Region::Pal, false, &rom(), &unknown);
    assert_eq!(begin.registers[18..24], [7, 0, 0, 0, 0x91, 7]);
    assert_eq!((begin.registers[0], begin.registers[1]), (0, 7));
    assert_eq!((begin.dmem[63], begin.dmem[64]), (8, 64));
    assert_eq!((begin.imem, begin.pif_ram), ([9; 4096], [10; 64]));
    assert_eq!(Pif::for_trial(Cic::C6105, &begin).read_word(0, RAM), 0x0A0A_0A0A);
    // A game that is too small is filled up with 0.
    let begin =
        n64_pif::boot::begin(Cic::C6102, Region::Ntsc, false, &[1; 70], &Unknown::default());
    assert_eq!((begin.dmem[69], begin.dmem[70]), (1, 0));
}

#[test]
fn the_chips_and_regions_have_the_names_and_letters_that_were_recorded() {
    let names = |region| {
        [Cic::C6101, Cic::C6102, Cic::C7102, Cic::C6103, Cic::C6105, Cic::C6106]
            .map(|c| c.name(region))
    };
    assert_eq!(names(Region::Ntsc), ["6101", "6102", "7102", "6103", "6105", "6106"]);
    assert_eq!(names(Region::Pal), ["6101", "7101", "7102", "7103", "7105", "7106"]);
    for letter in 0..=u8::MAX {
        let want = match letter {
            b'P' | b'D' | b'F' | b'I' | b'S' | b'U' | b'X' | b'Y' => Region::Pal,
            b'B' => Region::Mpal,
            _ => Region::Ntsc,
        };
        assert_eq!(Region::auto(letter), want);
    }
}

#[test]
fn the_setting_wins_then_what_was_kept_for_this_game_and_then_the_first_that_passes() {
    let never = |_| -> Trial { panic!("no trial is needed") };
    let kept = KeptCic { game: "this".into(), cic: Cic::C6106 };
    let by = |cic, by| Choice { cic, by };
    assert_eq!(
        choose(Some(Cic::C6105), "this", Some(&kept), never),
        by(Cic::C6105, ChosenBy::Setting)
    );
    assert_eq!(choose(None, "this", Some(&kept), never), by(Cic::C6106, ChosenBy::Kept));

    let mut tried = Vec::new();
    let choice = choose(None, "another", Some(&kept), |cic| {
        tried.push(cic);
        match cic {
            Cic::C6102 => Trial::NeverGoesOn,
            Cic::C6103 => Trial::TimeIsUp,
            _ => Trial::Passed,
        }
    });
    assert_eq!(choice, by(Cic::C6105, ChosenBy::Trial));
    assert_eq!(tried, [Cic::C6102, Cic::C6103, Cic::C6105]);
    let keep = choice.to_keep("another").unwrap();
    assert_eq!(keep, KeptCic { game: "another".into(), cic: Cic::C6105 });

    let mut tried = 0;
    let nobody = choose(None, "x", None, |_| {
        tried += 1;
        Trial::TimeIsUp
    });
    assert_eq!((nobody, tried), (by(Cic::C6102, ChosenBy::Nobody), 4));
    assert_eq!(nobody.to_keep("x"), None, "only a trial that passed is kept");
    assert_eq!(choose(None, "x", None, |_| Trial::Passed), by(Cic::C6102, ChosenBy::Trial));

    let mut io = StateIo::save();
    keep.clone().section(&mut io);
    let mut io = StateIo::load(io.into_bytes());
    let mut back = KeptCic::default();
    back.section(&mut io);
    assert_eq!((io.failed(), back), (None, keep));
}

/// A console as a player has it: paks, an EEPROM and a clock in use, and a reset under way.
fn busy() -> Pif {
    let mut pif = pif(Eeprom::Auto, ClockSetup::Present);
    pif.plug(0, true);
    pif.plug(2, true);
    let _ = pif.insert(0, Pak::Memory(MemoryPak::new(&[1, 2, 3]).unwrap()));
    let _ = pif.insert(2, Pak::Rumble(RumblePak::default()));
    for port in [0, 2] {
        let _ = ask(&mut pif, 0, port, &[0], 3);
    }
    write_pak(&mut pif, 0, 0x100, &[6; 32]);
    write_pak(&mut pif, 2, 0x8000, &[0x80; 32]);
    write_pak(&mut pif, 2, 0xC000, &[1; 32]);
    let _ = ask(&mut pif, HZ, 4, &[5, 70, 1, 2, 3, 4, 5, 6, 7, 8], 1);
    let _ = ask(&mut pif, HZ, 4, &[8, 0, 0, 0, 0, 0, 5, 6, 0, 0], 1);
    pif.reset_button(HZ, true);
    assert_eq!(pif.event(HZ), Some(Event::ResetWarning));
    assert!(pif.rumbles(2));
    pif
}

#[test]
fn a_trial_is_the_same_each_time_and_changes_nothing_of_the_player_s() {
    let player = busy();
    let before = player.clone();
    let kept = player.battery(HZ);
    let mut pads = Asked(Vec::new(), Pad { buttons: Pad::A, x: 1, y: 2 });
    assert_eq!(pads.pad(0).x, 1);
    pads.0.clear();

    let trial = |cic| {
        let start = begin(cic, Region::Ntsc, false, &rom(), &Unknown::default());
        let mut pif = Pif::for_trial(cic, &start);
        // All that a game can do here, up to the end of the boot and after it.
        let mut seen = Vec::new();
        pif.write_word(0, COMMAND, 8);
        for at in (0..TRIAL_CYCLES).step_by(HZ as usize) {
            for (channel, sent) in
                [(0, &[1][..]), (4, &[5, 99, 1, 2, 3, 4, 5, 6, 7, 8]), (4, &[7, 2])]
            {
                seen.push(ask(&mut pif, at, channel, sent, 8));
            }
        }
        (pif.boot_ended(), seen, state(&pif))
    };
    let results = Cic::CANDIDATES.map(trial);
    assert_eq!(results, Cic::CANDIDATES.map(trial));
    assert!(results.iter().all(|r| r.0 && r.1[0] == (vec![0xEE; 8], 0x80)), "no one is plugged in");
    assert_eq!((player.battery(HZ), &player), (kept, &before));
    assert!(pads.0.is_empty() && NoPads.pad(0) == Pad::default());
}

#[test]
fn a_state_goes_on_exactly_as_the_console_did() {
    let mut random = Random(555);
    for _ in 0..60 {
        let mut first = busy();
        let mut second = on();
        let _ = second.insert(1, Pak::Memory(MemoryPak::default()));
        let (changes, pak) = (second.battery_changes(), MemoryPak::default().changes());
        load(&mut second, state(&first)).unwrap();
        assert_ne!(second.battery_changes(), changes);
        let Some(Pak::Memory(loaded)) = second.pak(0) else { panic!("it was a Controller Pak") };
        assert_ne!(loaded.changes(), pak, "the app has to look at the pak again");
        assert_eq!(second.battery(2 * HZ), first.battery(2 * HZ));
        let mut at = HZ;
        for _ in 0..40 {
            at += random.below(HZ);
            let data: [u8; 64] = std::array::from_fn(|_| random.next() as u8);
            let choice = random.below(5);
            let mut results = Vec::new();
            for pif in [&mut first, &mut second] {
                let mut pads = [Pad { buttons: data[0].into(), x: data[1] as i8, y: 9 }; 4];
                results.push(match choice {
                    0 => format!("{:?}", pif.event(at)),
                    1 => {
                        pif.reset_button(at, data[0] & 1 != 0);
                        pif.write_word(at, COMMAND, 8);
                        format!("{}", pif.next_event())
                    }
                    2 => format!("{:?}", ask(pif, at, 4, &[7, data[0]], 9)),
                    3 => format!("{:?}", read_pak_if_booted(pif)),
                    _ => {
                        let frame = [1, 4, 1, 0, 0, 0, 0, 0xFF, 0, 1, 4, 1, 0, 0, 0, 0, 0, 2, 8, 4];
                        pif.write_block(at, RAM, &block(&frame, 1));
                        format!("{:?}", pif.read_block(at, RAM, &mut pads))
                    }
                });
            }
            assert_eq!(results[0], results[1]);
            assert_eq!(state(&first), state(&second));
        }
    }
}

fn read_pak_if_booted(pif: &mut Pif) -> Option<([u8; 32], u8)> {
    pif.boot_ended().then(|| read_pak(pif, 0, 0x100))
}

#[test]
fn a_loaded_state_goes_on_from_its_own_clock_and_the_next_power_on_from_the_player_s() {
    let mut pif = pif(Eeprom::Nothing, ClockSetup::Present);
    let read = |pif: &mut Pif, at| ask(pif, at, 4, &[7, 2], 8).0;
    let saved = state(&pif);
    let then = read(&mut pif, HZ);
    let mut later = Pif::new();
    let time = Some(LocalTime(1_000_000_000));
    let start =
        PowerOn { time, clock: ClockSetup::Present, eeprom: Eeprom::Nothing, ..PowerOn::default() };
    later.power_on(start);
    end_boot(&mut later, 0);
    let now = read(&mut later, HZ);
    assert_ne!(now, then);
    load(&mut later, saved).unwrap();
    assert_eq!(read(&mut later, HZ), then);
    let battery = later.battery(HZ);
    later.power_on(start);
    end_boot(&mut later, 0);
    assert_eq!(read(&mut later, HZ), now);
    let mut other = Pif::new();
    other.load_battery(&battery).unwrap();
    other.power_on(start);
    end_boot(&mut other, 0);
    assert_eq!(read(&mut other, HZ), now);
}

#[test]
fn a_damaged_state_never_panics_and_what_it_leaves_can_be_used() {
    let mut random = Random(0xABCD);
    let good = state(&busy());
    for _ in 0..1500 {
        let mut bad = good.clone();
        for _ in 0..=random.below(4) {
            // The registers are at both ends of the state, and the paks and the EEPROM are in between.
            let at = match random.below(3) {
                0 => random.below(160) as usize,
                1 => bad.len() - 1 - random.below(2200) as usize,
                _ => random.below(bad.len() as u64) as usize,
            };
            bad[at] = random.next() as u8;
        }
        bad.truncate(bad.len() - random.below(2) as usize * random.below(3000) as usize);
        let mut pif = on();
        let _ = load(&mut pif, bad);
        let mut outside = Asked(Vec::new(), Pad { buttons: 0xFFFF, x: -128, y: 127 });
        for _ in 0..20 {
            let at = random.next();
            let _ = pif.read_block(at, RAM, &mut outside);
            let _ = (pif.event(at), pif.battery(at), pif.next_event());
            pif.write_word(at, COMMAND, 9);
            let _ =
                ask(&mut pif, at, 4, &[8, 2, 0x99, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 1);
            let _ = ask(&mut pif, at, 4, &[7, 2], 9);
        }
        let battery = pif.battery(0);
        pif.load_battery(&battery).unwrap();
        pif.power_on(PowerOn::default());
    }
}

/// Battery data of version 1, written down here and not by the crate. Newer builds have to read it.
fn version_1(eeprom: &[u8]) -> Vec<u8> {
    let mut io = StateIo::save();
    io.section(*b"PSAV", 1, |io, _| {
        for byte in [1_u8, 1, 1] {
            io.io(&mut { byte }); // The EEPROM was used, is large, and was written to.
        }
        io.blob(&mut eeprom.to_vec());
        io.io(&mut [1_u8, 3, 4, 0x11, 0x22]); // The clock was used, and is protected and stopped.
        io.io(&mut [8_u8, 7, 6, 5, 4, 3, 2, 1]);
        io.io(&mut 5_i64); // Its offset, and the 2nd of January in 1900, at 00:00:09.
        io.io(&mut 86_409_i64);
        io.io(&mut 250_u8); // Days of the week from outside the range: 250 is 5 more.
        io.io(&mut -1_i64);
    });
    io.into_bytes()
}

#[test]
fn battery_data_of_version_1_is_read_and_what_is_missing_is_empty() {
    let mut pif = Pif::new();
    pif.load_battery(&version_1(&[0x77; 8 * 70])).unwrap();
    pif.power_on(PowerOn { eeprom: Eeprom::K16, clock: ClockSetup::Auto, ..PowerOn::default() });
    end_boot(&mut pif, 0);
    assert!(pif.eeprom_found().large && pif.eeprom_found().written);
    assert_eq!(ask(&mut pif, 0, 4, &[4, 69], 8).0, [0x77; 8]);
    assert_eq!(ask(&mut pif, 0, 4, &[4, 70], 8).0, [0xFF; 8]);
    assert_eq!(ask(&mut pif, 0, 4, &[7, 0], 9).0, [3, 4, 0, 0, 0x11, 0x22, 0, 0, 0x80]);
    assert_eq!(ask(&mut pif, 0, 4, &[7, 1], 8).0, [8, 7, 6, 5, 4, 3, 2, 1]);
    // The 2nd was a Tuesday, and 5 days more is a Sunday.
    assert_eq!(ask(&mut pif, HZ, 4, &[7, 2], 8).0, [9, 0, 0x80, 2, 0, 1, 0, 0]);
}

#[test]
fn battery_data_comes_back_the_same_and_bad_data_changes_nothing() {
    let pif = busy();
    let good = pif.battery(3 * HZ);
    let mut other = Pif::new();
    let before = other.battery_changes();
    other.load_battery(&good).unwrap();
    assert_ne!(other.battery_changes(), before);
    other.power_on(PowerOn::default());
    assert_eq!(other.battery(0), good);

    let unchanged = other.clone();
    let mut newer = good.clone();
    newer[4] = 2;
    let mut name = good.clone();
    name[0] = b'Q';
    let twice = [good.clone(), good.clone()].concat();
    for bad in [newer, name, twice, Vec::new(), version_1(&[1; 2049])] {
        assert!(other.load_battery(&bad).is_err());
        assert_eq!(other, unchanged);
    }
    for length in 0..good.len() {
        assert!(other.load_battery(&good[..length]).is_err());
    }
    assert_eq!(other, unchanged);
}

#[test]
fn the_battery_s_counter_shows_each_change_and_the_counts_are_in_no_state() {
    let mut pif = pif(Eeprom::Auto, ClockSetup::Auto);
    let mut seen = pif.battery_changes();
    let mut changed =
        |pif: &Pif| pif.battery_changes() != std::mem::replace(&mut seen, pif.battery_changes());
    let _ = ask(&mut pif, 0, 4, &[0], 3);
    assert!(!changed(&pif));
    for sent in [
        &[4, 1][..],
        &[5, 1, 1, 1, 1, 1, 1, 1, 1, 1],
        &[4, 64],
        &[6],
        &[8, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ] {
        let _ = ask(&mut pif, HZ, 4, sent, 1);
        assert!(changed(&pif), "{sent:02X?}");
    }
    for sent in [&[4, 1][..], &[4, 64], &[6], &[7, 0]] {
        let _ = ask(&mut pif, HZ, 4, sent, 1);
        assert!(!changed(&pif), "{sent:02X?}");
    }
    assert_ne!(pif.counts(), &n64_pif::Counts::default());
    let mut other = on();
    load(&mut other, state(&pif)).unwrap();
    assert_eq!((state(&other), other.counts()), (state(&pif), &n64_pif::Counts::default()));
    pif.power_on(PowerOn::default());
    assert_eq!(pif.counts(), &n64_pif::Counts::default());
}

#[test]
fn power_on_keeps_what_is_plugged_in_and_turns_the_motor_off() {
    let mut pif = busy();
    pif.power_on(PowerOn::default());
    assert!(pif.plugged(0) && pif.plugged(2) && !pif.plugged(1) && !pif.plugged(9));
    assert!(!pif.rumbles(2) && !pif.warns_of_reset());
    end_boot(&mut pif, 0);
    assert_eq!(ask(&mut pif, 0, 0, &[0], 3).0, [5, 0, 3], "the pak is a new one");
    assert_eq!(read_pak(&mut pif, 0, 0x100).0, [6; 32]);
    assert_eq!(read_pak(&mut pif, 0, 0).0[..4], [1, 2, 3, 0]);
}

/// What one value is saved as.
fn saved<T: Stateful>(mut value: T) -> Vec<u8> {
    let mut io = StateIo::save();
    io.io(&mut value);
    io.into_bytes()
}

/// `n64-cart` has a test like this for its own kinds. A new kind goes last, and no number changes.
#[test]
fn each_kind_is_saved_as_the_recorded_number() {
    let eeprom = [Eeprom::Auto, Eeprom::Nothing, Eeprom::K4, Eeprom::K16];
    assert_eq!(eeprom.map(saved), [[0], [1], [2], [3]]);
    let clock = [ClockSetup::Auto, ClockSetup::Nothing, ClockSetup::Present];
    assert_eq!(clock.map(saved), [[0], [1], [2]]);
    let cic = [Cic::C6101, Cic::C6102, Cic::C7102, Cic::C6103, Cic::C6105, Cic::C6106];
    assert_eq!(cic.map(saved), [[0], [1], [2], [3], [4], [5]]);
    assert_eq!([Region::Ntsc, Region::Pal, Region::Mpal].map(saved), [[0], [1], [2]]);
    let found = n64_pif::EepromFound { used: true, large: false, written: true };
    assert_eq!(saved(found), [1, 0, 1], "used, large, and written");
    assert_eq!(saved(Pak::None), [0]);
    assert_eq!(saved(Pak::Memory(MemoryPak::default()))[..2], [1, 0]);
    assert_eq!(saved(Pak::Rumble(RumblePak::default())), [2, 0, 0]);
}

/// When this fails, the layout has changed: give the section a new version, go on reading the older one, and
/// record the new number here. The state has a Controller Pak, a Rumble Pak and two empty ports.
#[test]
fn the_layout_of_the_state_is_the_recorded_one() {
    let mut io = StateIo::probe();
    busy().state(&mut io);
    assert!(io.shape().starts_with("PIF v1{"));
    assert_eq!(io.shape_hash(), LAYOUT);
}
const LAYOUT: u64 = 8_050_754_714_046_588_377;
