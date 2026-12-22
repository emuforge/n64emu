use super::*;
use crate::programs::{
    BREAK, ERET, K0, K1, NOP, T0, T1, T2, T3, ZERO, addiu, addu, beq, bne, end_boot, file, jr, lui,
    lw, mfc0, mtc0, ori, rom, set, store, sw,
};

const CIC: Cic = Cic::C6102;
const SIZE: u32 = 4 << 20;
/// How many cycles a frame has at the most.
const FRAME: u64 = 1_100_000;
/// DMEM and memory, as the processor sees them without its cache.
const DMEM: u32 = 0xA400_0000;
const MEMORY: u32 = 0xA000_0000;

/// A console in which the program is about to start. Its memory is set up.
fn console(program: &[u32]) -> Scratch {
    let rom = rom(program);
    let begin = boot::begin(CIC, boot::Region::Ntsc, false, rom.data(), &Unknown::default());
    let mut cartridge = Cart::new(rom);
    cartridge.power_on(Parallel::default(), FlashChip::default());
    let state = joined::boot(&begin);
    let mut console = Scratch::new(Set {
        processor: Cpu::default(),
        rsp: joined::KeptRsp::new(n64_rsp::Rsp::new()),
        rdp: NoRdp::new(SIZE),
        cartridge,
        pif: n64_pif::Pif::for_trial(CIC, &begin),
        region: Region::Ntsc,
        size: SIZE,
        fill: 0,
        boot: state.clone(),
        reset: state,
    });
    console.bus.rcp.devices.bank.chips.set_up();
    console
}

/// How a program ends, and how many frames that took.
fn end(program: &[u32]) -> (Trial, u64) {
    let mut console = console(program);
    let result = finish(&mut console, boot::TRIAL_CYCLES);
    (result, console.bus.rcp.cycle() / FRAME)
}

/// A program that does these things, and then this loop, and then ends the boot if it ever leaves it.
fn then(parts: &[&[u32]]) -> Vec<u32> {
    [&parts.concat()[..], &end_boot()].concat()
}

/// Waits for ever.
const FOREVER: [u32; 2] = [beq(ZERO, ZERO, -1), NOP];

/// Waits until a word is another one than 0.
fn wait_for(address: u32) -> Vec<u32> {
    [&set(T0, address)[..], &[lw(T1, 0, T0), beq(T1, ZERO, -2), NOP]].concat()
}

#[test]
fn a_program_that_ends_the_boot_passes_in_the_first_frame_with_each_chip() {
    let rom = rom(&end_boot());
    for cic in Cic::CANDIDATES {
        let (result, cycles) = run(&rom, cic, Region::Ntsc, SIZE, &Unknown::default());
        assert!(result == Trial::Passed && cycles < 2 * FRAME, "{cic:?} {cycles}");
    }
}

#[test]
fn loops_that_never_end_are_found_at_once() {
    // A branch to itself
    assert_eq!(end(&FOREVER).0, Trial::NeverGoesOn);
    // Reads of DMEM and of the memory that stay the same, and sums that come out the same each time
    for address in [DMEM + 0xF00, MEMORY + 0x1000] {
        let program = then(&[&wait_for(address)]);
        let (result, frames) = end(&program);
        assert!(result == Trial::NeverGoesOn && frames <= 2, "{address:x} {result:?} {frames}");
    }
    let sums = [addiu(T2, ZERO, 5), addu(T3, T2, T2), bne(T3, ZERO, -3), NOP];
    assert_eq!(end(&sums).0, Trial::NeverGoesOn);
    // A longer one, and one with a branch in the slot of another round
    let mut long = vec![addiu(T2, ZERO, 1); 200];
    long.extend([beq(ZERO, ZERO, -201), NOP]);
    assert_eq!(end(&long).0, Trial::NeverGoesOn);
    // A read that nothing answers
    let hang = [&set(T0, 0xA490_0000)[..], &[lw(T1, 0, T0), NOP]].concat();
    assert_eq!(end(&hang).0, Trial::NeverGoesOn);
}

#[test]
fn an_interrupt_that_cannot_be_taken_does_not_hide_a_loop_that_never_ends() {
    // All interrupts of the MI are on, and so are those of the processor but for IE. The VI makes one in each field.
    let program = [&vi_interrupts()[..], &[ori(T1, ZERO, 0xFF00), mtc0(T1, 12)], &FOREVER].concat();
    let (result, frames) = end(&program);
    assert!(result == Trial::NeverGoesOn && frames <= 2, "{result:?} {frames}");
}

/// A usual picture, with its interrupt on in the VI and in the MI.
fn vi_interrupts() -> Vec<u32> {
    [(0x18, 525), (0x1C, 3093), (0x0C, 2), (0x28, 0x25_01FF), (0x00, 2)]
        .iter()
        .flat_map(|&(register, value)| store(0xA440_0000 + register, value))
        .chain(store(0xA430_000C, 0xAAA))
        .collect()
}

/// Where the processor goes for an interrupt, in the memory that is not cached.
const HANDLER: u32 = MEMORY + 0x180;

/// Puts a handler there that counts in a word of memory, and ends the boot at the fourth interrupt.
fn handler(clear: &[u32]) -> Vec<u32> {
    let mut body = [
        &set(K0, MEMORY + 0x2000)[..],
        &[lw(T2, 0, K0), addiu(T2, T2, 1)],
        &[sw(T2, 0, K0)],
        clear,
        &[addiu(T3, ZERO, 4), bne(T2, T3, 6), NOP],
    ]
    .concat();
    body.extend(store(0xBFC0_07FC, 8));
    body.extend([NOP, ERET, NOP]);
    let words = body.iter().zip(0u32..);
    words.flat_map(|(&word, n)| store(HANDLER + n * 4, word)).collect()
}

#[test]
fn a_loop_that_an_interrupt_ends_is_never_taken_for_one_that_cannot_end() {
    // The VI's. The loop itself does nothing at all, and the fourth interrupt is some frames later
    let clear = store(0xA440_0010, 0);
    let on = |mask: u32| {
        let mut program = handler(if mask & 0x8000 == 0 { &clear } else { &[] });
        if mask & 0x8000 == 0 {
            program.extend(vi_interrupts());
        }
        program.extend([ori(T1, ZERO, mask), mtc0(T1, 12)]);
        program
    };
    let (result, frames) = end(&[&on(0x0401)[..], &FOREVER].concat());
    assert!(result == Trial::Passed && frames >= 3, "{result:?} {frames}");

    // The processor's timer, which is at half a second
    let timer = [&set(T1, 23_000_000)[..], &[mtc0(T1, 11), mtc0(ZERO, 9)]].concat();
    let handler = [&store(0xBFC0_07FC, 8)[..], &FOREVER].concat();
    let put: Vec<u32> =
        handler.iter().zip(0u32..).flat_map(|(&w, n)| store(HANDLER + n * 4, w)).collect();
    let program = [&put[..], &timer, &[ori(T1, ZERO, 0x8001), mtc0(T1, 12)], &FOREVER].concat();
    let (result, frames) = end(&program);
    assert!(result == Trial::Passed && frames > 20, "{result:?} {frames}");
}

#[test]
fn a_loop_that_a_dma_ends_is_never_taken_for_one_that_cannot_end() {
    // 1 MiB from the cartridge takes about 12 frames. The last word that it writes is not 0.
    let mut data = file(&then(&[
        &store(0xA460_0000, 0x10_0000),
        &store(0xA460_0004, 0x1000_0000),
        &store(0xA460_000C, 0xF_FFFF),
        &wait_for(MEMORY + 0x1F_FFFC),
    ]));
    data[0xF_FFFC..].fill(1);
    let rom = Arc::new(Rom::from_file(data).unwrap());
    let mut console = console(&[]);
    let begin = boot::begin(CIC, boot::Region::Ntsc, false, rom.data(), &Unknown::default());
    console = {
        let mut cartridge = Cart::new(rom);
        cartridge.power_on(Parallel::default(), FlashChip::default());
        let state = joined::boot(&begin);
        let mut new = Scratch::new(Set {
            processor: Cpu::default(),
            rsp: console.bus.rsp.clone(),
            rdp: NoRdp::new(SIZE),
            cartridge,
            pif: n64_pif::Pif::for_trial(CIC, &begin),
            region: Region::Ntsc,
            size: SIZE,
            fill: 0,
            boot: state.clone(),
            reset: state,
        });
        new.bus.rcp.devices.bank.chips.set_up();
        new
    };
    assert_eq!(finish(&mut console, boot::TRIAL_CYCLES), Trial::Passed);
    let frames = console.bus.rcp.cycle() / FRAME;
    assert!(frames > 8, "{frames}");
}

#[test]
fn a_loop_that_the_rsp_ends_is_never_taken_for_one_that_cannot_end() {
    // Its program counts for about half a second, and then writes to DMEM
    let rsp = [
        lui(T0, 0x00A0),
        addiu(T0, T0, -1),
        bne(T0, ZERO, -2),
        NOP,
        addiu(T1, ZERO, 1),
        sw(T1, 0xF00, ZERO),
        BREAK,
        NOP,
    ];
    let put: Vec<u32> =
        rsp.iter().zip(0u32..).flat_map(|(&w, n)| store(DMEM + 0x1000 + n * 4, w)).collect();
    // The program counter, and then SP_STATUS without its halt
    let start = [store(0xA408_0000, 0), store(0xA404_0010, 1)].concat();
    let program = then(&[&put, &start, &wait_for(DMEM + 0xF00)]);
    let (result, frames) = end(&program);
    assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
}

#[test]
fn a_loop_that_ends_by_itself_is_never_taken_for_one_that_cannot_end() {
    // By counting down
    let count = [&set(T2, 1_500_000)[..], &[addiu(T2, T2, -1), bne(T2, ZERO, -2), NOP]].concat();
    let (result, frames) = end(&then(&[&count]));
    assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
    // By the processor's clock: a bit of Count that comes after 0.36 seconds
    let wait = [
        &set(T2, 1 << 24)[..],
        &[
            mtc0(ZERO, 9),
            mfc0(T1, 9),
            T1 << 21 | T2 << 16 | T3 << 11 | 0x24,
            beq(T3, ZERO, -3),
            NOP,
        ],
    ]
    .concat();
    let (result, frames) = end(&then(&[&wait]));
    assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
    // By a register of a device that changes: the line of the picture
    let program = then(&[&vi_interrupts(), &wait_for(0xA440_0010)]);
    assert_eq!(end(&program).0, Trial::Passed);
    // By what it stores itself, in a word that it counts up
    let mut stores = set(T0, DMEM + 0xF00).to_vec();
    stores.extend(set(T3, 900_000));
    stores.extend([lw(T1, 0, T0), addiu(T1, T1, 1)]);
    stores.extend([sw(T1, 0, T0), bne(T1, T3, -4), NOP]);
    let (result, frames) = end(&then(&[&stores]));
    assert!(result == Trial::Passed && frames > 3, "{result:?} {frames}");
}

/// Puts words in the memory, as a program that runs from the cache.
fn put(address: u32, words: &[u32]) -> Vec<u32> {
    words.iter().zip(0u32..).flat_map(|(&w, n)| store(MEMORY + address + n * 4, w)).collect()
}

/// A program that goes on in the cache with these instructions.
fn cached(words: &[u32]) -> Vec<u32> {
    [&put(0x1000, words)[..], &set(T0, 0x8000_1000), &[jr(T0), NOP]].concat()
}

#[test]
fn a_loop_in_the_cache_that_never_ends_is_found_at_once() {
    let word = [&set(T0, 0x8000_2000)[..], &[lw(T1, 0, T0), beq(T1, ZERO, -2), NOP]].concat();
    // It stores the same again in the cache, and divides, which takes 37 cycles
    let divide = T0 << 21 | T0 << 16 | 0x1A;
    let same = [&set(T0, 0x8000_2000)[..], &[sw(T0, 0, T0), divide, beq(ZERO, ZERO, -3), NOP]];
    for program in [cached(&FOREVER), cached(&word), cached(&same.concat())] {
        let (result, frames) = end(&program);
        assert!(result == Trial::NeverGoesOn && frames <= 2, "{result:?} {frames}");
    }
}

#[test]
fn exceptions_that_never_end_are_found_at_once() {
    // The vector's own instruction raises the next one: a load that the TLB does not have, and SYSCALL
    const SYSCALL: u32 = 0xC;
    for raises in [lw(T1, 0x44, ZERO), SYSCALL] {
        let vectors = [put(0, &[raises, NOP]), put(0x180, &[raises, NOP])].concat();
        let (result, frames) = end(&then(&[&vectors, &[raises]]));
        assert!(result == Trial::NeverGoesOn && frames <= 2, "{raises:x} {result:?} {frames}");
    }
    // A handler that returns to what raised it
    let program = [&put(0x180, &[ERET, NOP])[..], &[SYSCALL]].concat();
    assert_eq!(end(&then(&[&program])).0, Trial::NeverGoesOn);
}

#[test]
fn exceptions_that_end_are_never_taken_for_ones_that_never_do() {
    // The handler counts them, and ends the boot at the last one
    const LAST: u32 = 800_000;
    const SYSCALL: u32 = 0xC;
    let ends = end_boot();
    let over = ends.len() as i32 + 1;
    let counts = [&[addiu(K0, K0, 1)][..], &set(K1, LAST), &[bne(K0, K1, over), NOP]].concat();
    let handler = [&counts[..], &ends, &[ERET, NOP]].concat();
    let begin = [put(0x180, &handler), vec![addiu(K0, ZERO, 0), SYSCALL]].concat();
    let (result, frames) = end(&then(&[&begin, &FOREVER]));
    assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
}

#[test]
fn a_loop_in_the_cache_that_sees_the_time_is_never_taken_for_one_that_cannot_end() {
    let and = |rd: u32, rs: u32, rt: u32| rs << 21 | rt << 16 | rd << 11 | 0x24;
    // A bit of Count that comes after 0.36 seconds, and the timer's bit in Cause at half a second, with interrupts off
    let count = [&set(T2, 1 << 24)[..], &[mtc0(ZERO, 9), mfc0(T1, 9), and(T3, T1, T2)]].concat();
    let cause = [
        &set(T1, 23_000_000)[..],
        &[mtc0(T1, 11), mtc0(ZERO, 9), ori(T2, ZERO, 0x8000), mfc0(T1, 13), and(T3, T1, T2)],
    ]
    .concat();
    for wait in [count, cause] {
        let waits = [&wait[..], &[beq(T3, ZERO, -3), NOP], &end_boot()].concat();
        let (result, frames) = end(&cached(&waits));
        assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
    }
}

#[test]
fn a_division_that_goes_on_is_never_taken_for_a_loop() {
    // Nearly all of the time is in divisions, which look the same while they go on. It counts down
    let divide = T0 << 21 | T0 << 16 | 0x1A;
    let count = [&set(T2, 500_000)[..], &[divide, addiu(T2, T2, -1), bne(T2, ZERO, -3), NOP]];
    let (result, frames) = end(&cached(&[&count.concat()[..], &end_boot()].concat()));
    assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
}

#[test]
fn a_loop_in_the_cache_that_counts_in_the_cache_ends() {
    let mut stores = set(T0, 0x8000_2000).to_vec();
    stores.extend(set(T3, 3_000_000));
    stores.extend([lw(T1, 0, T0), addiu(T1, T1, 1)]);
    stores.extend([sw(T1, 0, T0), bne(T1, T3, -4), NOP]);
    stores.extend(end_boot());
    let (result, frames) = end(&cached(&stores));
    assert!(result == Trial::Passed && frames > 10, "{result:?} {frames}");
}

#[test]
fn a_loop_after_something_was_drawn_runs_until_the_time_is_up() {
    // It really never ends, but this cannot be seen with certainty. A rectangle
    let draw = [
        store(MEMORY + 0x3000, 0x36 << 24),
        store(0xA410_0000, 0x3000),
        store(0xA410_0004, 0x3008),
    ]
    .concat();
    let mut drew = console(&[&draw[..], &FOREVER].concat());
    assert_eq!(finish(&mut drew, 10 * FRAME), Trial::TimeIsUp);
    assert!(drew.bus.rcp.memory.rdp.drew());
}

#[test]
fn looking_for_a_loop_changes_nothing() {
    for program in [then(&[&wait_for(DMEM + 0xF00)]), end_boot(), FOREVER.to_vec()] {
        let mut console = console(&program);
        console.run_frame([Pad::default(); 4], false).unwrap();
        let before = console.save_state().unwrap();
        let events = console.bus.rcp.events.clone();
        never_goes_on(&mut console);
        assert!(console.save_state().unwrap() == before);
        assert_eq!(console.bus.rcp.events, events);
    }
}

#[test]
fn the_whole_search_is_the_same_each_time() {
    let rom = rom(&FOREVER);
    let once = || Cic::CANDIDATES.map(|cic| run(&rom, cic, Region::Pal, SIZE, &Unknown::default()));
    assert_eq!(once(), once());
}
