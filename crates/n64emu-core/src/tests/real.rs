//! The real processor, RSP, cartridge and PIF, with small programs of our own.

use std::time::Instant;

use super::stand_ins::Numbers;
use crate::{
    Options, Pad,
    joined::{self, Joined},
    machine::Machine,
    programs::{file, rsp_rounds},
    settings::{CIC, MEMORY},
};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

fn console(program: &[u32]) -> Machine<Joined> {
    let mut options = Options::default();
    options.settings[CIC] = 1;
    options.settings[MEMORY] = 1;
    let start = joined::start(&file(program), &options).ok().unwrap();
    Machine::new(start.set)
}

/// The sums that the processor kept, and the word that it changes.
fn sums(console: &mut Machine<Joined>) -> (u32, u32) {
    let memory = console.memory();
    let word = |at: usize| u32::from_be_bytes(memory[at..at + 4].try_into().unwrap());
    (word(0x3000), word(0x2000))
}

#[test]
fn the_rsp_works_again_and_again_for_the_processor_with_its_dma_and_interrupt() {
    let mut console = console(&rsp_rounds());
    let started = Instant::now();
    for _ in 0..3 {
        console.run_frame(NO_PADS, true).unwrap();
    }
    assert!(console.bus.rcp.devices.bank.chips.straight());
    let (sum, changed) = sums(&mut console);
    // Each round adds 3 to one word of the 64 that are added up
    assert!(changed > 30 && changed % 3 == 0, "{changed}");
    assert!(sum + 3 == changed || sum == changed, "{sum} {changed}");
    let stops = console.stops();
    let rsp = stops.iter().find(|stop| stop.name == "RSP").unwrap();
    eprintln!("3 frames in {:?}, {} rounds of the RSP", started.elapsed(), changed / 3);
    for stop in stops.iter().filter(|stop| stop.count > 0) {
        eprintln!("{}: {} stops, {} cycles apart", stop.name, stop.count, stop.cycles / stop.count);
    }
    assert!(rsp.count > 100);
}

/// What DMEM has at an address, as the processor would read it.
fn dmem(console: &mut Machine<Joined>, address: u32) -> u32 {
    use crate::parts::Rsp;
    let cycle = console.bus.rcp.cycle();
    Rsp::read(&mut console.bus.rsp, cycle, address & 0x1FFF | 0x0400_0000, &mut console.bus.rcp)
}

#[test]
fn reads_of_a_chip_s_register_that_no_chip_answers_go_as_the_guesses_say() {
    use crate::{
        Guesses,
        programs::{DMEM_RESULTS, rdram_registers_first},
    };
    let run = |guesses: Guesses| {
        let mut console = console(&rdram_registers_first());
        console.bus.guesses = guesses;
        for _ in 0..3 {
            console.run_frame(NO_PADS, false).unwrap();
        }
        let counters = console.counters();
        let count = |name| counters.iter().find(|c| c.name == name).unwrap().count;
        let read = [0, 4, 8].map(|at| dmem(&mut console, DMEM_RESULTS + at));
        // The RI noted that no chip answered
        let error = console.bus.rcp.read_register(0x0470_0018);
        (console.bus.rcp.pif.boot_ended(), count("first_read_without_answer_plus_1"), read, error)
    };
    // The defaults: no chip is on after power-on, so each read gives 0, also the line
    let defaults = Guesses::default();
    assert_eq!(run(defaults), (true, 0, [0; 3], 1));
    // Either guess the other way stops the processor where it is used
    let words = Guesses { registers_without_chip_hang: true, ..defaults };
    assert_eq!(run(words).1, 0x03F0_0001);
    assert!(!run(words).0);
    let lines = Guesses { register_lines_hang: true, ..defaults };
    let (ended, first, read, _) = run(lines);
    assert_eq!((ended, first, &read[..2]), (false, 0x03F0_0001, &[0, 0][..]));
}

#[test]
fn a_run_in_pieces_and_with_states_at_random_times_is_the_same_as_one_in_one_go() {
    let frames = 4;
    let mut whole = console(&rsp_rounds());
    for _ in 0..frames {
        whole.run_frame(NO_PADS, true).unwrap();
    }
    let expected = whole.save_state().unwrap();
    for seed in 0..3 {
        let mut numbers = Numbers(seed);
        let mut pieces = console(&rsp_rounds());
        let (mut ended, mut cuts, mut loads) = (0, 0, 0);
        while ended < frames {
            pieces.bus.rcp.frame_ended = false;
            pieces.bus.rcp.sound.clear();
            while !pieces.bus.rcp.frame_ended {
                pieces.step();
                match numbers.below(30_000) {
                    0 => {
                        pieces.bus.catch_up();
                        cuts += 1;
                    }
                    1 => {
                        let state = pieces.save_state().unwrap();
                        let ended = pieces.bus.rcp.frame_ended;
                        let mut fresh = console(&[]);
                        fresh.load_state(&state).unwrap();
                        assert!(fresh.save_state().unwrap() == state);
                        fresh.bus.rcp.frame_ended = ended;
                        pieces = fresh;
                        loads += 1;
                    }
                    _ => {}
                }
            }
            pieces.bus.catch_up();
            ended += 1;
        }
        assert!(cuts > 10 && loads > 10, "{cuts} {loads}");
        assert!(pieces.save_state().unwrap() == expected, "{seed}");
        assert_eq!(sums(&mut pieces), sums(&mut whole));
    }
}
