//! Finding out what a game saves to, and keeping it.

mod common;

use common::{CHIPS, REGISTER, Random, SAVES, cart, command, file, program, read, state};
use forge_state::{StateIo, Stateful};
use n64_cart::{
    Cart, Chip, EepromFound, EepromSetup, FlashChip, Parallel, Rom, SaveKind, Setup, setup,
};

const CHIP: FlashChip = FlashChip::Mx29L1100;
const NO_EEPROM: EepromFound = EepromFound { used: false, large: false, written: false };

fn auto() -> Cart {
    cart(Parallel::Auto, CHIP)
}

#[test]
fn an_unknown_chip_reads_as_an_empty_one_of_either_kind_would() {
    let mut cart = auto();
    assert_eq!(read::<64>(&mut cart, 0, SAVES + 0x100), [0xFF; 64]);
    assert_eq!((cart.chip(), cart.counts().unknown_reads), (None, 1));
    // So what a game read before it was known is still there after.
    cart.write(0, SAVES, 0, &[1, 2, 3, 4]);
    assert_eq!(read::<4>(&mut cart, 0, SAVES + 0x100), [0xFF; 4]);
    let mut cart = auto();
    command(&mut cart, 0, 0xF000_0000);
    assert_eq!(read::<4>(&mut cart, 0, SAVES + 0x100), [0xFF; 4]);
}

#[test]
fn a_write_shows_sram_and_is_kept() {
    let mut cart = auto();
    cart.write(0, SAVES + 0x7FFC, 0, &[1, 2, 3, 4, 5, 6]);
    assert_eq!((cart.chip(), cart.found_was_written()), (Some(Chip::Sram), true));
    assert_eq!(read::<6>(&mut cart, 0, SAVES + 0x7FFC), [1, 2, 3, 4, 0x7F, 0xFC]);
    // Nothing wraps around, so nothing is overwritten.
    assert_eq!(read::<2>(&mut cart, 0, SAVES), [0xFF; 2]);
    cart.write(0, SAVES + 0x4_0000, 0, &[9; 8]);
    let counts = cart.counts();
    assert_eq!((counts.outside_reads, counts.outside_writes), (1, 2));
    assert_eq!((counts.outside_lowest, counts.outside_highest), (SAVES + 0x7FFC, SAVES + 0x4_0000));
}

#[test]
fn each_command_shows_flashram_and_nothing_like_one_does() {
    let commands = [
        0x3C00_0000_u32,
        0x4B00_0000,
        0x4B00_03FF,
        0x7800_0000,
        0xA500_0000,
        0xB400_0000,
        0xD200_0000,
        0xE100_0000,
        0xF000_0000,
    ];
    for word in commands {
        let mut cart = auto();
        command(&mut cart, 0, word);
        assert_eq!((cart.chip(), cart.counts().found_flash), (Some(Chip::Flash), 1), "{word:08X}");
    }
    for word in [0, 0x8700_0000, 0xF000_0001, 0xA500_0400, 0x0000_00F0, 0xFFFF_FFFF_u32] {
        let mut cart = auto();
        command(&mut cart, 0, word);
        assert_eq!((cart.chip(), cart.counts().found_flash), (None, 0), "{word:08X}");
    }
    let mut cart = auto();
    cart.write(0, REGISTER + 4, 0, &0xF000_0000_u32.to_be_bytes());
    cart.write(0, 0x0803_0000, 0, &0xF000_0000_u32.to_be_bytes());
    assert_eq!((cart.chip(), cart.counts().outside_writes), (None, 2));
}

#[test]
fn a_chip_is_only_quiet_until_the_game_writes_there() {
    let mut cart = cart(Parallel::Quiet, CHIP);
    assert_eq!(read::<4>(&mut cart, 0, SAVES + 0x24), [0, 0x24, 0, 0x24]);
    assert_eq!((cart.chip(), cart.counts().quiet_reads), (None, 1));
    let mut flash = cart.clone();
    cart.write(0, SAVES, 0, &[1, 2]);
    assert_eq!((cart.chip(), read::<4>(&mut cart, 0, SAVES)), (Some(Chip::Sram), [1, 2, 255, 255]));
    command(&mut flash, 0, 0xE100_0000);
    assert_eq!(read::<4>(&mut flash, 0, SAVES), [0x11, 0x11, 0x80, 0x01]);
}

#[test]
fn a_choice_is_never_changed_by_what_the_game_does() {
    let mut none = cart(Parallel::Nothing, CHIP);
    none.write(0, SAVES, 0, &[1, 2, 3, 4]);
    command(&mut none, 0, 0xE100_0000);
    assert_eq!(read::<4>(&mut none, 0, SAVES + 8), [0, 8, 0, 8]);
    assert_eq!((none.counts().nothing_writes, none.counts().nothing_reads), (2, 1));
    let mut sram = cart(Parallel::Fixed(Chip::Sram), CHIP);
    command(&mut sram, 0, 0xE100_0000);
    assert_eq!((sram.chip(), sram.found()), (Some(Chip::Sram), None));
    let mut flash = cart(Parallel::Fixed(Chip::Flash), CHIP);
    flash.write(0, SAVES, 0, &[1, 2, 3, 4]);
    assert_eq!(read::<4>(&mut flash, 0, SAVES), [0xFF; 4]);
    assert_eq!((flash.chip(), flash.found()), (Some(Chip::Flash), None));
}

#[test]
fn the_choice_wins_then_the_homebrew_header_and_then_what_was_found() {
    let eeprom = |eeprom| Setup { parallel: Parallel::Nothing, eeprom };
    let chip = |c| Setup { parallel: Parallel::Fixed(c), eeprom: EepromSetup::Nothing };
    let all = [
        (SaveKind::Nothing, eeprom(EepromSetup::Nothing)),
        (SaveKind::Eeprom4k, eeprom(EepromSetup::K4)),
        (SaveKind::Eeprom16k, eeprom(EepromSetup::K16)),
        (SaveKind::Sram, chip(Chip::Sram)),
        (SaveKind::Flash, chip(Chip::Flash)),
    ];
    let mut homebrew = file(0x1000);
    homebrew[0x3C..0x40].copy_from_slice(&[b'E', b'D', 0, 0x50]);
    let mut cart = Cart::new(std::sync::Arc::new(Rom::from_file(homebrew).unwrap()));
    cart.power_on(Parallel::Auto, CHIP);
    cart.write(0, SAVES, 0, &[1, 2]);
    let large = EepromFound { used: true, large: true, written: true };
    assert_eq!(setup(&cart, large), chip(Chip::Flash), "as its developer says");
    for (kind, want) in all {
        cart.set_choice(Some(kind));
        assert_eq!(setup(&cart, large), want);
    }
}

#[test]
fn a_bus_looks_empty_only_when_nothing_was_found_there_and_the_other_was_written_to() {
    let used = EepromFound { used: true, ..NO_EEPROM };
    let written = EepromFound { used: true, written: true, large: false };
    let large = EepromFound { large: true, ..used };
    let mut cart = auto();
    assert_eq!(setup(&cart, NO_EEPROM), Setup::default());
    assert_eq!(setup(&cart, used), Setup::default());
    assert_eq!(setup(&cart, large).eeprom, EepromSetup::K16);
    assert_eq!(setup(&cart, written).parallel, Parallel::Quiet);
    // A command alone finds FlashRAM, and is no write.
    command(&mut cart, 0, 0xE100_0000);
    assert_eq!(setup(&cart, NO_EEPROM), Setup::default());
    assert_eq!(setup(&cart, written), Setup::default());
    program(&mut cart, 0, 0, &[1; 128]);
    let empty = Setup { parallel: Parallel::Auto, eeprom: EepromSetup::Nothing };
    assert_eq!(setup(&cart, NO_EEPROM), empty);
    assert_eq!(setup(&cart, used), Setup::default(), "a game that used its EEPROM keeps it");
}

#[test]
fn every_chip_keeps_its_memory_when_the_type_changes_and_changes_back() {
    let mut cart = auto();
    cart.write(0, SAVES, 0, b"in SRAM!");
    let at = program(&mut cart, 0, 0, &[0x42; 128]);
    assert_eq!((cart.chip(), cart.counts().sram_became_flash), (Some(Chip::Flash), 1));
    assert_eq!(read::<8>(&mut cart, at, SAVES), [0x42; 8]);

    let mut other = auto();
    for _ in 0..2 {
        other.load_battery(&cart.battery()).unwrap();
        other.set_choice(Some(SaveKind::Sram));
        other.power_on(setup(&other, NO_EEPROM).parallel, CHIP);
        assert_eq!(&read::<8>(&mut other, 0, SAVES), b"in SRAM!");
        cart.load_battery(&other.battery()).unwrap();
        assert_eq!(cart.choice(), Some(SaveKind::Sram), "the choice is kept with the save");
        for choice in [Some(SaveKind::Nothing), Some(SaveKind::Eeprom4k), None] {
            cart.set_choice(choice);
            cart.power_on(setup(&cart, NO_EEPROM).parallel, CHIP);
            cart.load_battery(&cart.battery()).unwrap();
        }
        assert_eq!(cart.chip(), Some(Chip::Flash));
        assert_eq!(read::<8>(&mut cart, 0, SAVES), [0x42; 8]);
    }
}

/// Battery data of version 1, written down here and not by the crate. Newer builds have to read it.
fn version_1(sram: &[u8], flash: &[u8]) -> Vec<u8> {
    let mut io = StateIo::save();
    io.section(*b"CSAV", 1, |io, _| {
        for byte in [1, 3, 1, 0, 1] {
            io.io(&mut { byte as u8 }); // The choice is SRAM, SRAM was found, and it was written to.
        }
        io.blob(&mut sram.to_vec());
        io.io(&mut !flash.is_empty());
        io.blob(&mut flash.to_vec());
    });
    io.into_bytes()
}

#[test]
fn battery_data_of_version_1_and_shorter_memory_are_read_and_the_rest_is_empty() {
    let mut cart = auto();
    cart.load_battery(&version_1(&[7; 0x7000], &[8; 100])).unwrap();
    assert_eq!((cart.choice(), cart.found()), (Some(SaveKind::Sram), Some(Chip::Sram)));
    assert_eq!(read::<4>(&mut cart, 0, SAVES + 0x6FFE), [7, 7, 0xFF, 0xFF]);
    cart.power_on(Parallel::Fixed(Chip::Flash), FlashChip::Mn63F8Mpn);
    assert_eq!(read::<4>(&mut cart, 0, SAVES + 98), [8, 8, 0xFF, 0xFF]);
    assert_eq!(cart.battery()[..16 + 5], version_1(&[7; 0x8000], &[8; 0x2_0000])[..16 + 5]);
}

#[test]
fn battery_data_that_cannot_be_read_changes_nothing() {
    let mut cart = auto();
    cart.write(0, SAVES, 0, &[1, 2, 3, 4]);
    let before = cart.clone();
    let good = cart.battery();
    let mut newer = good.clone();
    newer[4] = 2;
    let mut other = good.clone();
    other[0] = b'X';
    let mut bad_choice = good.clone();
    bad_choice[16] = 1;
    bad_choice.insert(17, 99);
    let length = u64::from_le_bytes(bad_choice[8..16].try_into().unwrap()) + 1;
    bad_choice[8..16].copy_from_slice(&length.to_le_bytes());
    let twice = [good.clone(), good.clone()].concat();
    let too_large = [version_1(&[1; 0x8001], &[]), version_1(&[], &[1; 0x2_0001])];
    for bad in [newer, other, bad_choice, twice, Vec::new()].iter().chain(&too_large) {
        assert!(cart.load_battery(bad).is_err());
        assert_eq!(cart, before);
    }
    for length in (0..good.len()).step_by(997).chain([good.len() - 1]) {
        assert!(cart.load_battery(&good[..length]).is_err());
        assert_eq!(cart, before);
    }
    cart.load_battery(&good).unwrap();
}

#[test]
fn battery_data_comes_back_the_same_and_its_counter_shows_each_change() {
    let mut cart = auto();
    let empty = cart.battery();
    let mut seen = cart.battery_changes();
    let mut changed = |cart: &Cart| {
        cart.battery_changes() != std::mem::replace(&mut seen, cart.battery_changes())
    };
    read::<64>(&mut cart, 0, SAVES);
    assert!(!changed(&cart));
    cart.write(0, SAVES + 2, 0, &[1, 2]);
    assert!(changed(&cart));
    command(&mut cart, 0, 0xD200_0000);
    assert!(changed(&cart));
    program(&mut cart, 0, 5, &[3; 128]);
    assert!(changed(&cart));
    cart.set_choice(Some(SaveKind::Flash));
    assert!(changed(&cart));
    cart.set_choice(Some(SaveKind::Flash));
    assert!(!changed(&cart));
    let mut back = auto();
    for kept in [cart.battery(), empty] {
        back.load_battery(&kept).unwrap();
        assert_eq!(back.battery(), kept);
    }
}

/// Something that a game could do, anywhere that it can matter.
fn access(random: &mut Random) -> (u32, usize) {
    let base = random.pick(&[
        SAVES,
        SAVES,
        SAVES + 0x7FC0,
        SAVES + 0xFFE0,
        REGISTER,
        REGISTER,
        SAVES + 0x1_FFC0,
        SAVES + 0x2_0000,
        0x1000_1FC0,
        0x0FFF_FFF0,
    ]);
    let size = random.pick(&[2, 4, 4, 8, 64, 128, 300]);
    (base + 2 * random.below(16) as u32 * (random.below(2) as u32), size)
}

fn some_data(random: &mut Random, size: usize) -> Vec<u8> {
    let commands = [0x3Cu8, 0x4B, 0x78, 0xA5, 0xB4, 0xD2, 0xE1, 0xF0];
    let mut data: Vec<u8> = (0..size).map(|_| random.next() as u8).collect();
    if random.below(4) != 0 {
        data.iter_mut().for_each(|b| *b = 0);
        data[0] = random.pick(&commands);
        data[3.min(size - 1)] = random.next() as u8 * (random.below(2) as u8);
    }
    data
}

#[test]
fn a_latched_stretch_gives_the_same_data_and_state_in_any_pieces() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let setups = [
        Parallel::Auto,
        Parallel::Auto,
        Parallel::Quiet,
        Parallel::Nothing,
        Parallel::Fixed(Chip::Sram),
        Parallel::Fixed(Chip::Flash),
    ];
    for round in 0..600 {
        let chip = random.pick(&CHIPS);
        let mut whole = cart(random.pick(&setups), chip);
        let mut pieces = whole.clone();
        let mut at = 0;
        for _ in 0..60 {
            at += random.pick(&[0, 1, 5000, 300_000, 20_000_000]);
            let (address, size) = access(&mut random);
            // 600 rounds with pieces of any size, odd ones too, and empty ones.
            let mut cuts: Vec<usize> =
                (0..random.below(5)).map(|_| random.below(size as u64 + 1) as usize).collect();
            cuts.extend([0, size]);
            cuts.sort_unstable();
            if random.below(2) == 0 {
                let data = some_data(&mut random, size);
                whole.write(at, address, 0, &data);
                for cut in cuts.windows(2) {
                    pieces.write(at, address, cut[0] as u32, &data[cut[0]..cut[1]]);
                }
            } else {
                let (mut one, mut many) = (vec![0x55; size], vec![0xAA; size]);
                whole.read(at, address, 0, &mut one);
                for cut in cuts.windows(2) {
                    pieces.read(at, address, cut[0] as u32, &mut many[cut[0]..cut[1]]);
                }
                assert_eq!(one, many, "round {round}, {size} bytes at {address:08X}");
            }
            assert_eq!(state(&whole), state(&pieces), "round {round}, {size} at {address:08X}");
        }
    }
}

#[test]
fn a_read_gives_the_same_until_the_next_change() {
    let mut random = Random(77);
    for _ in 0..300 {
        let mut cart = cart(Parallel::Auto, random.pick(&CHIPS));
        let mut at = 0;
        for _ in 0..40 {
            at += random.below(3_000_000);
            let (address, size) = access(&mut random);
            let data = some_data(&mut random, size);
            cart.write(at, address, 0, &data);
            let next = cart.next_change(at);
            assert!(next > at);
            let last = if next == u64::MAX { at + 1_000_000_000 } else { next - 1 };
            for later in [at + 1, at + (last - at) / 2, last] {
                let (address, size) = access(&mut random);
                let (mut now, mut then) = (vec![0; size], vec![0; size]);
                cart.clone().read(at, address, 0, &mut now);
                cart.clone().read(later.min(last), address, 0, &mut then);
                assert_eq!(now, then);
            }
        }
    }
}

#[test]
fn a_state_goes_on_exactly_as_the_console_did_and_leaves_the_choice_alone() {
    let mut random = Random(4242);
    for _ in 0..100 {
        let mut first = cart(Parallel::Auto, random.pick(&CHIPS));
        let mut at = 0;
        let mut step = |cart: &mut [&mut Cart], at: u64| {
            let (address, size) = access(&mut random);
            let data = some_data(&mut random, size);
            let mut results = Vec::new();
            for cart in cart {
                cart.write(at, address, 0, &data);
                let mut back = vec![0; size];
                cart.read(at, address & !0x1_0000, 0, &mut back);
                results.push(back);
            }
            results.dedup();
            assert_eq!(results.len(), 1);
        };
        for _ in 0..20 {
            at += 100_000;
            step(&mut [&mut first], at);
        }
        let mut second = auto();
        second.set_choice(Some(SaveKind::Eeprom4k));
        let before = second.battery_changes();
        let mut io = StateIo::load(state(&first));
        second.state(&mut io);
        assert_eq!(io.failed(), None);
        assert_eq!(second.choice(), Some(SaveKind::Eeprom4k));
        assert_ne!(second.battery_changes(), before, "the app has to look at the saves again");
        for _ in 0..20 {
            at += 100_000;
            step(&mut [&mut first, &mut second], at);
            assert_eq!(state(&first), state(&second));
        }
    }
}

#[test]
fn a_damaged_state_never_panics_and_what_it_leaves_can_be_used() {
    let mut random = Random(31337);
    let mut cart = auto();
    program(&mut cart, 0, 3, &[9; 128]);
    let good = state(&cart);
    for _ in 0..300 {
        let mut bad = good.clone();
        for _ in 0..=random.below(3) {
            // The first bytes, and the registers at the end, matter more than the memories.
            let at = match random.below(3) {
                0 => random.below(24) as usize,
                1 => bad.len() - 1 - random.below(160) as usize,
                _ => random.below(bad.len() as u64) as usize,
            };
            bad[at] = random.next() as u8;
        }
        bad.truncate(bad.len() - random.below(2) as usize * random.below(200) as usize);
        let mut io = StateIo::load(bad);
        let mut other = auto();
        other.state(&mut io);
        for _ in 0..30 {
            let (address, size) = access(&mut random);
            let mut data = some_data(&mut random, size);
            other.write(random.next(), address, 0, &data);
            other.read(random.next(), address, 0, &mut data);
        }
        let _ = (other.battery(), other.next_change(random.next()));
    }
}

#[test]
fn the_counts_are_in_no_state_and_start_again_at_power_on() {
    let mut cart = auto();
    let before = state(&cart);
    read::<4>(&mut cart, 0, SAVES);
    assert_eq!((state(&cart), cart.counts().unknown_reads), (before, 1));
    let battery = cart.battery();
    cart.power_on(Parallel::Auto, CHIP);
    assert_eq!((cart.battery(), cart.counts()), (battery, &n64_cart::Counts::default()));
}

#[test]
fn power_on_turns_flashram_back_to_its_memory_and_keeps_what_is_in_it() {
    let mut cart = cart(Parallel::Auto, CHIP);
    let at = program(&mut cart, 0, 0, &[6; 128]);
    command(&mut cart, at, 0xB400_0000);
    cart.write(at, SAVES, 0, &[1; 8]);
    command(&mut cart, at, 0x3C00_0000);
    cart.power_on(Parallel::Auto, CHIP);
    assert_eq!(read::<8>(&mut cart, 0, SAVES), [6; 8]);
    command(&mut cart, 0, 0x7800_0000);
    assert_eq!(cart.counts().flash_ignored, 1);
    command(&mut cart, 0, 0xB400_0000);
    assert_eq!(read::<8>(&mut cart, 0, SAVES), [0xFF; 8]);
}

#[test]
fn a_cartridge_for_a_trial_shares_only_the_rom_with_the_player_s() {
    let mut player = auto();
    player.write(0, SAVES, 0, b"a save");
    program(&mut player, 0, 1, &[3; 128]);
    let before = player.clone();
    let mut trial = Cart::new(player.rom().clone());
    trial.power_on(Parallel::Auto, CHIP);
    assert_eq!((trial.chip(), read::<4>(&mut trial, 0, SAVES)), (None, [0xFF; 4]));
    trial.write(0, SAVES, 0, b"others");
    program(&mut trial, 0, 1, &[4; 128]);
    trial.set_choice(Some(SaveKind::Nothing));
    assert_eq!((&player, player.battery()), (&before, before.battery()));
}

/// What one value is saved as.
fn saved<T: Stateful>(mut value: T) -> Vec<u8> {
    let mut io = StateIo::save();
    io.io(&mut value);
    io.into_bytes()
}

/// `n64-pif` has a test like this for its own kinds. A new kind goes last, and no number changes.
#[test]
fn each_kind_is_saved_as_the_recorded_number() {
    let kinds = [
        SaveKind::Nothing,
        SaveKind::Eeprom4k,
        SaveKind::Eeprom16k,
        SaveKind::Sram,
        SaveKind::Flash,
    ];
    assert_eq!(kinds.map(saved), [[0], [1], [2], [3], [4]]);
    assert_eq!([Chip::Sram, Chip::Flash].map(saved), [[0], [1]]);
    let parallel = [
        Parallel::Auto,
        Parallel::Quiet,
        Parallel::Nothing,
        Parallel::Fixed(Chip::Sram),
        Parallel::Fixed(Chip::Flash),
    ];
    assert_eq!(parallel.map(saved), [[0], [1], [2], [3], [4]]);
    let eeprom = [EepromSetup::Auto, EepromSetup::Nothing, EepromSetup::K4, EepromSetup::K16];
    assert_eq!(eeprom.map(saved), [[0], [1], [2], [3]], "as n64-pif's Eeprom");
    assert_eq!(CHIPS.map(saved), [[0], [1]]);
    let found = EepromFound { used: true, large: false, written: true };
    assert_eq!(saved(found), [1, 0, 1], "used, large, and written, as n64-pif's");
    assert_eq!(saved(Some(Chip::Flash)), [1, 1]);
}

/// When this fails, the layout has changed: give the section a new version, go on reading the older one, and
/// record the new number here.
#[test]
fn the_layout_of_the_state_is_the_recorded_one() {
    let mut io = StateIo::probe();
    auto().state(&mut io);
    assert!(io.shape().starts_with("CARTv1{1,opt(1,)1,1,"), "{}", &io.shape()[..40]);
    assert_eq!(io.shape_hash(), LAYOUT);
}
const LAYOUT: u64 = 4_041_173_900_487_869_433;

#[test]
fn listed_japanese_eeprom16k_titles_resolve_to_k16() {
    for code in [b"N3DJ", b"ND2J", b"NEVJ"] {
        let mut rom = file(4096);
        rom[0x3B..0x3F].copy_from_slice(code);
        let cart = Cart::new(std::sync::Arc::new(Rom::from_file(rom).unwrap()));
        assert_eq!(
            setup(&cart, NO_EEPROM).eeprom,
            EepromSetup::K16,
            "code {:?} must default to 16 Kbit EEPROM",
            std::str::from_utf8(code)
        );
    }
}
