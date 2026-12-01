//! Files in their three byte orders, the header, and reads of the ROM.

mod common;

use std::sync::Arc;

use common::{Random, cart, file, read};
use n64_cart::{Cart, FlashChip, Order, Parallel, Rom, SaveKind, open_bus};

/// The file in another order, made by hand and not by the crate.
fn reorder(file: &[u8], order: Order) -> Vec<u8> {
    let places: [usize; 4] = match order {
        Order::Big => [0, 1, 2, 3],
        Order::Halves => [1, 0, 3, 2],
        Order::Words => [3, 2, 1, 0],
    };
    file.chunks(4).flat_map(|word| places.map(|p| word[p])).collect()
}

const ORDERS: [Order; 3] = [Order::Big, Order::Halves, Order::Words];

#[test]
fn the_three_byte_orders_give_the_same_data() {
    let file = file(0x3000);
    for order in ORDERS {
        let rom = Rom::from_file(reorder(&file, order)).unwrap();
        assert_eq!((rom.order(), rom.order_is_a_guess()), (order, false));
        assert_eq!(rom.data(), file);
        assert_eq!(rom.first_bytes(), [0x80, 0x37, 0x12, 0x40]);
    }
}

#[test]
fn the_order_is_guessed_from_the_boot_address_when_the_pi_settings_are_unusual() {
    let mut file = file(0x1000);
    file[1..4].copy_from_slice(&[0x27, 0x20, 0x55]);
    for order in ORDERS {
        let rom = Rom::from_file(reorder(&file, order)).unwrap();
        assert_eq!((rom.order(), rom.order_is_a_guess()), (order, true));
        assert_eq!(rom.data(), file);
    }
    // Nothing fits any order, so it is the console's own.
    file[0] = 0;
    for order in ORDERS {
        let given = reorder(&file, order);
        let rom = Rom::from_file(given.clone()).unwrap();
        assert_eq!((rom.order(), rom.order_is_a_guess()), (Order::Big, true));
        assert_eq!(rom.data(), given);
    }
}

#[test]
fn a_file_of_any_size_is_read_or_refused_without_a_panic() {
    for size in [0, 1, 2, 3, 4, 63, 64, 0xFFF] {
        let error = Rom::from_file(vec![0x80; size]).unwrap_err();
        assert!(error.to_string().contains(&format!("{size} bytes")));
    }
    let whole = file(0x1010);
    for size in 0x1000..0x1010 {
        assert_eq!(Rom::from_file(whole[..size].to_vec()).unwrap().data(), &whole[..size]);
        for order in [Order::Halves, Order::Words] {
            // The last word is cut, and what is missing is 0 in the file's own order.
            let mut given = reorder(&whole, order);
            given.truncate(size);
            let data = Rom::from_file(given).unwrap();
            assert_eq!(data.data().len(), size.next_multiple_of(4));
            assert_eq!(data.data()[..size & !3], whole[..size & !3]);
        }
    }
}

#[test]
fn only_a_homebrew_header_says_what_a_game_has() {
    let mut data = file(0x1000);
    data[0x3E] = b'E';
    data[0x3F] = 0x53;
    let rom = Rom::from_file(data.clone()).unwrap();
    assert_eq!((rom.homebrew(), rom.region_letter()), (None, b'E'));

    data[0x34..0x38].copy_from_slice(&[1, 2, 0x80, 0xFF]);
    data[0x3C..0x3E].copy_from_slice(b"ED");
    // The kinds in the header's order. 768K and 1M of SRAM are not here, and the others are not known.
    let kinds = [
        Some(SaveKind::Nothing),
        Some(SaveKind::Eeprom4k),
        Some(SaveKind::Eeprom16k),
        Some(SaveKind::Sram),
        None,
        Some(SaveKind::Flash),
        None,
        None,
    ];
    for (number, kind) in (0_u8..).zip(kinds) {
        data[0x3F] = number << 4 | 0b1001;
        let homebrew = Rom::from_file(data.clone()).unwrap().homebrew().unwrap();
        assert_eq!((homebrew.save, homebrew.save_number), (kind, number));
        assert!(homebrew.clock && !homebrew.any_region);
        assert_eq!((homebrew.expansion_pak, homebrew.ports), (2, [1, 2, 0x80, 0xFF]));
    }
}

#[test]
fn the_rom_is_read_as_it_is_and_past_its_end_the_bus_is_open() {
    let data = file(0x1801);
    let mut cart = Cart::new(Arc::new(Rom::from_file(data.clone()).unwrap()));
    cart.power_on(Parallel::Auto, FlashChip::default());
    assert_eq!(read::<4>(&mut cart, 0, 0x1000_0000), [0x80, 0x37, 0x12, 0x40]);
    assert_eq!(read::<16>(&mut cart, 0, 0x1000_0100)[..], data[0x100..0x110]);
    // The last byte has no other half, so that one is 0. Above it, it is the latched address's low half.
    assert_eq!(read::<6>(&mut cart, 0, 0x1000_1800), [data[0x1800], 0, 0x18, 0x00, 0x18, 0x00]);
    assert_eq!(read::<4>(&mut cart, 0, 0x1ABC_DEF0), [0xDE, 0xF0, 0xDE, 0xF0]);
    assert_eq!(read::<4>(&mut cart, 0, 0x6666_DCBA), [0xDC, 0xBA, 0xDC, 0xBA]);
    assert_eq!(cart.counts().rom_reads_past_end, 3);

    let before = common::state(&cart);
    cart.write(0, 0x1000_0000, 0, &[1, 2, 3, 4]);
    assert_eq!(read::<4>(&mut cart, 0, 0x1000_0000), [0x80, 0x37, 0x12, 0x40]);
    assert_eq!((common::state(&cart), cart.counts().rom_writes), (before, 1));
}

#[test]
fn open_bus_is_the_low_half_of_the_latched_address_again_and_again() {
    let mut data = [0; 7];
    open_bus(0x0512_34A7, &mut data);
    assert_eq!(data, [0x34, 0xA6, 0x34, 0xA6, 0x34, 0xA6, 0x34]);
    // The cartridge does not answer below its saves.
    let mut cart = cart(Parallel::Auto, FlashChip::default());
    assert_eq!(read::<4>(&mut cart, 0, 0x0512_34A6), [0x34, 0xA6, 0x34, 0xA6]);
}

#[test]
fn any_file_and_any_address_are_read_without_a_panic() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    for _ in 0..200 {
        let size = 0x1000 + random.below(0x40) as usize;
        let data: Vec<u8> = (0..size).map(|_| random.next() as u8).collect();
        let rom = Rom::from_file(data).unwrap();
        let _ = (rom.homebrew(), rom.region_letter(), rom.first_bytes());
        let mut cart = Cart::new(Arc::new(rom));
        cart.power_on(Parallel::Auto, FlashChip::default());
        for _ in 0..50 {
            let mut data = vec![0; random.below(70) as usize];
            let offset = random.pick(&[0, 1, 2, 0x7FFF, u32::MAX - 1, u32::MAX]);
            cart.read(random.next(), random.next() as u32, offset, &mut data);
            cart.write(random.next(), random.next() as u32, offset, &data);
        }
    }
}
