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
    console.bus.behind(crate::calls::Cause::CatchUp);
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

/// A console with this much memory and these guesses, after a program ran for some frames.
fn after(program: &[u32], megabytes: u32, guesses: crate::Guesses) -> Machine<Joined> {
    let mut options = Options::default();
    options.settings[CIC] = 1;
    options.settings[MEMORY] = usize::from(megabytes == 4);
    options.guesses = guesses;
    let start = joined::start(&file(program), &options).ok().unwrap();
    let mut console = Machine::new(start.set);
    console.bus.guesses = guesses;
    for _ in 0..3 {
        console.run_frame(NO_PADS, false).unwrap();
    }
    console
}

/// Whether all of the memory can be written and read back by the processor, and none past it.
fn memory_works(console: &mut Machine<Joined>, megabytes: u32) -> bool {
    use crate::bus::Size;
    let size = megabytes << 20;
    let mut at = console.processor.processor.now() + 10;
    let mut ok = true;
    for address in (0..size + (1 << 20)).step_by(0x1_0004) {
        let value = u64::from(address ^ 0x5A5A_5A5A);
        while console.bus.stop_at() <= at + 1000 {
            let next = console.bus.rcp.events.next();
            console.bus.advance(next);
            at = at.max(console.bus.rcp.devices.now.div_ceil(2));
        }
        at += u64::from(console.bus.write(at, address, Size::Word, value));
        let (read, cycles) = console.bus.read(at, address, Size::Word);
        at += u64::from(cycles);
        ok &= if address < size { read == value } else { read == 0 };
    }
    ok
}

#[test]
fn the_rdram_page_s_steps_set_up_all_of_the_memory_with_either_reading_of_where_delay_is() {
    use crate::{
        Guesses,
        programs::{DMEM_CHIPS, rdram_steps},
    };
    let table = Guesses::default();
    let late = Guesses { late_writes_take_next_register: true, ..table };
    for megabytes in [4, 8] {
        // The table's Delay at 08, and the list of steps' A3F80004 with the other reading
        for (delay_at, guesses) in [(0x08, table), (0x04, late)] {
            let mut console = after(&rdram_steps(delay_at), megabytes, guesses);
            assert_eq!(dmem(&mut console, DMEM_CHIPS), megabytes / 2, "{megabytes} {delay_at}");
            assert!(console.bus.rcp.devices.bank.chips.straight(), "{megabytes} {delay_at}");
            assert!(memory_works(&mut console, megabytes), "{megabytes} {delay_at}");
            assert!(console.bus.rcp.pif.boot_ended());
        }
        // Each address with the other reading finds no chip, as Delay is never set
        for (delay_at, guesses) in [(0x04, table), (0x08, late)] {
            let mut console = after(&rdram_steps(delay_at), megabytes, guesses);
            assert_eq!(dmem(&mut console, DMEM_CHIPS), 0, "{megabytes} {delay_at}");
            assert!(!memory_works(&mut console, megabytes));
        }
    }
}

#[test]
fn writes_to_all_chips_in_the_mi_s_normal_mode_set_up_the_memory_as_the_guess_says() {
    use crate::{
        Guesses, OddRegisterWrites,
        programs::{DMEM_CHIPS, rdram_steps_normal},
    };
    for megabytes in [4, 8] {
        for (writes, works) in [
            (OddRegisterWrites::Both, true),
            (OddRegisterWrites::Zeros, false),
            (OddRegisterWrites::Before, false),
        ] {
            let guesses = Guesses { odd_register_writes: writes, ..Guesses::default() };
            let mut console = after(&rdram_steps_normal(), megabytes, guesses);
            let found = dmem(&mut console, DMEM_CHIPS);
            assert_eq!(found == megabytes / 2, works, "{megabytes} {writes:?}: {found}");
            assert_eq!(memory_works(&mut console, megabytes), works, "{megabytes} {writes:?}");
        }
    }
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
                // Waits are passed, so that a frame has few steps
                match numbers.below(300) {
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

#[test]
fn an_rsp_that_waits_for_dpc_current_sees_the_processor_s_write_as_one_that_stops_at_each_of_its_events_does()
 {
    use crate::programs::rsp_waits_for_dpc;
    for delay in [1, 7, 40, 300, 2000] {
        let mut late = console(&rsp_waits_for_dpc(delay));
        let mut exact = console(&rsp_waits_for_dpc(delay));
        exact.bus.exact_rsp = true;
        exact.bus.look_at_rsp();
        for frame in 0..3 {
            late.run_frame(NO_PADS, false).unwrap();
            exact.run_frame(NO_PADS, false).unwrap();
            assert!(late.save_state().unwrap() == exact.save_state().unwrap(), "{delay} {frame}");
        }
        let [clock, current] = [0xF00, 0xF04].map(|at| dmem(&mut late, DMEM | at));
        // The RSP saw the transfer move, and went on
        assert!(current > 0x10_0000 && clock > delay, "{delay} {clock} {current:x}");
        // The handler kept Count
        assert!(late.bus.rcp.pif.boot_ended() && sums(&mut late).0 > 0);
        let rsp = |console: &Machine<Joined>| console.stops()[0].count;
        eprintln!("{delay}: {} stops, {} with each event", rsp(&late), rsp(&exact));
    }
}

const DMEM: u32 = 0x0400_0000;

#[test]
fn a_processor_that_goes_on_at_the_rsp_s_stops_does_the_same_as_one_that_returns_at_each() {
    use crate::programs::rsp_waits_for_dpc;
    let programs = [rsp_rounds(), rsp_waits_for_dpc(40), rsp_waits_for_dpc(900)];
    for (number, program) in programs.iter().enumerate() {
        // The states of each frame are the same whether the processor parks or not
        let mut states: Vec<Vec<Vec<u8>>> = Vec::new();
        for parks in [true, false] {
            let mut frames = Vec::new();
            let mut goes_on = console(program);
            let mut returns = console(program);
            returns.bus.passes_stops = false;
            // With the RSP's stops at its signals, which happen more often
            for console in [&mut goes_on, &mut returns] {
                console.bus.parks = parks;
                console.bus.leads = false;
            }
            for frame in 0..3 {
                goes_on.run_frame(NO_PADS, true).unwrap();
                returns.run_frame(NO_PADS, true).unwrap();
                let state = goes_on.save_state().unwrap();
                assert!(state == returns.save_state().unwrap(), "{number} {parks} {frame}");
                frames.push(state);
                assert_eq!(goes_on.sound(), returns.sound());
            }
            let rsp = |console: &Machine<Joined>| console.stops()[0].count;
            assert_eq!(rsp(&goes_on), rsp(&returns), "{number} {parks}");
            let went_on = goes_on.stops()[0].went_on;
            assert!(went_on > 5 && returns.stops()[0].went_on == 0, "{number} {parks} {went_on}");
            states.push(frames);
        }
        assert!(states[0] == states[1], "{number}");
    }
}

#[test]
fn an_rsp_that_leads_does_the_same_as_one_that_does_not() {
    use crate::programs::rsp_waits_for_dpc;
    let programs = [rsp_rounds(), rsp_waits_for_dpc(40), rsp_waits_for_dpc(900)];
    let (mut all_led, mut all_undone) = (0, 0);
    for (number, program) in programs.iter().enumerate() {
        for parks in [true, false] {
            let mut leads = console(program);
            let mut follows = console(program);
            follows.bus.leads = false;
            for console in [&mut leads, &mut follows] {
                console.bus.parks = parks;
            }
            for frame in 0..3 {
                leads.run_frame(NO_PADS, true).unwrap();
                follows.run_frame(NO_PADS, true).unwrap();
                let same = leads.save_state().unwrap() == follows.save_state().unwrap();
                assert!(same, "{number} {parks} {frame}");
                assert_eq!(leads.sound(), follows.sound());
            }
            let [led, undone] = leads.bus.lead_counts;
            eprintln!("{number} {parks}: led {led} times, undone {undone}");
            assert_eq!(follows.bus.lead_counts[0], 0);
            (all_led, all_undone) = (all_led + led, all_undone + undone);
        }
    }
    // A loop that waits for the RDP leads little, as its leads are short
    assert!(all_led > 1000 && all_undone > 20, "{all_led} {all_undone}");
}

#[test]
fn a_parked_processor_sees_an_interrupt_that_came_while_it_was_stopped_however_the_rsp_stops_it() {
    use crate::programs::rsp_runs_vi_interrupts;
    let mut plain = console(&rsp_runs_vi_interrupts());
    let mut each = console(&rsp_runs_vi_interrupts());
    // At each of the RSP's steps, so that the processor often returns at once after an event
    each.bus.exact_rsp = true;
    each.bus.look_at_rsp();
    for frame in 0..4 {
        plain.run_frame(NO_PADS, false).unwrap();
        each.run_frame(NO_PADS, false).unwrap();
        assert!(plain.save_state().unwrap() == each.save_state().unwrap(), "{frame}");
    }
    let memory = plain.memory();
    let word = |at: usize| u32::from_be_bytes(memory[at..at + 4].try_into().unwrap());
    assert!(word(0x2000) >= 3 && word(0x3000) != 0, "{}", word(0x2000));
    assert!(plain.stops()[0].parked > 100 || each.stops()[0].parked > 100);
}

#[test]
fn the_scheduler_s_counters_change_nothing_and_count_each_part_s_calls() {
    use crate::programs::rsp_waits_for_dpc;
    let programs = [rsp_rounds(), rsp_waits_for_dpc(40), rsp_waits_for_dpc(900)];
    for (number, program) in programs.iter().enumerate() {
        for parks in [true, false] {
            let mut counted = console(program);
            let mut plain = console(program);
            counted.bus.rcp.calls = Some(Box::default());
            for console in [&mut counted, &mut plain] {
                console.bus.parks = parks;
            }
            for frame in 0..3 {
                counted.run_frame(NO_PADS, true).unwrap();
                plain.run_frame(NO_PADS, true).unwrap();
                let same = counted.save_state().unwrap() == plain.save_state().unwrap();
                assert!(same, "{number} {parks} {frame}");
                assert_eq!(counted.sound(), plain.sound());
            }
            let parts = counted.bus.rcp.calls.as_ref().unwrap().parts();
            let part = |name: &str| parts.iter().find(|part| part.name == name).unwrap().stats;
            let (processor, rsp) = (part("processor"), part("rsp_run_to"));
            let rsp_ran =
                rsp.cycles + part("rsp_run_to_call").cycles + part("rsp_run_to_signal").cycles;
            // The processor ran for most of three frames, parked or not, and the RSP's programs ran
            let ran = processor.cycles + part("processor_held").cycles;
            assert!(processor.calls > 0 && ran > 1_000_000, "{number} {parks} {processor:?}");
            assert!(rsp_ran > 100, "{number} {parks} {rsp_ran}");
            // The VI is off, so each frame ends at its limit
            assert!(part("frame_limit").calls >= 3, "{number} {parks}");
            // Each call of the processor and of the RSP's program has one reason; a lead's can still wait for its call
            let ended = counted.bus.rcp.calls.as_ref().unwrap().why();
            for name in ["processor", "rsp_run_to", "rsp_run_to_call", "rsp_run_to_signal"] {
                let reasons: u64 =
                    ended.iter().filter(|e| e.part == name).map(|e| e.short + e.long).sum();
                let calls = part(name).calls;
                assert!(
                    reasons == calls || reasons + 1 == calls,
                    "{number} {parks} {name} {reasons} {calls}"
                );
            }
            for part in &parts {
                assert_eq!(
                    part.stats.by_length.iter().sum::<u64>(),
                    part.stats.calls,
                    "{}",
                    part.name
                );
            }
        }
    }
}

#[test]
fn an_idle_rsp_that_is_not_run_until_it_is_needed_does_the_same_as_one_that_is_run_at_each_access()
{
    use crate::programs::{rsp_runs_vi_interrupts, rsp_waits_for_dpc};
    let programs =
        [rsp_rounds(), rsp_waits_for_dpc(40), rsp_waits_for_dpc(900), rsp_runs_vi_interrupts()];
    for (number, program) in programs.iter().enumerate() {
        for (parks, leads) in [(true, true), (false, true), (true, false)] {
            let mut skips = console(program);
            let mut runs = console(program);
            runs.bus.skips_idle_rsp = false;
            for console in [&mut skips, &mut runs] {
                (console.bus.parks, console.bus.leads) = (parks, leads);
                console.bus.rcp.calls = Some(Box::default());
            }
            for frame in 0..3 {
                skips.run_frame(NO_PADS, true).unwrap();
                runs.run_frame(NO_PADS, true).unwrap();
                let same = skips.save_state().unwrap() == runs.save_state().unwrap();
                assert!(same, "{number} {parks} {leads} {frame}");
                assert_eq!(skips.sound(), runs.sound());
            }
            let halted = |console: &Machine<Joined>| {
                let parts = console.bus.rcp.calls.as_ref().unwrap().parts();
                parts.iter().find(|part| part.name == "rsp_halted").unwrap().stats.calls
            };
            // While it is halted, it is run for accesses that do not reach it and for events only while its DMA goes on
            let needless = |console: &Machine<Joined>| -> u64 {
                let ended = console.bus.rcp.calls.as_ref().unwrap().why();
                let needed = [
                    "access: the RSP",
                    "access: the RDP's registers",
                    "back after",
                    "catch-up",
                    "the boot",
                ];
                ended
                    .iter()
                    .filter(|e| {
                        e.part == "rsp_halted"
                            && !needed.iter().any(|why| e.reason.starts_with(why))
                    })
                    .map(|e| e.short + e.long)
                    .sum()
            };
            let (fewer, more) = (needless(&skips), needless(&runs));
            assert!(
                fewer * 2 < more && halted(&skips) < halted(&runs),
                "{number} {parks} {leads} {fewer} {more}"
            );
        }
    }
}

#[test]
fn a_processor_parked_across_all_events_does_the_same_as_one_parked_only_for_the_rsp_s_stops() {
    use crate::programs::{rsp_runs_vi_interrupts, rsp_waits_for_dpc};
    let programs =
        [rsp_rounds(), rsp_waits_for_dpc(40), rsp_waits_for_dpc(900), rsp_runs_vi_interrupts()];
    let mut all_parked = 0;
    for (number, program) in programs.iter().enumerate() {
        for leads in [true, false] {
            let mut over_all = console(program);
            let mut only_rsp = console(program);
            only_rsp.bus.parks_at_events = false;
            for console in [&mut over_all, &mut only_rsp] {
                console.bus.leads = leads;
            }
            for frame in 0..4 {
                over_all.run_frame(NO_PADS, true).unwrap();
                only_rsp.run_frame(NO_PADS, true).unwrap();
                let same = over_all.save_state().unwrap() == only_rsp.save_state().unwrap();
                assert!(same, "{number} {leads} {frame}");
                assert_eq!(over_all.sound(), only_rsp.sound());
            }
            // Parked at events that are not the RSP's
            let others = |console: &Machine<Joined>| -> u64 {
                console.stops()[1..].iter().map(|stop| stop.parked).sum()
            };
            assert_eq!(others(&only_rsp), 0);
            all_parked += others(&over_all);
        }
    }
    assert!(all_parked > 100, "{all_parked}");
}

#[test]
fn a_lead_that_reads_the_rdp_s_registers_ahead_does_the_same_as_one_that_stops_before_them() {
    use crate::programs::{rsp_runs_vi_interrupts, rsp_waits_for_dpc};
    let programs =
        [rsp_rounds(), rsp_waits_for_dpc(40), rsp_waits_for_dpc(900), rsp_runs_vi_interrupts()];
    let mut longer = 0;
    for (number, program) in programs.iter().enumerate() {
        for parks in [true, false] {
            let mut ahead = console(program);
            let mut before = console(program);
            before.bus.reads_ahead = false;
            for console in [&mut ahead, &mut before] {
                console.bus.parks = parks;
                console.bus.rcp.calls = Some(Box::default());
            }
            for frame in 0..4 {
                ahead.run_frame(NO_PADS, true).unwrap();
                before.run_frame(NO_PADS, true).unwrap();
                let same = ahead.save_state().unwrap() == before.save_state().unwrap();
                assert!(same, "{number} {parks} {frame}");
                assert_eq!(ahead.sound(), before.sound());
            }
            let leads = |console: &Machine<Joined>| {
                let parts = console.bus.rcp.calls.as_ref().unwrap().parts();
                parts.iter().find(|part| part.name == "rsp_run_to_call").unwrap().stats
            };
            let (a, b) = (leads(&ahead), leads(&before));
            longer += u64::from(a.calls > 0 && b.calls > 0 && a.mean() > b.mean());
        }
    }
    // In the programs whose RSP waits for the RDP, leads go on over the reads
    assert!(longer >= 2, "{longer}");
}

#[test]
fn loops_that_mask_interrupts_or_wait_for_a_time_are_passed_and_parked_as_each_step_would() {
    use crate::programs::{vi_interrupts_while_masks_change, vi_interrupts_while_time_passes};
    let programs = [vi_interrupts_while_masks_change(), vi_interrupts_while_time_passes()];
    for (number, program) in programs.iter().enumerate() {
        let mut exact = console(program);
        exact.processor.processor.pass_waits(false);
        let mut others = [(true, true), (true, false), (false, true)].map(|(parks, leads)| {
            let mut other = console(program);
            (other.bus.parks, other.bus.leads) = (parks, leads);
            other
        });
        for frame in 0..5 {
            exact.run_frame(NO_PADS, true).unwrap();
            let state = exact.save_state().unwrap();
            for (which, other) in others.iter_mut().enumerate() {
                other.run_frame(NO_PADS, true).unwrap();
                assert!(other.save_state().unwrap() == state, "{number} {which} {frame}");
                assert_eq!(other.sound(), exact.sound());
            }
        }
        // The interrupts came
        assert!(sums(&mut exact).1 > 3);
        assert_eq!(exact.processor.processor.wait_counts().rounds_passed, 0);
        for other in &others {
            let counts = other.processor.processor.wait_counts();
            let passed = if number == 0 { counts.cycles_with_bus } else { counts.cycles_moving };
            assert!(passed > 4_000_000, "{number} {counts:?}");
        }
        let parked: u64 = others[0].stops()[1..].iter().map(|stop| stop.parked).sum();
        assert!(parked > 10, "{number} {parked}");
    }
}

#[test]
fn a_lead_that_is_taken_back_reads_the_rdp_s_registers_as_it_did_before() {
    let program = crate::programs::rsp_sums_dpc_while_the_processor_looks();
    for waits in [true, false] {
        let mut exact = console(&program);
        exact.bus.leads = false;
        let mut leads = console(&program);
        leads.processor.processor.pass_waits(waits);
        for frame in 0..4 {
            exact.run_frame(NO_PADS, true).unwrap();
            leads.run_frame(NO_PADS, true).unwrap();
            let same = exact.save_state().unwrap() == leads.save_state().unwrap();
            assert!(same, "{waits} {frame}");
        }
        let [_, undone] = leads.bus.lead_counts;
        assert!(undone > 100, "{undone} leads were taken back");
    }
}

#[test]
fn how_long_a_dpc_register_stays_the_same_is_not_answered_from_a_later_state() {
    use crate::{parts::RspBus, time::of_rcp};
    let mut console = console(&rsp_rounds());
    let rcp = &mut console.bus.rcp;
    let from = rcp.devices.now / crate::time::RCP;
    let dmem = [0; 4096];
    rcp.write_dpc(from, 0, 0x1000, &dmem);
    rcp.write_dpc(from, 1, 0x3000, &dmem);
    // The RSP reads DPC_CURRENT, which is register 2
    let at = from + 1;
    let before = RspBus::read_dpc(rcp, at, 2);
    let promised = RspBus::dpc_steady_until(rcp, at, 1 << 2);
    // And asks only after it has changed
    rcp.devices.now = of_rcp(at + 5000);
    rcp.run_rdp();
    assert_ne!(rcp.devices.dpc.read(at + 5000, 2), before);
    assert!(RspBus::dpc_steady_until(rcp, at, 1 << 2) <= promised);
    rcp.ahead = Some(rcp.ahead());
    assert!(n64_rsp::Bus::dpc_steady_until(rcp, at, 1 << 2) <= promised);
}
