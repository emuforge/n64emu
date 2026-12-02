//! Blocks give the same as running each step in the plain way: random programs with jumps in delay slots, halts, DMA into IMEM
//! and writes of the processor, in pieces of any size, with accesses and loaded states.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use n64_rsp::decode::{BRANCH, decode};
use n64_rsp::{Bus, Rsp};

/// A program of any instructions, with more of those that can be seen from outside, and of
/// short jumps. Few of them halt. `quiet` is 0 for that, 1 for only a few that can be seen, and 2 for none.
/// With 2, no jump is in a delay slot either, as that counts as seen.
fn program(random: &mut Random, quiet: u32) -> Vec<u32> {
    let mut program: Vec<u32> = (0..1024)
        .map(|n| {
            let any = random.next();
            let kind = match quiet {
                0 => random.below(40),
                1 => random.below(400),
                _ => 40,
            };
            let near = random.below(24) as i32 - 12;
            match kind {
                0 => [BREAK, NOP, NOP][random.below(3) as usize],
                1 => mtc0(any & 31, 4),
                2 | 3 => mtc0(any & 31, [0, 1, 2, 3, 7][random.below(5) as usize]),
                4 => mtc0(any & 31, 8 + any % 8),
                5 => mfc0(any & 31, any >> 8 & 15),
                6 if random.below(4) == 0 => jr(any & 31),
                _ => match random.below(16) {
                    0 => bne(any & 31, any >> 8 & 31, near),
                    1 => beq(any & 31, any >> 8 & 31, near),
                    2 => j((4 * n + 4 * near) as u32 & 0xfff),
                    3 => addiu(any & 31, any >> 8 & 31, near),
                    4 => ori(any & 31, 0, any as i32 >> 8 & 0x1fff),
                    5 => lw(any & 31, any as i32 >> 8 & 0xfff, 0),
                    6 => sw(any & 31, any as i32 >> 8 & 0xfff, 0),
                    7 => lwc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                    8 => swc2(any & 15, any >> 8 & 31, any >> 13 & 15, near, 0),
                    9 => move2(any >> 8 & 6, any & 31, any >> 13 & 31, any >> 18 & 15),
                    _ => vector(any & 63, any >> 6 & 31, any >> 11 & 31, any >> 16 & 31, any >> 28),
                },
            }
        })
        .collect();
    if quiet == 2 {
        let jumps = |word: u32| decode(word).has(BRANCH);
        for n in 0..1024 {
            if jumps(program[n]) && jumps(program[(n + 1) % 1024]) {
                program[(n + 1) % 1024] = NOP;
            }
        }
    }
    program
}

/// An RSP with a random program and registers that has just started, at time 10.
fn start(random: &mut Random, quiet: u32) -> (Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &program(random, quiet));
    for byte in rsp.dmem.iter_mut() {
        *byte = random.next() as u8;
    }
    for register in &mut rsp.scalar.r[1..] {
        *register = random.next() >> random.below(24);
    }
    for register in &mut rsp.vector.r {
        register.0 = random.lanes();
    }
    console.time = [None, Some(0), Some(70)][random.below(3) as usize];
    rsp.write(0, PC, random.next(), &mut console);
    let on_break = [0, 1 << 8][random.below(2) as usize];
    rsp.write(10, STATUS, 1 | on_break, &mut console);
    (rsp, console)
}

/// Something that the processor does. The same for each RSP that gets the same numbers.
fn access(rsp: &mut Rsp, console: &mut Console, at: u64, kind: u32, value: u32) -> u32 {
    match kind % 16 {
        0 => rsp.write(at, STATUS, value & 0x1ff_fffc | 1, console),
        1 => rsp.write(at, STATUS, 2, console),
        2 => rsp.write(at, PC, value, console),
        3 => rsp.write(at, IMEM + (value & 0xffc), value.rotate_left(9), console),
        4 => rsp.write(at, DMEM + (value & 0xffc), value.rotate_left(9), console),
        5 => rsp.write(at, DMA_ADDRESS, value, console),
        6 => rsp.write(at, DMA_RAM, value & 0xffff, console),
        7 => rsp.write(at, DMA_READ, value & 0xff00_70ff, console),
        8 => rsp.write(at, DMA_WRITE, value & 0xff00_70ff, console),
        9 => rsp.write(at, SEMAPHORE, 0, console),
        10 => return rsp.read(at, SEMAPHORE, console),
        11 => return rsp.read(at, STATUS, console),
        12 => return rsp.read(at, DMA_RAM, console),
        13 => return rsp.read(at, DMEM + (value & 0xffc), console),
        14 => return rsp.read(at, PC, console),
        // It goes on after it was halted.
        _ => rsp.write(at, STATUS, 1, console),
    }
    0
}

#[test]
fn blocks_give_the_same_as_plain_steps_in_any_pieces_with_accesses_and_loaded_states() {
    let mut random = Random::new(31);
    let mut steps = 0;
    for round in 0..600 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let (mut plain, mut its_console) = (rsp.clone(), console.clone());
        plain.set_plain_steps(true);
        let mut at = 10;
        for _ in 0..40 {
            for _ in 0..random.below(6) {
                let size = 1 << random.below(10);
                at += u64::from(random.below(size));
                rsp.run_to(at, &mut console);
                if random.below(3) == 0 {
                    plain.run_to(at, &mut its_console);
                }
            }
            plain.run_to(at, &mut its_console);
            assert!(rsp == plain, "round {round} at {at}");
            assert_eq!(console, its_console, "round {round} at {at}");
            if random.below(10) == 0 {
                let mut io = StateIo::save();
                rsp.state(&mut io);
                rsp = Rsp::new();
                rsp.state(&mut StateIo::load(io.into_bytes()));
                assert!(rsp.fits(at));
            }
            let (kind, value) = (random.next(), random.next());
            let read = access(&mut rsp, &mut console, at, kind, value);
            assert_eq!(access(&mut plain, &mut its_console, at, kind, value), read);
        }
        steps += plain.clock;
    }
    println!("{steps} cycles");
}

/// `run_to_signal` stops right after each step that sets the interrupt or writes to the RDP, with the state that `run_to` has at that time,
/// and there is no such call between two stops.
#[test]
fn running_to_a_signal_stops_where_run_to_would_be_after_it() {
    let mut random = Random::new(32);
    let mut stops = 0;
    for round in 0..600 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let (mut exact, mut its_console) = (rsp.clone(), console.clone());
        exact.set_plain_steps(random.below(2) == 0);
        let mut at = 10;
        for _ in 0..40 {
            let size = 1 << random.below(12);
            let until = at + u64::from(random.below(size));
            let reached = rsp.run_to_signal(until, &mut console);
            assert!(reached > at || reached == until, "round {round}: {reached} after {at}");
            let calls = its_console.calls.len();
            exact.run_to(reached, &mut its_console);
            assert!(rsp == exact, "round {round} at {reached}");
            assert_eq!(console, its_console, "round {round} at {reached}");
            let signals: Vec<u64> = its_console.calls[calls..]
                .iter()
                .filter(|(_, call)| matches!(call, Call::Interrupt(..) | Call::WriteDpc(..)))
                .map(|&(time, _)| time)
                .collect();
            if reached < until {
                stops += 1;
                assert_eq!(
                    signals.last(),
                    Some(&reached),
                    "round {round}: it stopped at {reached} without a signal"
                );
            }
            assert!(
                signals.iter().all(|&time| time == reached),
                "round {round}: {signals:?} before {reached}"
            );
            at = reached;
            if random.below(4) == 0 {
                let (kind, value) = (random.next(), random.next());
                let read = access(&mut rsp, &mut console, at, kind, value);
                assert_eq!(access(&mut exact, &mut its_console, at, kind, value), read);
            }
        }
    }
    println!("{stops} stops at signals");
    assert!(stops > 500, "{stops}");
}

/// A console that needs to know of writes to the RDP later, and whose rows of a DMA take at least as long as it says.
#[derive(Clone)]
struct Slack {
    console: Console,
    dpc: u64,
    dma: u64,
}

impl Bus for Slack {
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32 {
        self.console.dma_time(at, address, bytes, write)
    }
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) {
        self.console.dma_read(at, address, data);
    }
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) {
        self.console.dma_write(at, address, data);
    }
    fn read_dpc(&mut self, at: u64, register: u8) -> u32 {
        self.console.read_dpc(at, register)
    }
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
        self.console.write_dpc(at, register, value, dmem);
    }
    fn set_interrupt(&mut self, at: u64, on: bool) {
        self.console.set_interrupt(at, on);
    }
    fn dpc_write_slack(&self) -> u64 {
        self.dpc
    }
    fn dma_start_slack(&self) -> u64 {
        self.dma
    }
}

/// With slack, `next_signal` is never later than an interrupt, or than a write to the RDP plus its slack. Programs that start DMAs into IMEM
/// change what comes later, so the exact RSP is stepped one cycle at a time from the bound on.
#[test]
fn with_slack_no_interrupt_comes_before_next_signal_and_no_write_to_the_rdp_before_it_less_the_slack()
 {
    let mut random = Random::new(33);
    let mut later = 0;
    for round in 0..3000 {
        let (mut rsp, console) = start(&mut random, round % 3);
        let time = [70, 400][random.below(2) as usize];
        let mut console = Slack {
            console: Console { time: Some(time), ..console },
            dpc: u64::from(random.below(100)),
            dma: 0,
        };
        console.dma = u64::from(random.below(time + 1));
        let mut at = 10 + u64::from(random.below(2000));
        rsp.run_to(at, &mut console);
        let signal = rsp.next_signal();
        let plain = {
            let mut plain = rsp.clone();
            let mut no_slack = Slack { dpc: 0, dma: 0, ..console.clone() };
            plain.run_to(at, &mut no_slack);
            plain.next_signal()
        };
        later += u32::from(signal > plain);
        console.console.calls.clear();
        for _ in 0..2000 {
            at += 1;
            rsp.run_to(at, &mut console);
        }
        for (time, call) in &console.console.calls {
            let slack = match call {
                Call::Interrupt(..) => 0,
                Call::WriteDpc(..) => console.dpc,
                _ => continue,
            };
            let bound = signal.expect("there is a signal, so there has to be a time");
            assert!(
                bound <= time + slack,
                "round {round}: {call:?} at {time} before {bound} less {slack}"
            );
        }
    }
    println!("{later} bounds later than without slack");
    assert!(later > 200, "{later}");
}

/// A program of straight runs that end with a jump to an address in a register, some of which change that register on the way, and
/// places that set the interrupt, write to the RDP or start a DMA. The registers point at the starts of runs.
fn jumps(random: &mut Random) -> (Vec<u32>, Vec<u32>) {
    let mut program = Vec::new();
    let mut starts = Vec::new();
    while program.len() < 960 {
        starts.push(program.len() as u32 * 4);
        let jump = 1 + random.below(8);
        for _ in 0..random.below(12) {
            program.push(match random.below(40) {
                0..=5 => ori(jump, 0, random.below(0x400) as i32 * 4),
                6 => mtc0(29, 4),
                7 => mtc0(0, 8 + random.below(8)),
                8 => mtc0(23, 2),
                9 => lw(1 + random.below(10), random.below(0x400) as i32 * 4, 0),
                10 if random.below(8) == 0 => BREAK,
                _ => addiu(9 + random.below(10), 9 + random.below(10), random.below(100) as i32),
            });
        }
        program.push(if random.below(4) == 0 { special(0x09, 31, jump, 0) } else { jr(jump) });
        program.push(addiu(9 + random.below(10), 0, 1));
    }
    (program, starts)
}

/// With jumps to addresses in registers whose targets are known, nothing that `next_signal` is for comes before it.
#[test]
fn a_known_target_of_a_jump_to_a_register_keeps_next_signal_right() {
    let mut random = Random::new(34);
    let mut signals = 0;
    for round in 0..3000 {
        let (program, starts) = jumps(&mut random);
        let mut console = Console { time: Some(400), ..Console::default() };
        let mut rsp = Rsp::new();
        load(&mut rsp, &mut console, 0, &program);
        for register in &mut rsp.scalar.r[1..9] {
            *register = starts[random.below(starts.len() as u32) as usize];
        }
        rsp.scalar.r[29] = 0xaaaa_aa00 | random.below(4) << 3;
        rsp.scalar.r[23] = random.below(4) << 12 | 0xff8;
        rsp.write(10, PC, starts[random.below(starts.len() as u32) as usize], &mut console);
        rsp.write(10, STATUS, 1 | 1 << 8, &mut console);
        let mut at = 10 + u64::from(random.below(40));
        rsp.run_to(at, &mut console);
        let signal = rsp.next_signal();
        console.calls.clear();
        let mut exact = rsp.clone();
        exact.set_plain_steps(true);
        for _ in 0..300 {
            at += 1;
            exact.run_to(at, &mut console);
        }
        let first = console
            .calls
            .iter()
            .find(|(_, call)| matches!(call, Call::Interrupt(..) | Call::WriteDpc(..)));
        if let Some((time, call)) = first {
            signals += 1;
            let bound = signal.expect("there is a signal, so there has to be a time");
            assert!(bound <= *time, "round {round}: {call:?} at {time} before {bound}");
        }
    }
    // Without the check of what is written before the jump, round 1842 fails here.
    println!("{signals} signals");
    assert!(signals > 1000, "{signals}");
}

/// `run_to_call` makes no call, stops just before the first cycle that has one, and is then the same as `run_to` up to there.
#[test]
fn running_to_a_call_makes_none_and_stops_where_run_to_would_be() {
    let mut random = Random::new(35);
    let mut stops = 0;
    for round in 0..600 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let (mut exact, mut its_console) = (rsp.clone(), console.clone());
        exact.set_plain_steps(random.below(2) == 0);
        let mut at = 10;
        for _ in 0..40 {
            let size = 1 << random.below(12);
            let until = at + u64::from(random.below(size));
            let calls = console.calls.len();
            let reached = rsp.run_to_call(until, &mut console);
            assert_eq!(console.calls.len(), calls, "round {round}: a call before {reached}");
            assert!(
                reached >= at && reached <= until,
                "round {round}: {reached} from {at} to {until}"
            );
            exact.run_to(reached, &mut its_console);
            assert!(rsp == exact, "round {round} at {reached}");
            assert_eq!(console, its_console, "round {round} at {reached}");
            at = reached;
            if reached < until {
                stops += 1;
                assert_eq!(rsp.next_event(), Some(reached + 1), "round {round}");
                // The cycle with the call, with calls.
                let calls = its_console.calls.len();
                exact.run_to(reached + 1, &mut its_console);
                assert!(
                    its_console.calls.len() > calls,
                    "round {round}: no call at {}",
                    reached + 1
                );
                rsp.run_to(reached + 1, &mut console);
                assert!(rsp == exact && console == its_console, "round {round} at {}", reached + 1);
                at = reached + 1;
            }
            if random.below(4) == 0 {
                let (kind, value) = (random.next(), random.next());
                let read = access(&mut rsp, &mut console, at, kind, value);
                assert_eq!(access(&mut exact, &mut its_console, at, kind, value), read);
            }
        }
    }
    println!("{stops} stops before calls");
    assert!(stops > 3000, "{stops}");
}

/// A rewind makes the RSP the same as a copy made at the mark, after any run without calls, again and again.
#[test]
fn a_rewind_gives_the_state_of_the_mark() {
    let mut random = Random::new(36);
    let mut rewinds = 0;
    for round in 0..600 {
        let (mut rsp, mut console) = start(&mut random, round % 3);
        let mut at = 10 + u64::from(random.below(500));
        rsp.run_to(at, &mut console);
        assert!(!Rsp::new().rewind());
        rsp.mark();
        let (copy, its_console) = (rsp.clone(), console.clone());
        for _ in 0..1 + random.below(4) {
            let size = 1 << random.below(12);
            let reached = rsp.run_to_call(at + u64::from(random.below(size)), &mut console);
            assert!(rsp.rewind(), "round {round}");
            assert!(rsp == copy, "round {round}: not the same after running to {reached}");
            rewinds += 1;
        }
        // It goes on the same as the copy.
        let mut copy = (copy, its_console);
        at += 1 + u64::from(random.below(2000));
        rsp.run_to(at, &mut console);
        copy.0.run_to(at, &mut copy.1);
        assert!(rsp == copy.0 && console == copy.1, "round {round}");
        // An access forgets the mark.
        access(&mut rsp, &mut console, at, random.next(), random.next());
        assert!(!rsp.rewind(), "round {round}");
    }
    assert!(rewinds > 1000, "{rewinds}");
}
