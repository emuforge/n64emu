//! Controllers, paks, the EEPROM and the clock.

mod common;

use common::{Asked, ask, end_boot, pif, read_pak, run, with_checksum, write_pak};
use n64_pif::{
    ClockSetup, Eeprom, LocalTime, MemoryPak, Pad, Pak, Pif, PowerOn, RumblePak, address_checksum,
    data_checksum,
};

fn controller() -> Pif {
    let mut pif = pif(Eeprom::Nothing, ClockSetup::Nothing);
    pif.plug(0, true);
    pif
}

fn status(pif: &mut Pif) -> u8 {
    let (data, error) = ask(pif, 0, 0, &[0], 3);
    assert_eq!((&data[..2], error), (&[5, 0][..], 0));
    data[2]
}

fn poll(pif: &mut Pif, pad: Pad) -> [u8; 4] {
    let (data, _) = run(pif, 0, &[1, 4, 1, 0, 0, 0, 0], &mut Asked(Vec::new(), pad));
    data[3..7].try_into().unwrap()
}

#[test]
fn the_buttons_are_in_the_order_of_the_picture_of_the_reply() {
    let order = [
        Pad::A,
        Pad::B,
        Pad::Z,
        Pad::START,
        Pad::UP,
        Pad::DOWN,
        Pad::LEFT,
        Pad::RIGHT,
        0,
        0,
        Pad::L,
        Pad::R,
        Pad::C_UP,
        Pad::C_DOWN,
        Pad::C_LEFT,
        Pad::C_RIGHT,
    ];
    let mut pif = controller();
    for (button, n) in order.into_iter().zip(0..) {
        if button == 0 {
            continue;
        }
        let want: u16 = 0x8000 >> n;
        assert_eq!(button, want);
        let [high, low] = want.to_be_bytes();
        assert_eq!(poll(&mut pif, Pad { buttons: button, x: 1, y: -1 }), [high, low, 1, 0xFF]);
    }
    assert_eq!(poll(&mut pif, Pad { buttons: 0x00C0, ..Pad::default() }), [0; 4]);
}

#[test]
fn l_r_and_start_together_make_the_stick_s_place_its_centre() {
    let mut pif = controller();
    let all = Pad { buttons: Pad::L | Pad::R | Pad::START | Pad::A, x: 10, y: -20 };
    assert_eq!(poll(&mut pif, all), [0x80, 0xB0, 0, 0], "RST instead of Start");
    assert_eq!(poll(&mut pif, Pad { x: 15, y: -20, ..Pad::default() }), [0, 0, 5, 0]);
    assert_eq!(poll(&mut pif, Pad { x: -128, y: 127, ..Pad::default() }), [0, 0, 0x80, 127]);
    // Command FFh does it too, with the place from the last time, and answers like 00h.
    let _ = poll(&mut pif, Pad { x: 30, y: 40, ..Pad::default() });
    assert_eq!(ask(&mut pif, 0, 0, &[0xFF], 3), (vec![5, 0, 2], 0));
    assert_eq!(poll(&mut pif, Pad { x: 31, y: 42, ..Pad::default() }), [0, 0, 1, 2]);
    // A controller that is plugged in again has its own centre.
    pif.plug(0, false);
    pif.plug(0, true);
    assert_eq!(poll(&mut pif, Pad { x: 31, y: 42, ..Pad::default() }), [0, 0, 31, 42]);
}

#[test]
fn the_address_checksum_is_the_xor_of_the_page_s_value_for_each_bit() {
    // For bit 15 down to bit 5, from n64brew's Joybus Protocol page.
    let values = [0x01, 0x1A, 0x0D, 0x1C, 0x0E, 0x07, 0x19, 0x16, 0x0B, 0x1F, 0x15];
    for address in (0..=u16::MAX).step_by(32) {
        let bits = (0..11).filter(|n| address & 0x8000 >> n != 0);
        assert_eq!(address_checksum(address), bits.fold(0, |sum, n| sum ^ values[n]));
        assert_eq!(address_checksum(address | 0x1F), address_checksum(address));
    }
}

#[test]
fn the_data_checksum_agrees_with_values_worked_out_by_hand() {
    // Each bit of the last byte: the polynomial 85h, moved up one at a time. A 1 that moves out adds it again.
    let by_hand = [0x85, 0x8F, 0x9B, 0xB3, 0xE3, 0x43, 0x86, 0x89];
    let mut data = [0; 32];
    assert_eq!(data_checksum(&data), 0);
    for (n, want) in by_hand.into_iter().enumerate() {
        data[31] = 1 << n;
        assert_eq!(data_checksum(&data), want);
    }
    // 01h followed by 00h goes on from 85h: 8F, 9B, B3, E3, 43, 86, 89 and 97.
    assert_eq!(data_checksum(&[1, 0]), 0x97);
    assert_eq!(data_checksum(&[1, 1]), 0x97 ^ 0x85);
}

#[test]
fn the_status_tells_a_new_pak_once_and_it_can_be_used_only_after_that() {
    let mut pif = controller();
    assert_eq!(status(&mut pif), 2);
    let data: [u8; 32] = std::array::from_fn(|n| n as u8 + 1);
    let sum = data_checksum(&data);
    // Without a pak, all is 0 and the checksum has all of its bits turned around.
    assert_eq!(read_pak(&mut pif, 0, 0x40), ([0; 32], 0xFF));
    assert_eq!(write_pak(&mut pif, 0, 0x40, &data), !sum);

    assert_eq!(pif.insert(0, Pak::Memory(MemoryPak::new(&[7; 100]).unwrap())), Pak::None);
    assert_eq!(read_pak(&mut pif, 0, 0), ([0; 32], 0xFF), "it was not announced yet");
    assert_eq!(write_pak(&mut pif, 0, 0, &data), !sum);
    assert_eq!(pif.counts().paks_before_info, 2);
    assert_eq!((status(&mut pif), status(&mut pif)), (3, 1));
    assert_eq!(read_pak(&mut pif, 0, 0), ([7; 32], data_checksum(&[7; 32])));
    assert_eq!(write_pak(&mut pif, 0, 0x40, &data), sum);
    assert_eq!(read_pak(&mut pif, 0, 0x40), (data, sum));

    let Pak::Memory(pak) = pif.insert(0, Pak::None) else { panic!("it was a Controller Pak") };
    assert_eq!((&pak.data()[0x40..0x60], pak.changes()), (&data[..], 1));
    assert_eq!(status(&mut pif), 2);
    // The same one again is a new one to the console.
    let _ = pif.insert(0, Pak::Memory(pak));
    assert_eq!((status(&mut pif), status(&mut pif)), (3, 1));
    pif.plug(0, false);
    pif.plug(0, true);
    assert_eq!((status(&mut pif), status(&mut pif)), (3, 1));
    assert_eq!(read_pak(&mut pif, 0, 0x40), (data, sum));
}

#[test]
fn a_bad_address_checksum_is_as_without_a_pak_and_is_reported_once() {
    let mut pif = controller();
    let _ = pif.insert(0, Pak::Memory(MemoryPak::new(&[9; 64]).unwrap()));
    assert_eq!(status(&mut pif), 3);
    let data = [5; 32];
    let [high, low] = with_checksum(0x20);
    for bit in 0..5 {
        let bad = low ^ 1 << bit;
        let (reply, error) = ask(&mut pif, 0, 0, &[2, high, bad], 33);
        assert_eq!((reply, error), ([&[0; 32][..], &[0xFF]].concat(), 0));
        assert_eq!(status(&mut pif), 1 | 4);
        assert_eq!(status(&mut pif), 1);
        let write = [&[3, high, bad][..], &data].concat();
        assert_eq!(ask(&mut pif, 0, 0, &write, 1), (vec![!data_checksum(&data)], 0));
        // A good address takes it away as well (a guess).
        assert_eq!(read_pak(&mut pif, 0, 0x20).0, [9; 32]);
        assert_eq!(status(&mut pif), 1);
    }
    assert_eq!(pif.counts().bad_addresses, 10);
}

#[test]
fn a_controller_pak_has_32_kb_and_nothing_above() {
    let mut pif = controller();
    let _ = pif.insert(0, Pak::Memory(MemoryPak::new(&[1; MemoryPak::SIZE]).unwrap()));
    let _ = status(&mut pif);
    assert_eq!(read_pak(&mut pif, 0, 0x7FE0).0, [1; 32]);
    assert_eq!(read_pak(&mut pif, 0, 0x8000), ([0; 32], 0), "it is there, and reads as 0");
    assert_eq!(write_pak(&mut pif, 0, 0x8000, &[3; 32]), data_checksum(&[3; 32]));
    let Some(Pak::Memory(pak)) = pif.pak(0) else { panic!("it was a Controller Pak") };
    assert_eq!((pak.data(), pak.changes()), (&[1; MemoryPak::SIZE][..], 0));
    assert!(MemoryPak::new(&[0; MemoryPak::SIZE + 1]).is_err());
    assert_eq!(MemoryPak::new(&[4; 3]).unwrap().data()[..4], [4, 4, 4, 0]);
}

#[test]
fn a_rumble_pak_is_found_by_its_identification_and_runs_its_motor() {
    let mut pif = controller();
    let _ = pif.insert(0, Pak::Rumble(RumblePak::default()));
    let _ = status(&mut pif);
    let write = |pif: &mut Pif, address, value| {
        assert_eq!(write_pak(pif, 0, address, &[value; 32]), data_checksum(&[value; 32]));
        pif.rumbles(0)
    };
    assert!(!write(&mut pif, 0xC000, 1), "it is locked");
    assert_eq!(read_pak(&mut pif, 0, 0x8000).0, [0; 32]);
    assert!(!write(&mut pif, 0xBFE0, 0x80));
    assert_eq!(read_pak(&mut pif, 0, 0x8000), ([0x80; 32], data_checksum(&[0x80; 32])));
    assert!(write(&mut pif, 0xC000, 1));
    assert_eq!(read_pak(&mut pif, 0, 0xFFE0).0, [1; 32]);
    assert!(!write(&mut pif, 0xFFE0, 2) && write(&mut pif, 0xC000, 0xFF));
    assert_eq!(read_pak(&mut pif, 0, 0x4000).0, [0; 32]);
    assert!(write(&mut pif, 0x4000, 0), "nothing is there");
    // Without power, the motor stops.
    let mut other = pif.clone();
    other.plug(0, false);
    assert!(!other.rumbles(0));
    other.plug(0, true);
    assert!(!other.rumbles(0));
    assert!(!write(&mut pif, 0x8000, 0xFE), "locked again");
    assert!(!pif.rumbles(3) && !pif.rumbles(99));
}

fn eeprom(pif: &mut Pif, at: u64, block: u8) -> [u8; 8] {
    let (data, error) = ask(pif, at, 4, &[4, block], 8);
    assert_eq!(error, 0);
    data.try_into().unwrap()
}

fn store(pif: &mut Pif, at: u64, block: u8, value: u8) -> u8 {
    let sent = [&[5, block][..], &[value; 8]].concat();
    let (data, error) = ask(pif, at, 4, &sent, 1);
    assert_eq!(error, 0);
    data[0]
}

/// Longer than a write keeps the EEPROM busy.
const LONG: u64 = 500_000;

#[test]
fn both_sizes_of_eeprom_say_what_they_are_and_the_small_one_repeats() {
    for (kind, id, repeats) in [(Eeprom::K4, 0x80, true), (Eeprom::K16, 0xC0, false)] {
        let mut pif = pif(kind, ClockSetup::Nothing);
        for command in [0, 0xFF] {
            assert_eq!(ask(&mut pif, 0, 4, &[command], 3), (vec![0, id, 0], 0));
        }
        assert_eq!(eeprom(&mut pif, 0, 9), [0xFF; 8]);
        assert_eq!(store(&mut pif, 0, 9, 0x11), 0);
        assert_eq!(store(&mut pif, LONG, 64 + 9, 0x22), 0);
        assert_eq!(eeprom(&mut pif, 2 * LONG, 9), [if repeats { 0x22 } else { 0x11 }; 8]);
        assert_eq!(eeprom(&mut pif, 2 * LONG, 128 + 9), [if repeats { 0x22 } else { 0xFF }; 8]);
        assert_eq!(pif.eeprom_found().large, !repeats, "repeating shows nothing");
        // What an EEPROM does not have, and what is too short, is not answered.
        for sent in [&[1][..], &[2, 0, 0], &[4], &[5, 1, 2, 3], &[6], &[7, 0]] {
            assert_eq!(ask(&mut pif, 0, 4, sent, 1), (vec![0xEE], 0x40));
        }
    }
}

#[test]
fn an_eeprom_is_busy_for_6_ms_after_a_write_and_refuses_another_one() {
    let mut pif = pif(Eeprom::K4, ClockSetup::Nothing);
    assert_eq!(store(&mut pif, 1000, 3, 0x33), 0);
    let status = |pif: &mut Pif, at| ask(pif, at, 4, &[0], 3).0[2];
    // It is busy from when it got the write: 10 bytes of 32 us, the stop bit of 3 us, and 7 us after it began.
    let begins = 1000 + (330_000_u64).div_ceil(16);
    // And it gets the next command 42 us after that begins.
    let asked = 42_000_u64.div_ceil(16);
    assert_eq!(status(&mut pif, begins + 375_000 - asked - 1), 0x80);
    assert_eq!(store(&mut pif, 2000, 4, 0x44), 0x80);
    assert_eq!(status(&mut pif, begins + 375_000 - asked), 0);
    assert_eq!(eeprom(&mut pif, LONG, 4), [0xFF; 8]);
    assert_eq!(eeprom(&mut pif, LONG, 3), [0x33; 8]);
    assert_eq!(pif.counts().eeprom_write_while_busy, 1);
}

#[test]
fn an_unknown_eeprom_becomes_the_one_that_the_game_uses_without_losing_a_block() {
    let mut pif = pif(Eeprom::Auto, ClockSetup::Nothing);
    assert_eq!(ask(&mut pif, 0, 4, &[0], 3), (vec![0, 0x80, 0], 0));
    assert_eq!((pif.eeprom_found(), pif.counts().eeprom_asked_unknown), (Default::default(), 1));
    assert_eq!(store(&mut pif, 0, 0, 0x10), 0);
    let found = pif.eeprom_found();
    assert!(found.used && found.written && !found.large);
    assert_eq!(store(&mut pif, LONG, 64, 0x20), 0);
    assert!(pif.eeprom_found().large);
    assert_eq!(pif.counts().eeprom_grew, 1);
    assert_eq!(ask(&mut pif, 2 * LONG, 4, &[0], 3), (vec![0, 0xC0, 0], 0));
    assert_eq!(eeprom(&mut pif, 2 * LONG, 0), [0x10; 8]);
    assert_eq!(eeprom(&mut pif, 2 * LONG, 64), [0x20; 8]);

    // Set to 4K, it has the first blocks, and the others come back with the next change.
    let battery = pif.battery(0);
    for kind in [Eeprom::K4, Eeprom::Nothing, Eeprom::K16] {
        let mut other = Pif::new();
        other.load_battery(&battery).unwrap();
        other.power_on(PowerOn { eeprom: kind, ..PowerOn::default() });
        assert_eq!(other.battery(0).len(), battery.len());
        end_boot(&mut other, 0);
        match kind {
            Eeprom::Nothing => {
                assert_eq!(ask(&mut other, 0, 4, &[4, 0], 1), (vec![0xEE], 0x80));
            }
            kind => {
                let want = if kind == Eeprom::K4 { 0x10 } else { 0x20 };
                assert_eq!(eeprom(&mut other, 0, 64), [want; 8]);
            }
        }
        other.load_battery(&other.battery(0)).unwrap();
        other.power_on(PowerOn { eeprom: Eeprom::K16, ..PowerOn::default() });
        end_boot(&mut other, 0);
        assert_eq!(eeprom(&mut other, 0, 64), [0x20; 8]);
    }
}

const SECOND: u64 = 62_500_000;

fn clock(time: Option<LocalTime>, battery: Option<&[u8]>) -> Pif {
    let mut pif = Pif::new();
    if let Some(battery) = battery {
        pif.load_battery(battery).unwrap();
    }
    let clock = ClockSetup::Present;
    pif.power_on(PowerOn { clock, eeprom: Eeprom::Nothing, time, ..PowerOn::default() });
    end_boot(&mut pif, 0);
    pif
}

fn read_clock(pif: &mut Pif, at: u64, block: u8) -> [u8; 8] {
    let (data, error) = ask(pif, at, 4, &[7, block], 9);
    let (status, _) = ask(pif, at, 4, &[6], 3);
    assert_eq!((&status[..2], error), (&[0, 0x10][..], 0));
    assert_eq!(data[8], status[2], "both have the same status");
    data[..8].try_into().unwrap()
}

fn write_clock(pif: &mut Pif, at: u64, block: u8, data: [u8; 8]) -> u8 {
    let (reply, error) = ask(pif, at, 4, &[&[8, block][..], &data].concat(), 1);
    assert_eq!(error, 0);
    reply[0]
}

/// 2000-02-28, 23:59:58, in seconds since 1970: 30 years with 7 leap days, and 58 days. It was a Monday.
const FEBRUARY: i64 = (30 * 365 + 7 + 58) * 86_400 + 86_398;

#[test]
fn the_clock_shows_the_player_s_time_and_goes_on_with_the_console_s() {
    let mut pif = clock(Some(LocalTime(FEBRUARY)), None);
    assert_eq!(read_clock(&mut pif, 0, 2), [0x58, 0x59, 0xA3, 0x28, 1, 2, 0, 1]);
    // The year 2000 has a 29th of February.
    assert_eq!(read_clock(&mut pif, 2 * SECOND, 2), [0, 0, 0x80, 0x29, 2, 2, 0, 1]);
    assert_eq!(read_clock(&mut pif, 2 * SECOND + 86_400 * SECOND, 6), [0, 0, 0x80, 1, 3, 3, 0, 1]);
    assert_eq!(read_clock(&mut pif, 0, 3), [0; 8]);
    // Days that everybody knows: the start of 1970 (a Thursday), and the last second of 1999 (a Friday).
    let mut pif = clock(Some(LocalTime(0)), None);
    assert_eq!(read_clock(&mut pif, 0, 2), [0, 0, 0x80, 1, 4, 1, 0x70, 0]);
    let mut pif = clock(Some(LocalTime(946_684_799)), None);
    assert_eq!(read_clock(&mut pif, 0, 2), [0x59, 0x59, 0xA3, 0x31, 5, 0x12, 0x99, 0]);
    assert_eq!(read_clock(&mut pif, SECOND, 2), [0, 0, 0x80, 1, 6, 1, 0, 1]);
    // The years go around from 2099 to 1900. The first day of 1900 was a Monday, and it had no 29th of February.
    let end = 4_102_444_800;
    let mut pif = clock(Some(LocalTime(end - 1)), None);
    assert_eq!(read_clock(&mut pif, 0, 2), [0x59, 0x59, 0xA3, 0x31, 4, 0x12, 0x99, 1]);
    assert_eq!(read_clock(&mut pif, SECOND, 2), [0, 0, 0x80, 1, 1, 1, 0, 0]);
    let mut pif = clock(Some(LocalTime(end + 59 * 86_400)), None);
    assert_eq!(read_clock(&mut pif, 0, 2), [0, 0, 0x80, 1, 4, 3, 0, 0]);
}

#[test]
fn a_game_sets_the_clock_as_the_page_says_and_it_is_kept_as_an_offset() {
    let mut pif = clock(Some(LocalTime(FEBRUARY)), None);
    let new = [0x10, 0x20, 0x93, 0x05, 3, 0x11, 0x85, 0];
    assert_eq!(write_clock(&mut pif, 0, 2, new), 0);
    assert_eq!(read_clock(&mut pif, 0, 2)[0], 0x58, "it is protected");
    // Stopped and not protected, then set, then protected and going.
    assert_eq!(write_clock(&mut pif, 0, 0, [0, 4, 0, 0, 0, 0, 0, 0]), 0x80);
    assert_eq!(write_clock(&mut pif, 5 * SECOND, 2, new), 0x80);
    assert_eq!(read_clock(&mut pif, 10 * SECOND, 2), new, "it is stopped");
    assert_eq!(write_clock(&mut pif, 10 * SECOND, 0, [3, 0, 0, 0, 0, 0, 0, 0]), 0);
    let mut later = new;
    later[0] = 0x13;
    let at = 13 * SECOND + SECOND / 2;
    assert_eq!(read_clock(&mut pif, at, 2), later);

    // The console was off for a day, and it went on. The player's time went back by an hour, and so did the clock. The
    // same battery data is right again when the player's time is.
    let battery = pif.battery(at);
    let set =
        |time: i64| read_clock(&mut clock(Some(LocalTime(FEBRUARY + time)), Some(&battery)), 0, 2);
    assert_eq!(set(13), later);
    assert_eq!(set(13 + 86_400), [0x13, 0x20, 0x93, 0x06, 4, 0x11, 0x85, 0]);
    assert_eq!(set(13 - 3600), [0x13, 0x20, 0x92, 0x05, 3, 0x11, 0x85, 0]);
    assert_eq!(set(13), later);
    // Without the player's time, it goes on from where it was.
    let mut without = clock(None, Some(&battery));
    assert_eq!(read_clock(&mut without, 0, 2), later);
    let battery = without.battery(7 * SECOND);
    let mut back = clock(Some(LocalTime(FEBRUARY + 13)), Some(&battery));
    assert_eq!(read_clock(&mut back, 0, 2), later, "nothing was lost");
    assert_eq!(read_clock(&mut clock(None, None), 0, 2), [0, 0, 0x80, 1, 6, 1, 0, 1]);
}

#[test]
fn a_stopped_clock_stays_stopped_while_the_console_is_off() {
    let mut pif = clock(Some(LocalTime(FEBRUARY)), None);
    for stop in [2, 4, 6] {
        assert_eq!(write_clock(&mut pif, SECOND, 0, [3, 0, 0, 0, 0, 0, 0, 0]), 0);
        assert_eq!(write_clock(&mut pif, SECOND, 0, [3, stop, 0, 0, 0, 0, 0, 0]), 0x80);
    }
    let stopped = read_clock(&mut pif, 100 * SECOND, 2);
    assert_eq!(stopped[0], 0x59);
    let battery = pif.battery(100 * SECOND);
    for time in [None, Some(LocalTime(0)), Some(LocalTime(i64::MIN)), Some(LocalTime(i64::MAX))] {
        let mut pif = clock(time, Some(&battery));
        assert_eq!(read_clock(&mut pif, 50 * SECOND, 2), stopped);
        // When it goes again, it goes on from there.
        assert_eq!(write_clock(&mut pif, 50 * SECOND, 0, [3, 0, 0, 0, 0, 0, 0, 0]), 0);
        assert_eq!(read_clock(&mut pif, 50 * SECOND, 2), stopped);
        // Its second begins when the clock gets the command, after 10 bytes. It is asked for after 2 bytes, so
        // a second after the first exchange began is still too early.
        assert_eq!(read_clock(&mut pif, 51 * SECOND, 2), stopped);
        assert_eq!(read_clock(&mut pif, 51 * SECOND + 20_000, 2)[..3], [0, 0, 0x80]);
    }
}

#[test]
fn the_clock_s_other_bytes_are_kept_and_protected_and_only_have_their_bits() {
    let mut pif = clock(Some(LocalTime(0)), None);
    assert_eq!(read_clock(&mut pif, 0, 0), [3, 0, 0, 0, 0, 0, 0, 0]);
    write_clock(&mut pif, 0, 1, [1; 8]);
    assert_eq!(read_clock(&mut pif, 0, 1), [0; 8], "it is protected");
    assert_eq!(write_clock(&mut pif, 0, 4, [0xFE, 0xF9, 255, 255, 255, 255, 255, 255]), 0);
    assert_eq!(read_clock(&mut pif, 0, 0), [2, 0x80, 0, 0, 0x7F, 0x3F, 0, 0]);
    write_clock(&mut pif, 0, 1, [1, 2, 3, 4, 5, 6, 7, 8]);
    write_clock(&mut pif, 0, 3, [9; 8]);
    let battery = pif.battery(0);
    let mut pif = clock(Some(LocalTime(0)), Some(&battery));
    assert_eq!(read_clock(&mut pif, 0, 1), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(read_clock(&mut pif, 0, 0), [2, 0x80, 0, 0, 0x7F, 0x3F, 0, 0]);
    assert_eq!(read_clock(&mut pif, 0, 3), [0; 8]);
}

#[test]
fn any_time_that_a_game_sets_is_brought_into_its_range() {
    let mut random = common::Random(99);
    let mut pif = clock(Some(LocalTime(0)), None);
    write_clock(&mut pif, 0, 0, [0; 8]);
    for _ in 0..2000 {
        let data = std::array::from_fn(|_| random.next() as u8);
        write_clock(&mut pif, SECOND, 2, data);
        let time = read_clock(&mut pif, SECOND, 2);
        assert!(time.iter().all(|b| b & 15 < 10 || b & 0x80 != 0), "{time:02X?}");
        write_clock(&mut pif, SECOND, 2, time);
        assert_eq!(read_clock(&mut pif, SECOND, 2), time, "what it gives can be set");
    }
    // The 31st of a month with 30 days is its 30th.
    write_clock(&mut pif, 0, 2, [0, 0, 0x80, 0x31, 0, 4, 0x24, 1]);
    assert_eq!(read_clock(&mut pif, 0, 2)[3..6], [0x30, 0, 4]);
}

#[test]
fn the_clock_is_there_for_other_commands_only_when_it_is_known() {
    let found = |pif: &mut Pif| ask(pif, 0, 4, &[0], 3).1;
    let mut auto = pif(Eeprom::Nothing, ClockSetup::Auto);
    assert_eq!(found(&mut auto), 0x80, "nothing is there");
    assert_eq!(ask(&mut auto, 0, 4, &[6], 3), (vec![0, 0x10, 0], 0));
    assert_eq!(
        (found(&mut auto), auto.counts().clock_commands),
        (0x40, 1),
        "it does not answer 00h"
    );
    assert_eq!(found(&mut pif(Eeprom::Nothing, ClockSetup::Present)), 0x40);
    let mut none = pif(Eeprom::Nothing, ClockSetup::Nothing);
    assert_eq!((ask(&mut none, 0, 4, &[6], 3).1, found(&mut none)), (0x80, 0x80));
    // With an EEPROM, both answer their own commands.
    let mut both = pif(Eeprom::K16, ClockSetup::Present);
    assert_eq!(ask(&mut both, 0, 4, &[0], 3), (vec![0, 0xC0, 0], 0));
    assert_eq!(ask(&mut both, 0, 4, &[6], 3), (vec![0, 0x10, 0], 0));
    // It is kept that a game asked for it.
    let mut again = Pif::new();
    again.load_battery(&auto.battery(0)).unwrap();
    again.power_on(PowerOn { eeprom: Eeprom::Nothing, ..PowerOn::default() });
    end_boot(&mut again, 0);
    assert_eq!(found(&mut again), 0x40);
}
