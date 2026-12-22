use super::*;
use crate::tests::Numbers;

const NO_DMEM: &[u8; 4096] = &[0; 4096];
const END: u32 = 0x1_0000;

/// Memory with commands, and what happened when.
#[derive(Clone, Default)]
struct Memory {
    words: Vec<u64>,
    started: Vec<(u64, u64)>,
    fetched: Vec<(u64, u32, usize)>,
    synced: u32,
}

impl Fetch for Memory {
    fn length(first: u64) -> usize {
        match first >> 56 & 0x3F {
            0x08 => 4,
            0x0F => 22,
            0x24 => 2,
            _ => 1,
        }
    }
    fn fetch(&mut self, at: u64, address: u32, words: &mut [u64]) -> u64 {
        for (word, place) in words.iter_mut().zip((address / 8) as usize..) {
            *word = self.words.get(place).copied().unwrap_or(0);
        }
        self.fetched.push((at, address, words.len()));
        at + 20
    }
    fn start(&mut self, at: u64, words: &[u64]) {
        assert_eq!(words.len(), Self::length(words[0]));
        self.started.push((at, words[0]));
    }
    fn synced(&mut self) {
        self.synced += 1;
    }
}

const fn command(id: u64) -> u64 {
    id << 56
}

/// A rectangle from 0, 0 with this many dots on each side.
fn rectangle(id: u64, width: u64, height: u64) -> u64 {
    command(id) | width << 46 | height << 34
}

fn dpc(words: &[u64]) -> (Dpc, Memory) {
    (Dpc::default(), Memory { words: words.to_vec(), ..Memory::default() })
}

fn write(dpc: &mut Dpc, memory: &mut Memory, at: u64, register: u8, value: u32) {
    dpc.run_to(at, memory);
    dpc.write::<Memory>(at, register, value, NO_DMEM);
}

fn read(dpc: &mut Dpc, memory: &mut Memory, at: u64, register: u8) -> u32 {
    dpc.run_to(at, memory);
    dpc.read(at, register)
}

#[test]
fn a_transfer_fetches_its_commands_and_a_full_sync_is_done_later() {
    let (mut dpc, mut memory) = dpc(&[command(0x27), command(0x36), command(0x29)]);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 10, 0, 0);
    assert_eq!(read(dpc, memory, 10, 3) >> 8, 0b100);
    write(dpc, memory, 10, 1, 24);
    // Nothing happens at the same time as the write
    assert_eq!(read(dpc, memory, 10, 2), 0);
    assert_eq!(read(dpc, memory, 11, 2), 24);
    assert_eq!(memory.fetched, [(11, 0, 3)]);
    assert_eq!(read(dpc, memory, 12, 3) & 0x60, 0x60);
    let sync = dpc.next_sync::<Memory>();
    dpc.run_to(sync - 1, memory);
    assert_eq!((memory.synced, memory.started.len()), (0, 3));
    assert_eq!(memory.started[0].0, 31);
    dpc.run_to(sync, memory);
    assert_eq!((memory.synced, dpc.next_sync::<Memory>()), (1, NEVER));
    assert_eq!(read(dpc, memory, sync, 3) & 0x7F, 0);
}

#[test]
fn a_new_end_goes_on_with_the_transfer_also_after_it_was_done() {
    let (mut dpc, mut memory) = dpc(&[command(0x27); 64]);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 0, 0, 64);
    // A transfer of no bytes
    write(dpc, memory, 0, 1, 64);
    assert_eq!(read(dpc, memory, 500, 2), 64);
    write(dpc, memory, 500, 1, 80);
    assert_eq!(read(dpc, memory, 1000, 2), 80);
    write(dpc, memory, 1000, 1, 128);
    write(dpc, memory, 1001, 1, 160);
    assert_eq!(read(dpc, memory, 2000, 2), 160);
    assert_eq!(memory.started.len(), 12);
    // One that ends before where it is does nothing
    write(dpc, memory, 2000, 1, 8);
    assert_eq!(read(dpc, memory, 3000, 2), 160);
    assert_eq!(read(dpc, memory, 3000, 3) & 0x100, 0);
}

#[test]
fn a_second_transfer_waits_and_the_registers_already_show_it() {
    let (mut dpc, mut memory) = dpc(&vec![rectangle(0x36, 100, 100); 1000]);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 0, 0, 0);
    write(dpc, memory, 0, 1, 4096);
    write(dpc, memory, 100, 0, 5000);
    assert_eq!(read(dpc, memory, 100, 3) >> 9, 0b10);
    write(dpc, memory, 100, 1, 5008);
    assert_eq!(read(dpc, memory, 100, 3) >> 9, 0b11);
    // This one changes the one that waits
    write(dpc, memory, 101, 1, 5016);
    assert_eq!([0, 1].map(|r| read(dpc, memory, 101, r)), [5000, 5016]);
    assert!(read(dpc, memory, 101, 2) < 4096);
    while dpc.next() != NEVER {
        let next = dpc.next();
        dpc.run_to(next, memory);
    }
    assert_eq!(dpc.read(1 << 30, 2), 5016);
    assert_eq!(dpc.read(1 << 30, 3) >> 9, 0);
    let last = memory.fetched[memory.fetched.len() - 2..].to_vec();
    assert_eq!([last[0].1 + last[0].2 as u32 * 8, last[1].1], [4096, 5000]);
}

#[test]
fn it_does_not_fetch_more_than_the_buffer_holds() {
    let (mut dpc, mut memory) = dpc(&vec![rectangle(0x36, 1000, 1000); 1000]);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 0, 3, 2 << 2);
    write(dpc, memory, 0, 3, 1 << 2);
    memory.words[0] = command(0x2D) | 4000 << 12 | 4000;
    write(dpc, memory, 0, 0, 0);
    write(dpc, memory, 0, 1, 8000);
    // The first rectangle takes a million cycles. What has started has left the buffer.
    let words = read(dpc, memory, 5000, 2) as usize / 8;
    let in_buffer = words - memory.started.len();
    assert!(in_buffer <= COMMAND_BUFFER && in_buffer > COMMAND_BUFFER - COMMAND_BATCH);
}

#[test]
fn freezing_stops_commands_and_fetches_until_it_is_cleared() {
    let (mut dpc, mut memory) = dpc(&vec![rectangle(0x36, 10, 10); 1000]);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 0, 0, 0);
    write(dpc, memory, 0, 1, 8000);
    write(dpc, memory, 60, 3, 2 << 2);
    let (current, started) = (read(dpc, memory, 60, 2), memory.started.len());
    assert!(current < 8000 && started > 0);
    assert_eq!(read(dpc, memory, 100_000, 2), current);
    assert_eq!(memory.started.len(), started);
    assert_eq!(dpc.next_sync::<Memory>(), NEVER);
    // A new transfer waits, also when there was none before
    write(dpc, memory, 100_000, 3, 1 << 2);
    assert_eq!(memory.started.len(), started);
    assert!(read(dpc, memory, 200_000, 2) == 8000);
    assert!(memory.started[started].0 > 100_000);
    write(dpc, memory, 200_000, 3, 2 << 2);
    write(dpc, memory, 200_000, 0, 0);
    write(dpc, memory, 200_000, 1, 8);
    assert_eq!(read(dpc, memory, 300_000, 3) >> 9, 0b11);
    write(dpc, memory, 300_000, 3, 1 << 2);
    assert_eq!(read(dpc, memory, 300_100, 2), 8);
}

#[test]
fn flushing_ends_the_transfer_and_the_one_that_waits() {
    let (mut dpc, mut memory) = dpc(&vec![rectangle(0x36, 100, 100); 1000]);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 0, 0, 0);
    write(dpc, memory, 0, 1, 8000);
    write(dpc, memory, 50, 0, 0);
    write(dpc, memory, 50, 1, 800);
    write(dpc, memory, 60, 3, 2 << 4);
    let current = read(dpc, memory, 60, 2);
    assert_eq!(read(dpc, memory, 60, 3) >> 8, 0);
    assert_eq!(read(dpc, memory, 1 << 30, 2), current);
    write(dpc, memory, 1 << 30, 3, 1 << 4);
    write(dpc, memory, 1 << 30, 0, 800);
    write(dpc, memory, 1 << 30, 1, 808);
    assert_eq!(read(dpc, memory, (1 << 30) + 1000, 2), 808);
}

#[test]
fn commands_from_dmem_are_those_that_were_there_when_the_end_was_written() {
    let (mut dpc, mut memory) = dpc(&[command(0x3F)]);
    let mut dmem = [0; 4096];
    let word = |value: u8| [value, 0, 0, 0, 0, 0, 0, 0];
    dpc.write::<Memory>(0, 3, 2, &dmem);
    // Around the end of DMEM, as only 12 bits of the address count there
    dmem[4088..].copy_from_slice(&word(0x26));
    dmem[..8].copy_from_slice(&word(0x27));
    dpc.write::<Memory>(0, 0, 4088, &dmem);
    dpc.write::<Memory>(0, 1, 4104, &dmem);
    dmem.fill(0x28);
    dpc.run_to(1000, &mut memory);
    let started: Vec<u64> = memory.started.iter().map(|&(_, word)| word >> 56).collect();
    assert_eq!(started, [0x26, 0x27]);
    assert!(memory.fetched.is_empty());
    assert_eq!(dpc.read(1000, 3) & 1, 1);
}

#[test]
fn the_counters_count_what_is_busy_and_can_be_cleared() {
    let words = [rectangle(0x36, 10, 10), command(0x33) | 399 << 12, command(0x29)];
    let (mut dpc, mut memory) = dpc(&words);
    let (dpc, memory) = (&mut dpc, &mut memory);
    write(dpc, memory, 100, 0, 0);
    write(dpc, memory, 100, 1, 24);
    let counters = |dpc: &mut Dpc, memory: &mut Memory, at| {
        [4, 5, 6, 7].map(|register| read(dpc, memory, at, register))
    };
    // The load of 400 texels takes 100 cycles and one for its word, and each rectangle without a box only its word
    let [clock, commands, pipe, loads] = counters(dpc, memory, 10_000);
    assert_eq!(clock, 10_000);
    assert_eq!(loads, 101);
    assert_eq!(u64::from(commands), 1 + 101 + 1 + SYNC_FULL);
    assert_eq!(u64::from(pipe), u64::from(commands) + 20);
    // In the middle of the load
    let start = memory.started[1].0;
    let (mut half, mut other) =
        (Dpc::default(), Memory { words: words.to_vec(), ..Memory::default() });
    write(&mut half, &mut other, 100, 0, 0);
    write(&mut half, &mut other, 100, 1, 24);
    assert_eq!(read(&mut half, &mut other, start + 40, 7), 40);
    assert_eq!(read(&mut half, &mut other, start + 40, 3) >> 4 & 1, 1);
    write(&mut half, &mut other, start + 40, 3, 0xF << 6);
    assert_eq!(counters(&mut half, &mut other, start + 40), [0; 4]);
    assert_eq!(counters(&mut half, &mut other, start + 50), [10; 4]);
    write(dpc, memory, 10_000, 3, 0xF << 6);
    assert_eq!(counters(dpc, memory, 10_001), [1, 0, 0, 0]);
}

#[test]
fn larger_shapes_take_longer_and_the_scissor_box_cuts_them() {
    let mut drawing = Drawing::default();
    let set = |drawing: &mut Drawing, word| assert_eq!(drawing.time(&[word]), (1, 0));
    set(&mut drawing, command(0x2D) | (320 * 4) << 12 | (240 * 4));
    let time = |drawing: &mut Drawing, w, h| drawing.time(&[rectangle(0x36, w, h)]).0;
    assert_eq!(time(&mut drawing, 10, 10), 1 + 100 + 10 * COMMAND_LINE);
    assert_eq!(time(&mut drawing, 1000, 1000), 1 + 320 * 240 + 240 * COMMAND_LINE);
    set(&mut drawing, command(0x2F) | 1 << 52);
    assert_eq!(time(&mut drawing, 10, 10), 1 + 200 + 10 * COMMAND_LINE);
    // Filling takes the last row and column too
    set(&mut drawing, command(0x2F) | 3 << 52);
    assert_eq!(time(&mut drawing, 9, 9), 1 + 25 + 10 * COMMAND_LINE);

    // A triangle of 64 by 64 dots with a right angle, so half of the rectangle
    set(&mut drawing, command(0x2F));
    let y = 64 << 2;
    let edges = [command(0x08) | y << 32 | y << 16, 64 << 48, 0, 1 << 16];
    let dots = drawing.time(&edges).0 - 4 - 64 * COMMAND_LINE;
    assert_eq!(dots, 64 * 64 / 2);
}

#[test]
fn no_command_takes_longer_than_the_largest_box_whatever_is_in_it() {
    let mut numbers = Numbers(4);
    let mut drawing = Drawing::default();
    for _ in 0..200_000 {
        let mut words = [0; LONGEST];
        words.iter_mut().for_each(|word| *word = numbers.next());
        let length = Memory::length(words[0]);
        let (cycles, loading) = drawing.time(&words[..length]);
        assert!(loading < cycles && cycles < 1 << 24);
    }
}

/// Random transfers of random commands, with everything that the registers can do.
#[derive(Clone)]
struct Writes(Vec<(u64, u8, u32)>);

fn random(numbers: &mut Numbers) -> (Memory, Writes) {
    let ids = [0x08, 0x0F, 0x24, 0x36, 0x27, 0x27, 0x29, 0x2D, 0x2F, 0x30, 0x33, 0x34];
    let words = (0..END / 8).map(|_| {
        let id = ids[numbers.below(12) as usize];
        // Small sizes, so that there are many of them
        command(id) | numbers.next() & 0x001F_F01F_001F_F01F
    });
    let memory = Memory { words: words.collect(), ..Memory::default() };
    let mut at = 0;
    let writes = (0..40).map(|_| {
        at += numbers.below(1500);
        let place = numbers.below(u64::from(END)) as u32;
        match numbers.below(12) {
            0..=2 => (at, 0, place),
            3..=8 => (at, 1, place),
            _ => (at, 3, numbers.next() as u32 & 0x3FF & numbers.next() as u32),
        }
    });
    (memory, Writes(writes.collect()))
}

#[test]
fn going_cycle_by_cycle_or_in_any_steps_is_the_same_and_no_sync_comes_before_its_time() {
    let mut numbers = Numbers(11);
    let mut syncs = 0;
    for round in 0..150 {
        let (memory, Writes(writes)) = random(&mut numbers);
        let end = writes.last().unwrap().0 + 3000;
        let mut exact = (Dpc::default(), memory.clone());
        let mut steps = (Dpc::default(), memory);
        let mut dmem = [0; 4096];
        dmem.iter_mut().for_each(|byte| *byte = numbers.next() as u8 & 0x2F);
        let mut next_write = writes.iter().peekable();
        let mut bound = NEVER;
        for at in 0..end {
            let before = exact.1.synced;
            exact.0.run_to(at, &mut exact.1);
            assert!(exact.1.synced == before || at >= bound, "{round} {at} {bound}");
            let mut look = exact.1.synced != before || at >= bound;
            while let Some(&(_, register, value)) = next_write.next_if(|write| write.0 == at) {
                steps.0.run_to(at, &mut steps.1);
                assert!(steps.0 == exact.0, "{round} {at}");
                exact.0.write::<Memory>(at, register, value, &dmem);
                steps.0.write::<Memory>(at, register, value, &dmem);
                look = true;
            }
            if look {
                bound = exact.0.next_sync::<Memory>();
                assert!(bound > at, "{round} {at}");
            }
            if at % 97 == 0 {
                assert!(exact.0.is_sane(at), "{round} {at}");
            }
        }
        steps.0.run_to(end - 1, &mut steps.1);
        assert!(steps.0 == exact.0, "{round}");
        assert_eq!(steps.1.started, exact.1.started);
        assert_eq!(steps.1.fetched, exact.1.fetched);
        syncs += exact.1.synced;
    }
    assert!(syncs > 300, "{syncs}");
}

#[test]
fn it_goes_on_from_a_state_at_any_time() {
    let mut numbers = Numbers(12);
    for round in 0..30 {
        let (memory, Writes(writes)) = random(&mut numbers);
        let mut whole = (Dpc::default(), memory.clone());
        let mut loaded = (Dpc::default(), memory);
        for &(at, register, value) in &writes {
            for dpc in [&mut whole, &mut loaded] {
                write(&mut dpc.0, &mut dpc.1, at, register, value);
            }
            let mut io = StateIo::save();
            loaded.0.state(&mut io);
            let mut io = StateIo::load(io.into_bytes());
            loaded.0 = Dpc::default();
            loaded.0.state(&mut io);
            loaded.0.find_next::<Memory>();
            assert!(io.failed().is_none() && loaded.0 == whole.0, "{round} {at}");
        }
    }
}

#[test]
fn no_register_reads_otherwise_before_the_time_that_it_is_steady_until() {
    let mut numbers = Numbers(13);
    let (mut promised, mut longest, mut unchanged) = (0u64, 0u64, 0u64);
    for round in 0..60 {
        let (mut memory, Writes(writes)) = random(&mut numbers);
        let end = writes.last().unwrap().0 + 3000;
        let mut dpc = Dpc::default();
        let mut next_write = writes.iter().peekable();
        // For each register: what it read, and until when that is promised
        let mut promises = [(0, 0); 8];
        // For each register: what it read, and since when it has read so without `changed_after`
        let mut same = [(0, 0); 8];
        for at in 0..end {
            dpc.run_to(at, &mut memory);
            for (register, &(value, until)) in (0..8).zip(&promises) {
                if at < until {
                    assert_eq!(dpc.read(at, register), value, "{round} {at} {register} {until}");
                }
            }
            let mut written = false;
            while let Some(&(_, register, value)) = next_write.next_if(|write| write.0 == at) {
                dpc.write::<Memory>(at, register, value, NO_DMEM);
                written = true;
            }
            for (register, promise) in (0..8).zip(&mut promises) {
                if written || at + 1 >= promise.1 {
                    let until = dpc.steady_until(at, 1 << register);
                    assert!(until > at, "{round} {at} {register}");
                    *promise = (dpc.read(at, register), until);
                    if until != NEVER {
                        promised += until - at;
                        longest = longest.max(until - at);
                    }
                }
            }
            for (register, same) in (0..8).zip(&mut same) {
                let value = dpc.read(at, register);
                if value != same.0 {
                    *same = (value, at);
                }
                // It says so for every time before that
                if same.1 > 0 {
                    let past = same.1 - 1;
                    assert!(dpc.changed_after(past, at, 1 << register), "{round} {at} {register}");
                }
                unchanged += u64::from(at > 0 && !dpc.changed_after(at - 1, at, 1 << register));
            }
            // A mask is the earliest of its registers, and `ahead` matches `read` + `steady_until` for all 8.
            if at % 251 == 0 {
                let mask = numbers.next() as u8;
                let each = (0..8).filter(|r| mask >> r & 1 != 0);
                let least = each.map(|r| dpc.steady_until(at, 1 << r)).fold(NEVER, u64::min);
                assert_eq!(dpc.steady_until(at, mask), least, "{round} {at}");
                let (values, steady) = dpc.ahead(at);
                for r in 0..8 {
                    assert_eq!(values[r], dpc.read(at, r as u8), "ahead value {round} {at} {r}");
                    assert_eq!(
                        steady[r],
                        dpc.steady_until(at, 1 << r),
                        "ahead steady {round} {at} {r}"
                    );
                }
            }
        }
    }
    // It has to say more than "the next cycle"
    assert!(longest > 1000 && promised > 1_000_000, "{longest} {promised}");
    assert!(unchanged > 100_000, "{unchanged}");
}

/// When the next full sync is really done, if it is before `horizon`, with nothing else written.
fn sync_time(dpc: &Dpc, memory: &Memory, horizon: u64) -> u64 {
    let (mut dpc, mut memory) = (dpc.clone(), memory.clone());
    let synced = memory.synced;
    while dpc.next() < horizon {
        let at = dpc.next();
        dpc.run_to(at, &mut memory);
        if memory.synced != synced {
            return at;
        }
    }
    NEVER
}

#[test]
fn a_write_never_brings_a_full_sync_nearer_than_sync_after_write() {
    let mut numbers = Numbers(14);
    let (mut nearer, mut tight) = (0, u64::MAX);
    for round in 0..300 {
        let (mut memory, Writes(writes)) = random(&mut numbers);
        let mut dpc = Dpc::default();
        let mut dmem = [0; 4096];
        dmem.iter_mut().for_each(|byte| *byte = numbers.next() as u8 & 0x2F);
        for &(at, register, value) in &writes {
            dpc.run_to(at, &mut memory);
            let horizon = at + 100_000;
            let before = sync_time(&dpc, &memory, horizon);
            dpc.write::<Memory>(at, register, value, &dmem);
            let after = sync_time(&dpc, &memory, horizon);
            assert!(after >= before.min(at + SYNC_AFTER_WRITE), "{round} {at} {before} {after}");
            if after < before {
                nearer += 1;
                tight = tight.min(after - at);
            }
        }
    }
    // Writes do bring syncs nearer, and some as near as it says
    assert!(nearer > 100 && tight == SYNC_AFTER_WRITE, "{nearer} {tight}");
}
