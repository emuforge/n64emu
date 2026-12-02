//! Loops that wait for the RDP are passed. A console whose RDP registers change at chosen times, and which says so through
//! `dpc_steady_until` (exactly or too early), gives the same as running each round, in any pieces, with accesses, loaded
//! states and changes that it did not foresee. Nothing is seen before the times that are given.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use n64_rsp::{Bus, Rsp};

/// ANDI.
fn andi(rt: u32, rs: u32, value: i32) -> u32 {
    immediate(0x0c, rt, rs, value)
}

/// A change of one of the RDP's registers. `foreseen` is whether `dpc_steady_until` knows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    at: u64,
    register: u8,
    value: u32,
    foreseen: bool,
}

/// A console whose RDP's registers change at chosen times. It writes down what the RSP does, but for its reads of the RDP's
/// registers and its questions, as a loop that is passed does not make them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rdp {
    console: Console,
    registers: [u32; 8],
    /// Not yet in `registers`, in time order.
    changes: Vec<Change>,
    /// How much too early the answers are: 0 is exact.
    early: u64,
    /// The first read of a register, which is not compared.
    first_read: Option<u64>,
}

impl Rdp {
    fn new(random: &mut Random) -> Self {
        let mut at = 10;
        let mut changes = Vec::new();
        for _ in 0..random.below(200) {
            let spread = [4, 60, 2000][random.below(3) as usize];
            at += u64::from(1 + random.below(spread));
            let register = [3, 2, 1, 3, 2, 0, 5][random.below(7) as usize];
            changes.push(Change { at, register, value: random.below(4), foreseen: true });
        }
        let early = [0, 0, 1, 7, 100][random.below(5) as usize];
        Self { console: Console::default(), registers: [0; 8], changes, early, first_read: None }
    }

    /// The registers as they are at this time.
    fn come_to(&mut self, at: u64) {
        while let Some(change) = self.changes.first().filter(|change| change.at <= at) {
            self.registers[usize::from(change.register)] = change.value;
            self.changes.remove(0);
        }
    }

    /// The processor changes a register after `at`, which the answers did not foresee.
    fn change_unforeseen(&mut self, at: u64, register: u8, value: u32) {
        let change = Change { at: at + 1, register, value, foreseen: false };
        let place =
            self.changes.iter().position(|later| later.at > at + 1).unwrap_or(self.changes.len());
        self.changes.insert(place, change);
    }
}

impl Bus for Rdp {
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
        self.come_to(at);
        self.first_read.get_or_insert(at);
        self.registers[usize::from(register)]
    }

    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
        self.come_to(at);
        self.console.write_dpc(at, register, value, dmem);
        self.registers[usize::from(register)] = value & 3;
    }

    fn set_interrupt(&mut self, at: u64, on: bool) {
        self.console.set_interrupt(at, on);
    }

    fn dpc_steady_until(&mut self, at: u64, registers: u8) -> u64 {
        self.come_to(at);
        let next = self
            .changes
            .iter()
            .find(|change| change.foreseen && registers >> change.register & 1 != 0)
            .map_or(u64::MAX, |change| change.at);
        next.saturating_sub(self.early).max(at)
    }
}

/// Starts a DMA of a few rows.
fn dma(program: &mut Vec<u32>, random: &mut Random) {
    program.push(ori(21, 0, (random.below(0x100) * 8) as i32));
    program.push(mtc0(21, 0));
    program.push(ori(22, 0, (random.below(0x1000) * 8) as i32));
    program.push(mtc0(22, 1));
    program.push(lui(23, (random.below(4) << 4) as i32));
    program.push(ori(23, 23, ((random.below(4) << 12) | (random.below(16) * 8)) as i32));
    program.push(mtc0(23, 2 + random.below(2)));
}

/// A program with many loops that wait for the RDP, in the ways that microcode does, and some that do more than read it.
fn program(random: &mut Random) -> Vec<u32> {
    let mut program = Vec::new();
    while program.len() < 900 {
        let r = 1 + random.below(20);
        let bit = 1 << random.below(2);
        // A branch back to n instructions before it has the offset -(n + 1).
        match random.below(11) {
            0 | 1 => {
                // Until a bit of DPC_STATUS is clear.
                program.push(mfc0(r, 11));
                program.push(andi(r, r, bit));
                program.push(bne(r, 0, -3));
                program.push(NOP);
            }
            2 => {
                // Until it is set, with the AND in the delay slot.
                program.push(mfc0(r, 11));
                program.push(beq(r, 0, -2));
                program.push(andi(r, r, bit));
            }
            3 | 4 => {
                // Until DPC_CURRENT is DPC_END.
                program.push(mfc0(r, 10));
                program.push(mfc0(24, 9));
                program.push(bne(r, 24, -3));
                program.push(NOP);
            }
            5 => {
                // The RDP and the DMA, or the RDP's clock, which no answer covers here.
                program.push(mfc0(r, 11));
                program.push(mfc0(25, [6, 12, 13][random.below(3) as usize]));
                program.push(andi(r, r, bit));
                program.push(bne(r, 0, -4));
                program.push(NOP);
            }
            6 => {
                // With the vector unit, which is not passed.
                program.push(mfc0(r, 11));
                program.push(vector(random.below(64), random.below(32), random.below(32), 1, 0));
                program.push(andi(r, r, bit));
                program.push(bne(r, 0, -4));
                program.push(NOP);
            }
            7 => dma(&mut program, random),
            8 => {
                // A write to the RDP, an interrupt or a halt.
                program.push(match random.below(4) {
                    0 => BREAK,
                    1 => mtc0(r, 8 + random.below(4)),
                    _ => mtc0(29, 4),
                });
            }
            9 => {
                // A count, which is no wait, and reads the RDP.
                program.push(addiu(26, 0, random.below(30) as i32));
                program.push(mfc0(r, 10));
                program.push(addiu(26, 26, -1));
                program.push(bne(26, 0, -3));
                program.push(NOP);
            }
            _ => {
                for _ in 0..random.below(5) {
                    let any = random.next();
                    program.push(match random.below(3) {
                        0 => addiu(any & 31, any >> 8 & 31, any as i32 >> 16),
                        1 => lw(any & 31, any as i32 >> 8 & 0xfff, 0),
                        _ => NOP,
                    });
                }
            }
        }
    }
    program.push(j(0));
    program.push(NOP);
    program
}

/// An RSP with such a program that has just started at time 10, one that runs each round, and the console.
fn start(random: &mut Random) -> (Rsp, Rsp, Rdp) {
    let mut rdp = Rdp::new(random);
    let mut rsp = Rsp::new();
    load(&mut rsp, &mut rdp.console, 0, &program(random));
    rdp.console.calls.clear();
    for register in &mut rsp.scalar.r[1..] {
        *register = random.next() >> random.below(24);
    }
    rsp.scalar.r[29] = 0xaaaa_aa00;
    rdp.console.time = [None, Some(0), Some(70), Some(400)][random.below(4) as usize];
    let on_break = [0, 1 << 8][random.below(2) as usize];
    rsp.write(10, STATUS, 1 | on_break, &mut rdp);
    let mut exact = rsp.clone();
    exact.set_exact_waits(true);
    (rsp, exact, rdp)
}

/// Something that the processor does: an access to the RSP, or a change of the RDP's registers that was not foreseen.
fn access(rsp: &mut Rsp, rdp: &mut Rdp, at: u64, kind: u32, value: u32) -> u32 {
    match kind % 8 {
        0..=2 => {
            rdp.change_unforeseen(at, [0, 1, 2, 3][value as usize % 4], value >> 8 & 3);
            rsp.dpc_changed();
        }
        3 => rsp.write(at, STATUS, 2 << (9 + 2 * (value % 8)), rdp),
        4 => return rsp.read(at, STATUS, rdp),
        5 => rsp.write(at, DMEM + (value & 0xffc), value >> 8 & 1, rdp),
        // It goes on after a BREAK.
        _ => rsp.write(at, STATUS, 1, rdp),
    }
    0
}

#[test]
fn passing_waits_for_the_rdp_gives_the_same_as_running_each_round_in_any_pieces() {
    let mut random = Random::new(21);
    let (mut rounds, mut cycles, mut steps) = (0, 0, 0);
    for round in 0..400 {
        let (mut rsp, mut exact, mut rdp) = start(&mut random);
        let mut its_rdp = rdp.clone();
        let mut at = 10;
        for _ in 0..30 {
            for _ in 0..random.below(4) {
                let size = 1 << random.below(12);
                at += u64::from(random.below(size));
                rsp.run_to(at, &mut rdp);
            }
            at += 1;
            rsp.run_to(at, &mut rdp);
            exact.run_to(at, &mut its_rdp);
            assert!(rsp == exact, "round {round} at {at}");
            assert_eq!(rdp.console, its_rdp.console, "round {round} at {at}");
            if random.below(10) == 0 {
                let mut io = StateIo::save();
                rsp.state(&mut io);
                rsp = Rsp::new();
                rsp.state(&mut StateIo::load(io.into_bytes()));
                assert!(rsp.fits(at));
            }
            let (kind, value) = (random.next(), random.next());
            let read = access(&mut rsp, &mut rdp, at, kind, value);
            assert_eq!(access(&mut exact, &mut its_rdp, at, kind, value), read);
        }
        let (passed, passed_cycles) = rsp.passed_waits();
        rounds += passed;
        cycles += passed_cycles;
        steps += exact.clock;
    }
    println!("{rounds} rounds and {cycles} cycles passed, of {steps}");
    assert!(rounds > 50_000 && cycles > steps / 10, "{rounds} {cycles} {steps}");
}

/// The bounds are asked for once, from a state in the middle of a program, and the exact RSP is then stepped one cycle at a
/// time. Neither is later than the first call that it is for.
#[test]
fn nothing_is_seen_before_the_bounds_of_a_loop_that_waits_for_the_rdp() {
    let mut random = Random::new(22);
    let longer = (0..3000).fold(0, |longer, round| {
        let (mut rsp, _, mut rdp) = start(&mut random);
        let mut at = 10 + u64::from(random.below(3000));
        rsp.run_to(at, &mut rdp);
        let (signal, event) = (rsp.next_signal(), rsp.next_event());
        assert!(signal.is_none_or(|signal| signal > at) && event.is_none_or(|event| event > at));
        let plain = {
            let mut plain = rsp.clone();
            plain.forget_code();
            plain.next_signal()
        };
        let mut exact = rsp.clone();
        exact.set_exact_waits(true);
        rdp.console.calls.clear();
        rdp.first_read = None;
        for _ in 0..3000 {
            at += 1;
            exact.run_to(at, &mut rdp);
        }
        if let Some(time) = rdp.first_read {
            let bound = event.expect("there is a read, so there has to be an event");
            assert!(bound <= time, "round {round}: a read of the RDP at {time} before {bound}");
        }
        for (time, call) in &rdp.console.calls {
            let bound = event.expect("there is a call, so there has to be an event");
            assert!(bound <= *time, "round {round}: {call:?} at {time} before {bound}");
            if matches!(call, Call::Interrupt(..) | Call::WriteDpc(..)) {
                let bound = signal.expect("there is a signal, so there has to be a time");
                assert!(bound <= *time, "round {round}: {call:?} at {time} before {bound}");
            }
        }
        longer + u32::from(plain.is_some_and(|plain| signal.is_none_or(|signal| signal > plain)))
    });
    println!("{longer} bounds later than without");
    assert!(longer > 300, "{longer}");
}

/// Without an answer, nothing of such a loop is passed, and it is still the same.
#[test]
fn a_console_that_promises_nothing_has_each_round_run() {
    struct Silent(Rdp);
    impl Bus for Silent {
        fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32 {
            self.0.dma_time(at, address, bytes, write)
        }
        fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) {
            self.0.dma_read(at, address, data);
        }
        fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) {
            self.0.dma_write(at, address, data);
        }
        fn read_dpc(&mut self, at: u64, register: u8) -> u32 {
            self.0.read_dpc(at, register)
        }
        fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
            self.0.write_dpc(at, register, value, dmem);
        }
        fn set_interrupt(&mut self, at: u64, on: bool) {
            self.0.set_interrupt(at, on);
        }
    }
    let (mut rsp, mut console) = (Rsp::new(), Silent(Rdp::new(&mut Random::new(3))));
    console.0.changes = vec![Change { at: 5000, register: 3, value: 0, foreseen: true }];
    console.0.registers[3] = 1;
    load(
        &mut rsp,
        &mut console.0.console,
        0,
        &[mfc0(1, 11), andi(1, 1, 1), bne(1, 0, -3), NOP, BREAK],
    );
    rsp.write(0, STATUS, 1, &mut console);
    let mut with = (rsp.clone(), Rdp { changes: console.0.changes.clone(), ..console.0.clone() });
    rsp.run_to(6000, &mut console);
    with.0.run_to(6000, &mut with.1);
    assert!(rsp.status.halted && rsp == with.0);
    assert_eq!(rsp.passed_waits(), (0, 0));
    assert!(with.0.passed_waits().1 > 4500, "{:?}", with.0.passed_waits());
}
