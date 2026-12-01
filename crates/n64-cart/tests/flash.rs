//! FlashRAM: each mode, each command, the times, and what the two chips do differently.

mod common;

use common::{CHIPS, REGISTER, SAVES, cart, command, program, read};
use n64_cart::{Cart, Chip, FlashChip, Parallel};

fn flash(chip: FlashChip) -> Cart {
    cart(Parallel::Fixed(Chip::Flash), chip)
}

/// The address on the bus for a byte of the memory.
fn address(chip: FlashChip, byte: u32) -> u32 {
    SAVES + if chip == FlashChip::Mx29L1100 { byte / 2 } else { byte }
}

fn status(cart: &mut Cart, at: u64) -> u8 {
    let data = read::<4>(cart, at, SAVES);
    assert_eq!((data[0], data[1], data[2]), (0, data[3], 0), "16 bits with the status, twice");
    data[3]
}

#[test]
fn it_is_erased_and_in_its_memory_when_it_is_turned_on() {
    for chip in CHIPS {
        assert_eq!(read::<128>(&mut flash(chip), 0, SAVES), [0xFF; 128]);
    }
}

#[test]
fn the_id_is_the_chip_s_and_goes_on_as_that_chip_does() {
    let mut cart = flash(FlashChip::Mx29L1100);
    command(&mut cart, 0, 0xE100_0000);
    let id = [0x11, 0x11, 0x80, 0x01, 0x00, 0xC2, 0x00, 0x1E];
    assert_eq!(read::<16>(&mut cart, 0, SAVES), [id, id].concat()[..]);
    assert_eq!(read::<8>(&mut cart, 0, SAVES + 0x1234), id, "the address does not matter");
    assert_eq!(read::<8>(&mut cart, 0, REGISTER), id);
    assert_eq!(read::<4>(&mut cart, 0, SAVES + 4), id[..4], "direct access gets the first 4 bytes");

    let mut cart = flash(FlashChip::Mn63F8Mpn);
    command(&mut cart, 0, 0xE100_0000);
    let id = [0x11, 0x11, 0x80, 0x01, 0x00, 0x32, 0x00, 0xF1, 0x00, 0xF1, 0x00, 0xF1];
    assert_eq!(read::<12>(&mut cart, 0, SAVES), id);
}

#[test]
fn a_status_or_id_read_above_the_memory_gives_open_bus_until_the_next_command() {
    for (chip, mode) in
        [(CHIPS[0], 0xD200_0000), (CHIPS[1], 0xD200_0000), (CHIPS[1], 0xE100_0000_u32)]
    {
        let mut cart = flash(chip);
        command(&mut cart, 0, mode);
        assert_eq!(read::<4>(&mut cart, 0, REGISTER + 0x2468), [0x24, 0x68, 0x24, 0x68]);
        assert_eq!(read::<4>(&mut cart, 0, SAVES + 0x1234), [0x12, 0x34, 0x12, 0x34]);
        command(&mut cart, 0, 0x1234_5678); // This is not a command.
        assert_eq!(read::<4>(&mut cart, 0, SAVES + 0x1234), [0x12, 0x34, 0x12, 0x34]);
        command(&mut cart, 0, mode);
        assert_ne!(read::<4>(&mut cart, 0, SAVES + 0x1234), [0x12, 0x34, 0x12, 0x34]);
    }
}

#[test]
fn a_sector_is_erased_after_its_setup_and_takes_its_time() {
    for chip in CHIPS {
        let idle = if chip == FlashChip::Mx29L1100 { 0x0C } else { 0 };
        let mut cart = flash(chip);
        // Sector 2 has the pages 100h to 17Fh. The bits from 10 to 23 are ignored.
        let at = program(&mut cart, 1000, 0x123, &[0x5A; 128]);
        let at = program(&mut cart, at, 0x200, &[0xA5; 128]);
        command(&mut cart, at, 0xD200_0000);
        command(&mut cart, at, 0x4BFF_FD7F);
        command(&mut cart, at, 0x7800_0000);
        let done = at + chip.erase_cycles(false);
        assert_eq!(cart.next_change(at), done);
        let busy = status(&mut cart, at);
        assert_eq!(busy & 0x83, 0x02, "it erases, and is not ready");
        assert_eq!(status(&mut cart, done - 1), busy);
        assert_eq!(cart.next_change(done), u64::MAX);
        assert_eq!(status(&mut cart, done), 0x8C);
        command(&mut cart, done, 0xF000_0000);
        assert_eq!(read::<128>(&mut cart, done, address(chip, 0x123 * 128)), [0xFF; 128]);
        assert_eq!(read::<128>(&mut cart, done, address(chip, 0x200 * 128)), [0xA5; 128]);

        // Clearing the status needs its mode.
        cart.write(done, SAVES, 0, &[0; 4]);
        command(&mut cart, done, 0xD200_0000);
        assert_eq!(status(&mut cart, done), 0x8C);
        cart.write(done, SAVES, 0, &[0; 4]);
        assert_eq!(status(&mut cart, done), 0x80 | idle);
    }
}

#[test]
fn the_whole_chip_is_erased_after_its_own_setup() {
    for chip in CHIPS {
        let mut cart = flash(chip);
        let at = program(&mut cart, 0, 0x000, &[1; 128]);
        let at = program(&mut cart, at, 0x3FF, &[2; 128]);
        command(&mut cart, at, 0x3C00_0000);
        command(&mut cart, at, 0x7800_0000);
        assert_eq!(cart.next_change(at), at + chip.erase_cycles(true));
        let at = at + chip.erase_cycles(true);
        command(&mut cart, at, 0xF000_0000);
        for page in [0, 0x3FF] {
            assert_eq!(read::<128>(&mut cart, at, address(chip, page * 128)), [0xFF; 128]);
        }
    }
}

#[test]
fn an_erase_without_a_setup_does_nothing() {
    for chip in CHIPS {
        let mut cart = flash(chip);
        let at = program(&mut cart, 0, 0, &[1; 128]);
        command(&mut cart, at, 0x7800_0000);
        // A command in between takes the setup away (a guess).
        command(&mut cart, at, 0x3C00_0000);
        command(&mut cart, at, 0xF000_0000);
        command(&mut cart, at, 0x7800_0000);
        assert_eq!(cart.next_change(at), u64::MAX);
        assert_eq!(read::<128>(&mut cart, at, SAVES), [1; 128]);
        assert_eq!(cart.counts().flash_ignored, 2);
    }
}

#[test]
fn a_page_is_loaded_and_programmed_and_takes_its_time() {
    for chip in CHIPS {
        let mut cart = flash(chip);
        let data: [u8; 128] = std::array::from_fn(|n| n as u8);
        command(&mut cart, 0, 0xB400_0000);
        assert_eq!(read::<128>(&mut cart, 0, SAVES), [0xFF; 128]);
        cart.write(0, SAVES, 0, &data[..100]);
        command(&mut cart, 500, 0xA500_0345);
        let done = 500 + chip.program_cycles();
        assert_eq!(status(&mut cart, done - 1) & 0x83, 0x01, "it programs, and is not ready");
        assert_eq!(status(&mut cart, done) & 0x87, 0x84);
        command(&mut cart, done, 0xF000_0000);
        let page = read::<128>(&mut cart, done, address(chip, 0x345 * 128));
        assert_eq!((&page[..100], &page[100..]), (&data[..100], &[0xFF; 28][..]));
        command(&mut cart, done, 0xB400_0000);
        assert_eq!(read::<128>(&mut cart, done, SAVES), [0xFF; 128], "the buffer is empty again");
        assert_eq!(cart.counts().flash_not_erased, 0);
    }
}

#[test]
fn the_buffer_is_only_cleared_on_one_chip_and_set_on_the_other() {
    for (chip, want) in [(CHIPS[0], 0x5A), (CHIPS[1], 0x00)] {
        let mut cart = flash(chip);
        command(&mut cart, 0, 0xB400_0000);
        cart.write(0, SAVES, 0, &[0xA5, 0xA5]);
        cart.write(0, SAVES, 0, &[0x5A, 0x5A]);
        // It is kept in the other modes.
        command(&mut cart, 0, 0xF000_0000);
        command(&mut cart, 0, 0xB400_0000);
        assert_eq!(read::<4>(&mut cart, 0, SAVES), [want, want, 0xFF, 0xFF]);
    }
}

#[test]
fn programming_a_page_that_was_not_erased_clears_bits_and_is_counted() {
    for chip in CHIPS {
        let mut cart = flash(chip);
        let mut at = program(&mut cart, 0, 8, &[0xF0; 128]);
        command(&mut cart, at, 0xB400_0000);
        cart.write(at, SAVES, 0, &[0x3C; 128]);
        command(&mut cart, at, 0xA500_0008);
        // While it is busy, an erase and a program do nothing (a guess).
        command(&mut cart, at + 1, 0xA500_0009);
        command(&mut cart, at + 1, 0x3C00_0000);
        command(&mut cart, at + 1, 0x7800_0000);
        assert_eq!((cart.counts().flash_not_erased, cart.counts().flash_ignored), (1, 2));
        at += chip.program_cycles();
        assert_eq!(cart.next_change(at), u64::MAX);
        command(&mut cart, at, 0xF000_0000);
        assert_eq!(read::<128>(&mut cart, at, address(chip, 8 * 128)), [0x30; 128]);
    }
}

#[test]
fn a_burst_goes_back_to_the_start_of_its_256_pages() {
    for chip in CHIPS {
        let mut cart = flash(chip);
        let at = program(&mut cart, 0, 0x100, &[1; 128]);
        let at = program(&mut cart, at, 0x180, &[2; 128]);
        let at = program(&mut cart, at, 0x200, &[3; 128]);
        let last = address(chip, 0x200 * 128 - 4);
        assert_eq!(read::<8>(&mut cart, at, last), [0xFF, 0xFF, 0xFF, 0xFF, 1, 1, 1, 1]);
        assert_eq!(read::<4>(&mut cart, at, address(chip, 0x200 * 128)), [3; 4]);
    }
}

#[test]
fn the_memory_is_the_same_whichever_chip_wrote_it() {
    let data: [u8; 128] = std::array::from_fn(|n| n as u8 ^ 0xC3);
    let [first, second] = CHIPS.map(|chip| {
        let mut cart = flash(chip);
        program(&mut cart, 0, 0x2A0, &data);
        cart.battery()
    });
    assert_eq!(first, second);
}
