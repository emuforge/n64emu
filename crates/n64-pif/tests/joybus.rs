//! Frames, exchanges, errors and their times, and the PIF's memory.

mod common;

use common::{Asked, COMMAND, RAM, Random, ask, block, pif, run};
use n64_pif::{ClockSetup, Eeprom, NoPads, Pad, Pif};

fn empty() -> Pif {
    pif(Eeprom::Nothing, ClockSetup::Nothing)
}

fn with_controllers(ports: &[usize]) -> Pif {
    let mut pif = empty();
    ports.iter().for_each(|&port| pif.plug(port, true));
    pif
}

#[test]
fn a_frame_is_taken_apart_when_it_is_written_and_runs_with_each_read_of_64_bytes() {
    let mut pif = with_controllers(&[0]);
    let mut outside = Asked(Vec::new(), Pad { buttons: Pad::A | Pad::C_RIGHT, x: 5, y: -6 });
    let frame = [1, 4, 1, 0xEE, 0xEE, 0xEE, 0xEE, 0xFE];
    pif.write_block(0, RAM, &block(&frame, 1));
    assert_eq!(pif.read_word(0, COMMAND), 0, "the bit is off again");
    assert_eq!(pif.read_word(0, RAM), 0x0104_01EE, "nothing was sent yet");
    assert!(outside.0.is_empty());
    for times in 1..4 {
        let data = pif.read_block(0, RAM, &mut outside).data;
        assert_eq!(data[..8], [1, 4, 1, 0x80, 0x01, 5, 0xFA, 0xFE]);
        assert_eq!(outside.0.len(), times);
        outside.1 = Pad { x: 5, y: -6, buttons: Pad::A | Pad::C_RIGHT };
    }
    assert_eq!(pif.read_word(0, RAM + 4), 0x0105_FAFE, "words only read what is there");
    assert_eq!(outside.0.len(), 3);
}

#[test]
fn a_frame_can_be_written_in_words_and_the_old_one_stays_without_the_bit() {
    let mut pif = with_controllers(&[0]);
    pif.write_word(0, RAM, 0x0103_00EE);
    pif.write_word(0, RAM + 4, 0xEEEE_FE00);
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[..8], [1, 3, 0, 0xEE, 0xEE, 0xEE, 0xFE, 0]);
    pif.write_word(0, COMMAND, 1);
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[..8], [1, 3, 0, 5, 0, 2, 0xFE, 0]);
    // A new frame without the bit: the PIF still uses the old place of the exchange.
    pif.write_block(0, RAM, &block(&[1, 3, 0, 0, 0, 0, 0xFE], 0));
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[..6], [1, 3, 0, 5, 0, 2]);
}

#[test]
fn the_channels_run_from_the_last_one_to_the_first() {
    let mut pif = with_controllers(&[0, 1, 2, 3]);
    let mut outside = Asked::default();
    let frame = [1, 4, 1, 0, 0, 0, 0].repeat(4);
    let _ = run(&mut pif, 0, &frame, &mut outside);
    assert_eq!(outside.0, [3, 2, 1, 0]);
}

#[test]
fn pads_are_asked_for_only_by_command_1_on_a_controller_that_is_there() {
    let mut pif = with_controllers(&[1]);
    let mut outside = Asked::default();
    let frame = [1, 4, 1, 0, 0, 0, 0, 1, 3, 0xFF, 0, 0, 0, 1, 4, 1, 0, 0, 0, 0];
    let _ = run(&mut pif, 0, &frame, &mut outside);
    let _ = common::state(&pif);
    assert!(outside.0.is_empty());
    let _ = run(&mut pif, 0, &[0, 1, 4, 1], &mut outside);
    assert_eq!(outside.0, [1]);
}

#[test]
fn the_four_escape_codes_do_what_they_say() {
    let info = [1, 3, 0, 0xEE, 0xEE, 0xEE];
    let answer = [1, 3, 0, 5, 0, 2];
    // 00h skips a channel, and FFh is skipped itself.
    let mut pif = with_controllers(&[2]);
    let frame = [&[0xFF, 0, 0xFF, 0xFF, 0][..], &info].concat();
    assert_eq!(run(&mut pif, 0, &frame, &mut NoPads).0[5..11], answer);
    // FEh ends the frame. What follows is not touched.
    let mut pif = with_controllers(&[0, 1]);
    let frame = [&info[..], &[0xFE], &info].concat();
    let data = run(&mut pif, 0, &frame, &mut NoPads).0;
    assert_eq!((&data[..6], &data[7..13]), (&answer[..], &info[..]));
    // FDh resets a channel, which takes 1 ms and is the channel's whole part.
    let frame = [&[0xFD][..], &info].concat();
    let (data, wait) = run(&mut pif, 0, &frame, &mut NoPads);
    assert_eq!(data[..7], [&[0xFD][..], &answer].concat());
    assert_eq!(pif.counts().joybus_resets, 1);
    assert_eq!(wait, (1_000_000 + 32_000 + 3_000 + 7_000 + 96_000 + 4_000_u64).div_ceil(16));
}

#[test]
fn only_five_channels_are_used_and_the_fifth_is_the_cartridge() {
    let mut pif = pif(Eeprom::K4, ClockSetup::Nothing);
    let info = [1, 3, 0, 0xEE, 0xEE, 0xEE];
    let data = run(&mut pif, 0, &info.repeat(6), &mut NoPads).0;
    for channel in 0..4 {
        assert_eq!(data[channel * 6..][..6], [1, 0x83, 0, 0xEE, 0xEE, 0xEE]);
    }
    assert_eq!(data[24..30], [1, 3, 0, 0, 0x80, 0]);
    assert_eq!(data[30..36], info);
}

#[test]
fn an_exchange_that_does_not_fit_is_left_out_with_all_that_follows() {
    for (size, fits) in [(0x3D, true), (0x3E, false), (0x3F, false)] {
        // The frame has the 63 bytes before the command byte. 2 + 1 + 60 bytes are all of them.
        let mut pif = with_controllers(&[0]);
        let data = run(&mut pif, 0, &[1, size - 1, 0, 0xEE], &mut NoPads).0;
        assert_eq!(data[3], if fits { 5 } else { 0xEE }, "{size:02X}");
    }
    let mut pif = with_controllers(&[0, 1]);
    let data = run(&mut pif, 0, &[1, 3, 0, 0, 0, 0, 0x20, 0x30], &mut NoPads).0;
    assert_eq!((&data[..8], &data[8..63]), (&[1, 3, 0, 5, 0, 2, 0x20, 0x30][..], &[0; 55][..]));
    // The last byte of the frame can be a size alone.
    let mut frame = [0xFF; 63];
    frame[62] = 1;
    assert_eq!(run(&mut pif, 0, &frame, &mut NoPads).0[..63], frame);
}

#[test]
fn the_upper_two_bits_of_the_sizes_are_no_part_of_them_and_are_looked_at_when_it_runs() {
    let info = [1, 3, 0, 0xEE, 0xEE, 0xEE];
    for (tx, rx, answered, resets) in
        [(1, 0xC3, true, 0), (0x81, 3, false, 0), (0x41, 3, false, 1), (0xC1, 0x83, false, 1)]
    {
        let mut pif = with_controllers(&[0, 1]);
        let frame = [&[tx, rx, 0, 0xEE, 0xEE, 0xEE][..], &info].concat();
        let (data, _) = run(&mut pif, 0, &frame, &mut NoPads);
        let first = if answered { [1, 3, 0, 5, 0, 2] } else { [tx, rx, 0, 0xEE, 0xEE, 0xEE] };
        assert_eq!(data[..6], first);
        assert_eq!(data[6..12], [1, 3, 0, 5, 0, 2], "the sizes still give the second one's place");
        assert_eq!(pif.counts().joybus_resets, resets);
    }
    // The game sets the skip bit after the frame was taken apart.
    let mut pif = with_controllers(&[0]);
    pif.write_block(0, RAM, &block(&info, 1));
    pif.write_word(0, RAM, 0x8103_00EE);
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[..6], [0x81, 3, 0, 0xEE, 0xEE, 0xEE]);
    // Or makes it so large that it no longer fits.
    pif.write_word(0, RAM, 0x3F3F_0000);
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[..4], [0x3F, 0x3F, 0, 0]);
    assert_eq!(pif.counts().frames_changed, 1);
}

#[test]
fn no_device_no_answer_and_too_short_an_answer_have_their_own_errors() {
    let mut pif = with_controllers(&[0]);
    assert_eq!(ask(&mut pif, 0, 1, &[0], 3), (vec![0xEE; 3], 0x80));
    assert_eq!(ask(&mut pif, 0, 4, &[0], 3), (vec![0xEE; 3], 0x80));
    // Commands that a controller does not have, and ones that are too short.
    for sent in [&[4, 0][..], &[0x13, 0, 0], &[2], &[2, 0x80], &[3, 0x80, 1], &[3; 34]] {
        assert_eq!(ask(&mut pif, 0, 0, sent, 4), (vec![0xEE; 4], 0x40), "{sent:02X?}");
    }
    // Too few bytes: those that came are there.
    assert_eq!(ask(&mut pif, 0, 0, &[0], 5), (vec![5, 0, 2, 0xEE, 0xEE], 0x40));
    // What is too much is not read, and bytes after the command are ignored.
    assert_eq!(ask(&mut pif, 0, 0, &[0, 7, 7], 2), (vec![5, 0], 0));
    assert_eq!(ask(&mut pif, 0, 0, &[0], 0), (vec![], 0));
    // The error goes away when there is none any more.
    pif.write_block(0, RAM, &block(&[0, 1, 3, 0], 1));
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[2], 0x83);
    pif.plug(1, true);
    assert_eq!(pif.read_block(0, RAM, &mut NoPads).data[2], 3);
}

#[test]
fn an_exchange_takes_the_time_of_its_bits_and_gaps() {
    // 1 byte of 8 bits of 4 us, the console's stop bit of 3 us, 7 us, 4 bytes, and the device's stop bit of 4 us.
    let state = 32_000 + 3_000 + 7_000 + 4 * 32_000 + 4_000;
    let mut pif = with_controllers(&[0, 3]);
    let wait = |pif: &mut Pif, frame: &[u8], command| {
        pif.write_block(0, RAM, &block(frame, command));
        pif.read_block(0, RAM, &mut NoPads).wait * 16
    };
    let poll = [1, 4, 1, 0, 0, 0, 0];
    assert_eq!(wait(&mut pif, &[], 1), 0);
    assert_eq!(wait(&mut pif, &[0xFE], 1), 0);
    assert_eq!(wait(&mut pif, &poll, 1), state, "174 us");
    assert_eq!(wait(&mut pif, &[&poll[..], &[0, 0], &poll].concat(), 1), 2 * state);
    // Bit 2 is the long gap. Bit 3 changes something only with it: it takes away the console's stop bit.
    assert_eq!(wait(&mut pif, &poll, 1 | 8), state);
    // 687 us are 42,937.5 cycles, which are rounded up.
    assert_eq!(wait(&mut pif, &poll, 1 | 4), state - 7_000 + 520_000 + 8);
    assert_eq!(wait(&mut pif, &poll, 1 | 4 | 8), state - 7_000 + 520_000 - 3_000);
    assert_eq!(pif.counts().joybus_flags, 2);
    // Nothing on the line, and a silent device: 62.5 us is a guess. 42 and 62.5 us are 104.5, rounded up.
    let nothing: u64 = 32_000 + 3_000 + 7_000 + 62_500;
    assert_eq!(wait(&mut pif, &[0, 1, 3, 0], 1), nothing.next_multiple_of(16));
    assert_eq!(wait(&mut pif, &[1, 3, 4], 1), nothing.next_multiple_of(16));
}

#[test]
fn the_rom_reads_as_0_and_the_ram_is_there_again_every_2_kb() {
    let mut pif = empty();
    pif.write_word(0, 0x1FC0_07C0, 0x0123_4567);
    pif.write_word(0, 0x1FC0_0000, 0x1111_1111);
    pif.write_word(0, 0x1FC0_07BC, 0x1111_1111);
    for base in [0x1FC0_0000, 0x1FCF_F800, 0] {
        assert_eq!(pif.read_word(0, base + 0x7BC), 0);
        assert_eq!(pif.read_word(0, base + 0x7C3), 0x0123_4567, "the lowest two bits do not count");
    }
    let data = pif.read_block(0, 0x7BC, &mut NoPads).data;
    assert_eq!(data[..8], [0, 0, 0, 0, 1, 0x23, 0x45, 0x67]);
    pif.write_block(0, 0x7F8, &[0xFC; 64]);
    assert_eq!((pif.read_word(0, 0x7F4), pif.read_word(0, 0x7F8)), (0, 0xFCFC_FCFC));
    assert_eq!(pif.read_word(0, 0), 0);
}

#[test]
fn any_access_at_any_time_is_taken_without_a_panic() {
    let mut random = Random(0xDEAD_BEEF_CAFE_F00D);
    for round in 0..300 {
        let mut pif = Pif::new();
        let eeproms = [Eeprom::Auto, Eeprom::Nothing, Eeprom::K4, Eeprom::K16];
        let clocks = [ClockSetup::Auto, ClockSetup::Nothing, ClockSetup::Present];
        let time = n64_pif::LocalTime(random.next() as i64);
        pif.power_on(n64_pif::PowerOn {
            cic: random.pick(&n64_pif::boot::Cic::CANDIDATES),
            eeprom: random.pick(&eeproms),
            clock: random.pick(&clocks),
            time: random.pick(&[None, Some(time)]),
            ram: std::array::from_fn(|_| random.next() as u8),
        });
        for port in 0..4 {
            pif.plug(port, random.below(3) != 0);
            let pak = match random.below(3) {
                0 => n64_pif::Pak::None,
                1 => n64_pif::Pak::Rumble(n64_pif::RumblePak::default()),
                _ => n64_pif::Pak::Memory(n64_pif::MemoryPak::default()),
            };
            let _ = pif.insert(port, pak);
        }
        for _ in 0..100 {
            let at = if round % 2 == 0 { random.next() } else { random.below(1 << 32) };
            let address = random.next() as u32;
            let mut outside = Asked(
                Vec::new(),
                Pad {
                    buttons: random.next() as u16,
                    x: random.next() as i8,
                    y: random.next() as i8,
                },
            );
            match random.below(9) {
                0 => drop(pif.event(at)),
                1 => pif.reset_button(at, random.below(2) == 0),
                2 => pif.write_word(at, address, random.next() as u32),
                3 => _ = pif.read_word(at, address),
                4 => pif.write_word(at, COMMAND, random.below(16) as u32),
                5 => _ = pif.read_block(at, random.pick(&[RAM, address]), &mut outside),
                _ => {
                    // Frames whose sizes and commands can be right.
                    let mut data: [u8; 64] = std::array::from_fn(|_| random.next() as u8);
                    let mut place = 0;
                    while place < 60 && random.below(8) != 0 {
                        data[place] = random.pick(&[0, 1, 2, 3, 10, 35, 0xFD, 0xFF, 0x41, 0x81]);
                        data[place + 1] = random.pick(&[1, 3, 4, 8, 9, 33, 0]);
                        data[place + 2] = random.pick(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 0xFF]);
                        let sizes =
                            u64::from(data[place] & 0x3F) + u64::from(data[place + 1] & 0x3F);
                        place += 2 + sizes as usize * random.below(2) as usize;
                    }
                    data[63] = random.pick(&[1, 1, 9, 3, 5, 13, 0]);
                    pif.write_block(at, RAM, &data);
                    let _ = pif.read_block(at, RAM, &mut outside);
                }
            }
            let _ = (
                pif.next_event(),
                pif.battery(at),
                pif.rumbles(0),
                pif.pak(9),
                pif.warns_of_reset(),
            );
        }
        pif.plug(99, true);
        assert_eq!(pif.insert(4, n64_pif::Pak::None), n64_pif::Pak::None);
    }
}
