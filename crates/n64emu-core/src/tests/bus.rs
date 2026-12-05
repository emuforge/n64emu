//! What is at each address, for each size, and how long it takes.

use super::stand_ins::{Copier, Do, Late, Numbers, Rom, Script, machine, simple, tick};
use crate::{
    bus::{NO_ANSWER, Size},
    machine::Machine,
    time::{Event, PROCESSOR, RCP},
};

type Console = Machine<super::stand_ins::Simple>;

const SIZES: [Size; 4] = [Size::Byte, Size::Half, Size::Word, Size::Double];
const VALUE: u64 = 0x0123_4567_89AB_CDEF;

/// A console that makes these accesses one after the other, and what each one gave.
fn run(todo: &[Do]) -> (Console, Vec<u64>) {
    let script = Script::new(todo.iter().map(|&what| (0, what)).collect());
    let mut console = simple(script);
    while console.processor.log.len() < todo.len() {
        console.step();
    }
    let values = console.processor.log.iter().map(|&(_, value, _)| value).collect();
    (console, values)
}

fn cycles(console: &Console) -> Vec<u64> {
    console.processor.log.iter().map(|&(_, _, cycles)| cycles).collect()
}

#[test]
fn memory_is_written_and_read_in_each_size_at_each_place() {
    for size in SIZES {
        let bytes = [1u32, 2, 4, 8][size as usize];
        for place in (0..8).step_by(bytes as usize) {
            let address = 0x1000 + place;
            let (mut console, values) = run(&[
                Do::Write(0x1000, Size::Double, u64::MAX),
                Do::Write(address, size, VALUE),
                Do::Read(address, size),
            ]);
            let shown = if bytes == 8 { VALUE } else { VALUE & ((1 << (bytes * 8)) - 1) };
            assert_eq!(values[2], shown, "{size:?} {place}");
            let mut expected = [0xFF; 8];
            let stored = &VALUE.to_be_bytes()[8 - bytes as usize..];
            expected[place as usize..][..bytes as usize].copy_from_slice(stored);
            assert_eq!(console.memory()[0x1000..0x1008], expected, "{size:?} {place}");
        }
    }
}

#[test]
fn a_device_gets_all_32_bits_that_the_processor_drives_for_each_size_and_place() {
    // PI_DRAM_ADDR would lose bits, so it is a word of the PIF, which keeps them all
    for (place, size, word) in [
        (0, Size::Byte, 0xEF00_0000),
        (1, Size::Byte, 0xCDEF_0000),
        (2, Size::Byte, 0xABCD_EF00),
        (3, Size::Byte, 0x89AB_CDEF),
        (0, Size::Half, 0xCDEF_0000),
        (2, Size::Half, 0x89AB_CDEF),
        (0, Size::Word, 0x89AB_CDEF),
        (0, Size::Double, 0x0123_4567),
    ] {
        let address = 0x1FC0_07C0 + place;
        let (_, values) =
            run(&[Do::Write(address, size, VALUE), Do::Read(0x1FC0_07C0, Size::Word)]);
        assert_eq!(values[1], word, "{size:?} {place}");
        // The same on the parallel bus, when the write is over
        let mut console = simple(Script::default());
        console.bus.write(0, 0x1000_0000 + place, size, VALUE);
        let rom = &console.bus.rcp.cartridge;
        let from = place as usize & !1;
        assert_eq!(rom.bytes[from..from + 4], (word as u32).to_be_bytes(), "{size:?} {place}");
    }
}

#[test]
fn a_masked_write_changes_only_its_bytes_of_memory_and_drives_the_whole_word_for_a_device() {
    for mask in [0x80u8, 0xE0, 0x70, 0x30, 0x08, 0x0F, 0x07, 0x01] {
        let mut console = simple(Script::default());
        console.bus.write_masked(0, 0x1003, VALUE, mask);
        let expected: [u8; 8] =
            std::array::from_fn(|i| if mask << i & 0x80 != 0 { VALUE.to_be_bytes()[i] } else { 0 });
        assert_eq!(console.memory()[0x1000..0x1008], expected, "{mask:x}");
        let mut console = simple(Script::default());
        console.bus.write_masked(0, 0x1000_0000, VALUE, mask);
        let (at, word) = if mask > 0xF { (0, VALUE >> 32) } else { (4, VALUE & 0xFFFF_FFFF) };
        let rom = &console.bus.rcp.cartridge;
        assert_eq!(rom.bytes[at..at + 4], (word as u32).to_be_bytes(), "{mask:x}");
    }
}

#[test]
fn reads_that_nothing_answers_stop_the_processor_and_writes_there_are_lost() {
    let mut console = simple(Script::default());
    for address in [0x040C_0000, 0x0490_0000, 0x04FF_FFFC, 0x8000_0000, 0xFFFF_FFFC] {
        assert_eq!(console.bus.read(0, address, Size::Word).1, NO_ANSWER, "{address:x}");
        assert_ne!(console.bus.write(0, address, Size::Word, 1), NO_ANSWER);
    }
    // 64 bits of a device, and lines of anything but memory
    for address in [0x0400_0000, 0x0430_0000, 0x1FC0_07C0, 0x1000_0000] {
        assert_eq!(console.bus.read(0, address, Size::Double).1, NO_ANSWER, "{address:x}");
        assert_eq!(console.bus.read_line(0, address, &mut [0; 4]), NO_ANSWER);
    }
}

#[test]
fn no_access_panics_whatever_it_is() {
    let mut numbers = Numbers(1);
    let mut console = simple(Script::default());
    console.bus.rcp.devices.bank.chips = crate::rdram::Chips::new(4 << 20);
    for round in 0..200_000u64 {
        if round == 100_000 {
            console.bus.rcp.devices.bank.chips.set_up();
        }
        let now = console.bus.rcp.devices.now.div_ceil(PROCESSOR);
        let at = now + numbers.below(50);
        console.bus.advance((tick(at)).saturating_sub(0));
        let size = SIZES[numbers.below(4) as usize];
        let value = numbers.next();
        let areas = [0u32, 0x03F0_0000, 0x0400_0000, 0x0500_0000, 0x1FC0_0000, 0xFFFF_0000];
        let mut address = areas[numbers.below(6) as usize];
        address = address.wrapping_add((numbers.next() as u32) >> (4 + numbers.below(24)));
        // The registers are the likeliest to do something
        if numbers.below(2) == 0 {
            address = 0x0410_0000 + (numbers.below(8) as u32) * 0x10_0000 + (address & 0x3C);
        }
        // Lines and fields would be so short that this takes long
        if address >> 20 == 0x044 && address & 0x3C == 0x1C {
            continue;
        }
        address &= !((1 << size as u32) - 1);
        let bus = &mut console.bus;
        let cycle = bus.rcp.devices.now / PROCESSOR;
        let _ = match numbers.below(6) {
            0 | 1 => bus.read(cycle, address, size).1,
            2 | 3 => bus.write(cycle, address, size, value),
            4 => bus.write_masked(cycle, address, value, 0xE0 >> numbers.below(6)),
            _ => bus.read_line(cycle, address & !31, &mut [0; 8]),
        };
        assert!(bus.stop_at() >= cycle);
        console.processor.frozen = false;
    }
}

#[test]
fn a_halfword_on_the_parallel_bus_that_is_not_at_4_is_the_one_after_it() {
    let rom = Rom::default().bytes;
    let half = |at: usize| u64::from(u16::from_be_bytes([rom[at], rom[at + 1]]));
    let (_, values) = run(&[
        Do::Read(0x1000_0100, Size::Half),
        Do::Read(0x1000_0102, Size::Half),
        Do::Read(0x1000_0102, Size::Word),
    ]);
    assert_eq!(values[..2], [half(0x100), half(0x104)]);
    assert_eq!(values[2], half(0x102) << 16 | half(0x104));
}

#[test]
fn a_write_to_the_parallel_bus_goes_on_by_itself_and_is_seen_by_reads_until_it_is_done() {
    let write = Do::Write(0x1000_0000, Size::Word, 0x1234_5678);
    let (_, values) = run(&[
        write,
        Do::Read(0x0460_0010, Size::Word),
        // Anywhere on the bus, and another write is lost
        Do::Read(0x1000_0800, Size::Word),
        Do::Write(0x1000_0004, Size::Word, 0xFFFF_FFFF),
    ]);
    assert_eq!(values[1..3], [2, 0x1234_5678]);
    let mut console = simple(Script::default());
    console.bus.write(0, 0x1000_0000, Size::Word, 0x1234_5678);
    console.bus.write(6, 0x1000_0004, Size::Word, 0xFFFF_FFFF);
    assert_ne!(console.bus.rcp.cartridge.bytes[4..8], [0xFF; 4]);
    // LAT + 1 and more cycles for the address, and 23 for each half
    let end = ((crate::timing::PI_ADDRESS + 65 + 46) * RCP - 1) / PROCESSOR;
    assert_eq!(console.bus.read(end, 0x0460_0010, Size::Word).0, 2);
    assert_eq!(console.bus.read(end + 1, 0x0460_0010, Size::Word).0, 0);
    assert_eq!(console.bus.read(end + 1, 0x0460_0004, Size::Word).0, 0x1000_0004);
}

#[test]
fn a_read_of_the_pif_waits_for_a_write_and_gives_what_it_wrote() {
    let (console, values) = run(&[
        Do::Write(0x1FC0_07C4, Size::Word, 0xCAFE),
        Do::Read(0x0480_0018, Size::Word),
        Do::Read(0x1FC0_07C4, Size::Word),
    ]);
    assert_eq!(values[1..], [3, 0xCAFE]);
    let [write, _, read] = cycles(&console)[..] else { panic!() };
    let word = crate::si::WORD * RCP / PROCESSOR;
    assert!(write < 10);
    // Two words on the bus, less the time since the write began
    assert!((2 * word - 20..=2 * word).contains(&read), "{read}");
}

#[test]
fn a_write_that_is_repeated_fills_128_bytes_and_only_once() {
    let (mut console, _) = run(&[
        Do::Write(0x0430_0000, Size::Word, 0x100 | 127),
        Do::Write(0x1000, Size::Word, VALUE),
        Do::Write(0x1100, Size::Word, VALUE),
        Do::Write(0x0430_0000, Size::Word, 0x100 | 15),
        Do::Write(0x1200, Size::Double, VALUE),
    ]);
    let word = 0x89AB_CDEFu32.to_be_bytes();
    let memory = console.memory();
    assert_eq!(memory[0x1000..0x1080], word.repeat(32));
    assert!(memory[0x1080..0x1100].iter().all(|&byte| byte == 0));
    assert_eq!(memory[0x1100..0x1104], word);
    assert!(memory[0x1104..0x1108].iter().all(|&byte| byte == 0));
    assert_eq!(memory[0x1200..0x1210], VALUE.to_be_bytes().repeat(2));
    assert_eq!(memory[0x1210], 0);
}

#[test]
fn a_line_that_is_repeated_repeats_only_its_last_8_bytes() {
    let mut console = simple(Script::default());
    console.bus.write(0, 0x0430_0000, Size::Word, 0x100 | 31);
    console.bus.write_line(10, 0x1000, &[1, 2, 3, 4]);
    let pattern = [0, 0, 0, 3, 0, 0, 0, 4];
    assert_eq!(console.memory()[0x1000..0x1020], pattern.repeat(4));
    assert_eq!(console.memory()[0x1020], 0);
}

/// A line of the data cache is written back as one write of 16 bytes, whose whole words find their ninth bits at once. They are those
/// that writes of 16 bits give, which find them byte by byte.
#[test]
fn a_line_that_is_written_back_gives_its_words_the_ninth_bits_of_their_bytes_1_and_3() {
    let line = [0x0001_0000, 0x0000_0001, 0x0101_0101, 0xFFFE_FFFE];
    let mut as_line = simple(Script::default());
    as_line.bus.write_line(10, 0x1000, &line);
    let mut as_halves = simple(Script::default());
    for (place, &word) in (0x1000..).step_by(4).zip(&line) {
        as_halves.bus.write(10, place, Size::Half, u64::from(word >> 16));
        as_halves.bus.write(10, place + 2, Size::Half, u64::from(word & 0xFFFF));
    }
    assert_eq!(as_line.memory()[0x1000..0x1010], as_halves.memory()[0x1000..0x1010]);
    let ninth = |console: &mut Console| {
        console.bus.write(20, 0x0430_0000, Size::Word, 1 << 10);
        (0..4).map(|word| console.bus.read(30, 0x1000 + word * 4, Size::Word).0).collect::<Vec<_>>()
    };
    let found = ninth(&mut as_line);
    assert_eq!(found, [0xC, 0x3, 0xF, 0]);
    assert_eq!(found, ninth(&mut as_halves));
}

#[test]
fn the_ninth_bits_are_read_and_written_in_ebus_mode() {
    let (_, values) = run(&[
        Do::Write(0x1000, Size::Word, VALUE),
        Do::Write(0x0430_0000, Size::Word, 1 << 10),
        Do::Read(0x1000, Size::Word),
        Do::Write(0x1000, Size::Word, 0x5),
        Do::Read(0x1000, Size::Word),
        // Only the bytes that are stored
        Do::Write(0x1000, Size::Byte, 0),
        Do::Write(0x1004, Size::Double, 0xA),
        Do::Read(0x1000, Size::Word),
        Do::Write(0x0430_0000, Size::Word, 1 << 9),
        Do::Read(0x1000, Size::Word),
    ]);
    assert_eq!([values[2], values[4], values[7]], [0xF, 0x5, 0x5]);
    assert_eq!(values[9], 0x5);
}

/// As on the owner's console (record `m2-2026-12-01`, group 4), and with 16 bits whose two bytes differ, which it did not have.
#[test]
fn a_write_gives_each_byte_that_it_stores_bit_0_of_the_second_byte_of_its_16_bits() {
    let (on, off) =
        (Do::Write(0x0430_0000, Size::Word, 1 << 10), Do::Write(0x0430_0000, Size::Word, 1 << 9));
    let read = Do::Read(0x1000, Size::Word);
    let bytes = (0..4).map(|byte| Do::Write(0x1000 + byte, Size::Byte, 0x7F));
    let mut todo = vec![Do::Write(0x1000, Size::Word, 0x7F7F_7F7F), on, read, off];
    todo.extend([Do::Write(0x1000, Size::Word, 0x8080_8080), on, read, off]);
    todo.extend([Do::Write(0x1000, Size::Word, 0)].into_iter().chain(bytes).chain([on, read, off]));
    todo.extend([
        Do::Write(0x1000, Size::Half, 0x0001),
        Do::Write(0x1002, Size::Half, 0x0100),
        on,
        read,
        off,
    ]);
    let (_, values) = run(&todo);
    assert_eq!([values[2], values[6], values[14], values[19]], [0xF, 0, 0x5, 0xC]);
}

#[test]
fn memory_that_is_not_there_reads_zeros_and_is_noted() {
    let (_, values) = run(&[
        Do::Write(0x0050_0000, Size::Word, VALUE),
        Do::Read(0x0050_0000, Size::Word),
        Do::Read(0x0470_0018, Size::Word),
        Do::Write(0x0470_0018, Size::Word, 0),
        Do::Read(0x0470_0018, Size::Word),
        Do::Read(0x0080_0000, Size::Word),
        Do::Read(0x0470_0018, Size::Word),
    ]);
    assert_eq!(values[1..], [0, 1, 0, 0, 0, 5]);
}

#[test]
fn registers_are_there_again_and_again() {
    let mask = |from| [Do::Write(0x0430_000C, Size::Word, 0xAAA), Do::Read(from, Size::Word)];
    for address in [0x0430_000C, 0x0430_001C, 0x043F_FFFC] {
        assert_eq!(run(&mask(address)).1[1], 0x3F, "{address:x}");
    }
    let (_, values) = run(&[
        Do::Write(0x0440_0008, Size::Word, 320),
        Do::Read(0x0440_0048, Size::Word),
        Do::Read(0x0430_0004, Size::Word),
    ]);
    assert_eq!(values[1..], [320, 0x0202_0102]);
}

#[test]
fn the_memory_takes_as_long_as_n64brew_measured() {
    // With refresh on, as it was on a console, and the usual lines. Its MIPS Interface page has the times for 1 MiB.
    let mut console = simple(Script::default());
    console.bus.write(0, 0x0470_0010, Size::Word, 0x63634);
    console.bus.write(0, 0x0440_001C, Size::Word, 3093);
    console.step();
    type Access = Box<dyn FnMut(&mut Console, u64, u32) -> u32>;
    let mut fill = |count: u64, mut access: Access| {
        let mut at = console.bus.rcp.devices.now.div_ceil(PROCESSOR);
        let start = at;
        for n in 0..count {
            let address = (n * (1 << 20) / count) as u32;
            while console.bus.stop_at() <= at {
                let next = console.bus.rcp.events.next();
                console.bus.advance(next);
            }
            at += u64::from(access(&mut console, at, address));
        }
        (at - start) as f64 / 93_750.0
    };
    let double = fill(
        1 << 17,
        Box::new(|console, at, address| console.bus.write(at, address, Size::Double, 0)),
    );
    assert!((double / 25.7 - 1.0).abs() < 0.03, "64 bits: {double} ms");
    let repeated = fill(
        1 << 13,
        Box::new(|console, at, address| {
            let mode = console.bus.write(at, 0x0430_0000, Size::Word, 0x17F);
            let at = at + u64::from(mode);
            if console.bus.stop_at() <= at {
                let next = console.bus.rcp.events.next();
                console.bus.advance(next);
            }
            mode + console.bus.write(at, address, Size::Word, 0)
        }),
    );
    assert!((repeated / 3.80 - 1.0).abs() < 0.03, "repeated: {repeated} ms");
    let dma = fill(
        1 << 9,
        Box::new(|console, at, address| {
            let cycle = (at * PROCESSOR).div_ceil(RCP);
            let channel = &mut console.bus.rcp.devices.bank.channel;
            let end = channel.long(cycle + crate::timing::RSP_DMA_START, address, 1 << 11, true);
            ((end * RCP).div_ceil(PROCESSOR) - at) as u32
        }),
    );
    assert!((dma / 2.58 - 1.0).abs() < 0.03, "DMA: {dma} ms");
}

#[test]
fn an_access_before_an_event_at_an_odd_tick_does_not_see_it_and_the_next_one_does() {
    // A console is stepped one tick at a time, and another one only has its stops
    let todo: Vec<(u64, Do)> = (5..4000).map(|n| (n, Do::Read(0x0430_0008, Size::Word))).collect();
    for delay in 0..6 {
        let start = || {
            let mut console = simple(Script::new(todo.clone()));
            // The end of this DMA is the event
            console.bus.advance(delay);
            console.bus.rcp.write_register(0x0460_0000, 0x1000);
            console.bus.rcp.write_register(0x0460_0004, 0x1000_0000);
            console.bus.rcp.write_register(0x0460_000C, 7 + delay as u32 * 2);
            console
        };
        let mut console = start();
        while console.processor.log.len() < todo.len() {
            console.step();
        }
        let first = console.processor.log.iter().find(|entry| entry.1 & 16 != 0).unwrap().0;

        let mut single = start();
        let mut time = delay;
        while !single.bus.rcp.devices.mi.has(crate::mi::Interrupt::Pi) {
            single.bus.advance(time);
            time += 1;
        }
        let event = time - 1;
        assert!(tick(first) >= event, "{delay}");
        let before = console.processor.log.iter().take_while(|entry| entry.1 & 16 == 0).last();
        assert!(tick(before.unwrap().0) < event, "{delay}");
    }
}

#[test]
fn a_write_that_makes_the_stop_earlier_stops_a_processor_that_is_already_past_it() {
    use super::stand_ins::With;
    use crate::parts::{Parts, Processor, Start};

    /// It is always at cycle 1000, and a write from cycle 400 has waited.
    #[derive(Clone, Default, Debug, PartialEq)]
    struct Ahead {
        written: bool,
        stops: Vec<u64>,
    }
    impl forge_state::Stateful for Ahead {
        fn state(&mut self, _: &mut forge_state::StateIo) {}
    }
    impl<P: Parts> Processor<P> for Ahead {
        fn start(&mut self, _: &Start, _: bool) {}
        fn run(&mut self, bus: &mut crate::bus::Bus<P>) {
            if !self.written {
                self.written = true;
                // The last word of 4 that the VI needs: it begins a DMA of the RSP, whose first row ends soon
                bus.write(400, 0x0404_0010, Size::Word, 1);
            }
            self.stops.push(bus.stop_at());
        }
        fn freeze(&mut self) {}
        fn fits(_: &Self, _: u64) -> bool {
            true
        }
    }
    super::stand_ins::consoles!((Ahead, Copier, Late));
    let mut console: Machine<With<Ahead, Copier, Late>> =
        machine(Ahead::default(), Copier::default(), Late::default());
    assert!(console.bus.stop_at() > 1000);
    console.step();
    let row = console.processor.stops[0];
    // After the write, and well before the stop that the processor had
    assert!((401..1000).contains(&row), "{row}");
    // Everything is at the row's end, and not at the processor's time
    let now = console.bus.rcp.devices.now;
    assert_eq!(now.div_ceil(PROCESSOR), row);
    console.step();
    let next = console.bus.rcp.devices.now;
    assert!(next > now && next < tick(1000));
    assert!(console.bus.rcp.devices.mi.has(crate::mi::Interrupt::Sp));
    assert_eq!(console.bus.rcp.events.time(Event::Rsp), u64::MAX);
}
