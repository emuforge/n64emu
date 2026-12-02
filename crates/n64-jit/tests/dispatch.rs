//! **The dispatcher, with a made-up front end that has its own little interpreter:** runs give what the interpreter alone gives for the
//! same limits, a source whose words changed is not entered, units are found again by their words, the hot list compiles them at the
//! start, keys without a unit stay cheap, and lockstep finds a fault that was put into the front end's compiler.
//!
//! The made-up machine has four 64-bit registers, 256 bytes of data in its state, and 256 words of code in the host. A unit is a page of
//! 16 words. Its instructions take 1 to 3 cycles; `OUT` calls the host, which can ask the run to stop or bring its limit earlier, and
//! `SLOW` is never compiled.

use std::collections::HashMap;
use std::mem::offset_of;

use n64_jit::ir::{Block, InstBuilder, types};
use n64_jit::{
    Call, Calls, Check, Emit, Error, FrontEnd, HotList, Jit, REGIONS, RawRegion, RegionId, RunEnd,
    Settings, Source, Stop,
};

const CODE: u64 = 256;
const PAGE: u64 = 16;

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Toy {
    r: [u64; 4],
    pc: u64,
    time: u64,
    data: [u8; 256],
}

#[derive(Clone, Debug, Default)]
struct Host {
    /// The code, 4 bytes for each word, little-endian.
    code: Vec<u8>,
    /// What `OUT` gave.
    log: Vec<u64>,
    /// Every so many `OUT`s, the run has to stop.
    contact_every: u64,
    /// The last step of the interpreter asked the run to stop, or brought the limit to this time.
    contact: bool,
    pull: Option<u64>,
}

impl Host {
    fn word(&self, at: u64) -> u32 {
        let at = (at % CODE) as usize * 4;
        u32::from_le_bytes(self.code[at..at + 4].try_into().unwrap())
    }

    fn set_word(&mut self, at: u64, word: u32) {
        let at = (at % CODE) as usize * 4;
        self.code[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    /// What `OUT` does: it notes the value, says whether the run has to stop, and whether the limit comes 5 cycles after it.
    fn out(&mut self, value: u64) -> (bool, bool) {
        self.log.push(value);
        ((self.log.len() as u64).is_multiple_of(self.contact_every), value.is_multiple_of(3))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    AddI(usize, u64),
    Add(usize, usize),
    XorShift(usize, usize),
    Load(usize, usize, u64),
    Store(usize, usize, u64),
    BranchNotZero(usize, u64),
    Jump(u64),
    Out(usize),
    Slow(usize),
    Nop,
}

impl Op {
    fn of(word: u32) -> Self {
        let (a, b, imm) =
            ((word >> 16) as usize & 3, (word >> 8) as usize & 3, u64::from(word & 0xFF));
        match (word >> 24) % 10 {
            0 => Self::AddI(a, imm),
            1 => Self::Add(a, b),
            2 => Self::XorShift(a, b),
            3 => Self::Load(a, b, imm),
            4 => Self::Store(a, b, imm),
            5 => Self::BranchNotZero(a, imm),
            6 => Self::Jump(imm),
            7 => Self::Out(a),
            8 => Self::Slow(a),
            _ => Self::Nop,
        }
    }

    fn cycles(self) -> u32 {
        match self {
            Self::Load(..) | Self::Store(..) => 2,
            Self::Slow(_) => 3,
            _ => 1,
        }
    }
}

/// The data's index of a load or store: masked into the 256 bytes and aligned to 8, as a region does it.
fn index(base: u64, imm: u64) -> usize {
    (base.wrapping_add(imm) & (255 & !7)) as usize
}

struct Front {
    calls: Calls<Front>,
    /// A fault in the compiler, for lockstep to find: `ADD` subtracts.
    fault: bool,
    /// How often [`FrontEnd::source`] was asked.
    sources: u64,
}

/// `OUT`'s call: the host notes the value, the cycle is spent here, and the run stops or its limit comes earlier, as the host says.
fn out(call: &mut Call<'_, Front>, value: u64, _: u64) -> u64 {
    let (stop, pull) = call.host.out(value);
    call.spend(1);
    if pull {
        call.stop_within(5);
    }
    if stop {
        call.stop_now();
    }
    0
}

fn register(n: usize) -> usize {
    offset_of!(Toy, r) + 8 * n
}

impl Front {
    fn new(fault: bool) -> Self {
        Self { calls: Calls::new(&[out]), fault, sources: 0 }
    }

    /// One block of guest code from `start`, up to a branch, a jump, an `OUT`, a `SLOW` or the end of the page.
    fn block(&self, emit: &mut Emit<'_>, page: u64, start: u64, blocks: &mut Blocks) {
        let in_page = |at: u64| (page..page + PAGE).contains(&at);
        // The instructions of the block, and how it ends
        let mut ops = Vec::new();
        let mut at = start;
        let end = loop {
            if !in_page(at) {
                break None;
            }
            let op = Op::of(emit_word(blocks, at));
            match op {
                Op::Out(_) | Op::Slow(_) if at != start => break None,
                Op::BranchNotZero(..) | Op::Jump(_) | Op::Out(_) | Op::Slow(_) => break Some(op),
                _ => ops.push(op),
            }
            at += 1;
        };
        let cycles = ops.iter().map(|op| op.cycles()).sum::<u32>()
            + end.map_or(0, |op| if matches!(op, Op::Slow(_)) { 0 } else { op.cycles() });
        if let Some(Op::Slow(_)) = end {
            emit.exit_at(Stop::Fallback, start);
            return;
        }
        emit.begin_block(cycles, start);
        for op in ops {
            let load = |emit: &mut Emit<'_>, n| emit.load_state(types::I64, register(n));
            match op {
                Op::AddI(a, imm) => {
                    let value = load(emit, a);
                    let value = emit.builder().ins().iadd_imm(value, imm as i64);
                    emit.store_state(register(a), value);
                }
                Op::Add(a, b) => {
                    let (x, y) = (load(emit, a), load(emit, b));
                    let value = if self.fault {
                        emit.builder().ins().isub(x, y)
                    } else {
                        emit.builder().ins().iadd(x, y)
                    };
                    emit.store_state(register(a), value);
                }
                Op::XorShift(a, b) => {
                    let (x, y) = (load(emit, a), load(emit, b));
                    let y = emit.builder().ins().ishl_imm(y, 3);
                    let value = emit.builder().ins().bxor(x, y);
                    emit.store_state(register(a), value);
                }
                Op::Load(a, b, imm) => {
                    let base = load(emit, b);
                    let at = emit.builder().ins().iadd_imm(base, imm as i64);
                    let value = emit.load_region(RegionId(0), types::I64, at);
                    emit.store_state(register(a), value);
                }
                Op::Store(a, b, imm) => {
                    let (value, base) = (load(emit, a), load(emit, b));
                    let at = emit.builder().ins().iadd_imm(base, imm as i64);
                    emit.store_region(RegionId(0), at, value);
                }
                Op::Nop => {}
                _ => unreachable!(),
            }
        }
        let pc = |emit: &mut Emit<'_>, to: u64| {
            let to = emit.builder().ins().iconst(types::I64, to as i64);
            emit.store_state(offset_of!(Toy, pc), to);
        };
        let mut then = |emit: &mut Emit<'_>, to: u64| {
            pc(emit, to);
            let block = in_page(to).then(|| blocks.at(emit, to));
            emit.end_block(cycles, to, block);
        };
        match end {
            None => then(emit, at % CODE),
            Some(Op::Jump(to)) => then(emit, to),
            Some(Op::BranchNotZero(a, to)) => {
                let value = emit.load_state(types::I64, register(a));
                let value = emit.builder().ins().iadd_imm(value, -1);
                emit.store_state(register(a), value);
                let (taken, not) = (emit.builder().create_block(), emit.builder().create_block());
                emit.builder().ins().brif(value, taken, &[], not, &[]);
                emit.builder().switch_to_block(taken);
                then(emit, to);
                emit.builder().switch_to_block(not);
                then(emit, (at + 1) % CODE);
            }
            Some(Op::Out(a)) => {
                // Its cycle is spent in the call, so that a stop after it has it
                let next = (at + 1) % CODE;
                pc(emit, next);
                let value = emit.load_state(types::I64, register(a));
                let zero = emit.builder().ins().iconst(types::I64, 0);
                emit.call(0, value, zero, Some(next));
                let block = in_page(next).then(|| blocks.at(emit, next));
                emit.end_block(0, next, block);
            }
            _ => unreachable!(),
        }
    }
}

/// The blocks of guest code of the unit being made, by where they start, and those still to be filled.
struct Blocks {
    words: Vec<u32>,
    page: u64,
    made: HashMap<u64, Block>,
    to_fill: Vec<u64>,
}

impl Blocks {
    fn at(&mut self, emit: &mut Emit<'_>, start: u64) -> Block {
        *self.made.entry(start).or_insert_with(|| {
            self.to_fill.push(start);
            emit.builder().create_block()
        })
    }
}

/// A word of the unit's source.
fn emit_word(blocks: &Blocks, at: u64) -> u32 {
    blocks.words[(at - blocks.page) as usize]
}

impl FrontEnd for Front {
    type State = Toy;
    type Host = Host;
    const REGIONS: usize = 2;
    const NAME: [u8; 4] = *b"TOY ";

    fn key(state: &Toy) -> u64 {
        state.pc
    }

    fn now(state: &Toy) -> u64 {
        state.time
    }

    fn spend(state: &mut Toy, cycles: u64) {
        state.time += cycles;
    }

    fn regions(state: &mut Toy, host: &mut Host) -> [RawRegion; REGIONS] {
        let mut regions = [RawRegion::none(); REGIONS];
        regions[0] = RawRegion::of(&mut state.data).unwrap();
        regions[1] = RawRegion::of(&mut host.code).unwrap();
        regions
    }

    /// The page of the key, but none for the last page, which the interpreter always runs.
    fn source(&mut self, _: &Toy, host: &Host, key: u64) -> Option<Source> {
        self.sources += 1;
        let page = key / PAGE * PAGE;
        (page < CODE - PAGE).then(|| Source {
            space: 0,
            address: page,
            mode: 0,
            words: (page..page + PAGE).map(|at| host.word(at)).collect(),
        })
    }

    fn entries(&mut self, _: &Source, wanted: u64) -> Vec<u64> {
        vec![wanted]
    }

    fn build(
        &mut self,
        source: &Source,
        entries: &[u64],
        emit: &mut Emit<'_>,
    ) -> Result<(), Error> {
        let page = source.address;
        let mut blocks = Blocks {
            words: source.words.to_vec(),
            page,
            made: HashMap::new(),
            to_fill: Vec::new(),
        };
        for (n, &key) in entries.iter().enumerate() {
            // The words are still the source's, or the unit is not entered
            let entry = emit.entries()[n];
            emit.builder().switch_to_block(entry);
            let mut differs = emit.builder().ins().iconst(types::I32, 0);
            for (at, &word) in source.words.iter().enumerate() {
                let index = emit.builder().ins().iconst(types::I64, (page + at as u64) as i64 * 4);
                let now = emit.load_region(RegionId(1), types::I32, index);
                let then = emit.builder().ins().iconst(types::I32, i64::from(word));
                let bits = emit.builder().ins().bxor(now, then);
                differs = emit.builder().ins().bor(differs, bits);
            }
            let (changed, same) = (emit.builder().create_block(), blocks.at(emit, key));
            emit.builder().ins().brif(differs, changed, &[], same, &[]);
            emit.builder().switch_to_block(changed);
            emit.exit_at(Stop::Changed, key);
        }
        while let Some(start) = blocks.to_fill.pop() {
            let block = blocks.made[&start];
            emit.builder().switch_to_block(block);
            self.block(emit, page, start, &mut blocks);
        }
        Ok(())
    }

    fn interpret(&mut self, state: &mut Toy, host: &mut Host) {
        (host.contact, host.pull) = (false, None);
        let op = Op::of(host.word(state.pc));
        let mut next = state.pc + 1;
        let r = &mut state.r;
        match op {
            Op::AddI(a, imm) => r[a] = r[a].wrapping_add(imm),
            Op::Add(a, b) => r[a] = r[a].wrapping_add(r[b]),
            Op::XorShift(a, b) => r[a] ^= r[b] << 3,
            Op::Load(a, b, imm) => {
                let at = index(r[b], imm);
                r[a] = u64::from_le_bytes(state.data[at..at + 8].try_into().unwrap());
            }
            Op::Store(a, b, imm) => {
                let at = index(r[b], imm);
                state.data[at..at + 8].copy_from_slice(&r[a].to_le_bytes());
            }
            Op::BranchNotZero(a, to) => {
                r[a] = r[a].wrapping_sub(1);
                if r[a] != 0 {
                    next = to;
                }
            }
            Op::Jump(to) => next = to,
            Op::Out(a) => {
                let (stop, pull) = host.out(r[a]);
                host.contact = stop;
                host.pull = pull.then_some(state.time + 1 + 5);
            }
            Op::Slow(a) => r[a] = r[a].rotate_left(7),
            Op::Nop => {}
        }
        state.pc = next % CODE;
        state.time += u64::from(op.cycles());
    }

    fn calls(&self) -> &Calls<Self> {
        &self.calls
    }

    fn after_step(&mut self, _: &Toy, host: &Host, limit: u64) -> Option<u64> {
        (!host.contact).then(|| host.pull.map_or(limit, |pull| pull.min(limit)))
    }

    /// The interpreter from `before` for the same cycles, with a host of its own that has the same code.
    fn compare(
        &mut self,
        before: &Toy,
        after: &Toy,
        host: &mut Host,
        cycles: u64,
    ) -> Result<(), String> {
        let mut state = before.clone();
        let mut own = Host { log: Vec::new(), ..host.clone() };
        while state.time < before.time + cycles {
            self.interpret(&mut state, &mut own);
        }
        let logged = &host.log[host.log.len().saturating_sub(own.log.len())..];
        if state != *after || own.log != logged {
            return Err(format!("a unit from {:#x} differs from the interpreter", before.pc));
        }
        Ok(())
    }
}

/// The interpreter alone, as a run of the dispatcher with no units.
fn interpreter(front: &mut Front, state: &mut Toy, host: &mut Host, mut limit: u64) -> RunEnd {
    while state.time < limit {
        front.interpret(state, host);
        match front.after_step(state, host, limit) {
            Some(earlier) => limit = earlier,
            None => return RunEnd::Contact,
        }
    }
    RunEnd::Limit
}

/// Numbers that look random and are the same in each run (xorshift64*).
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A random program, mostly of plain instructions, with branches that stay in their page more often than not, and few `OUT`s and `SLOW`s.
fn program(numbers: &mut Numbers) -> Vec<u8> {
    let mut code = Vec::new();
    for at in 0..CODE {
        let pick = numbers.below(100);
        let op = match pick {
            0..15 => 0,
            15..30 => 1,
            30..40 => 2,
            40..50 => 3,
            50..60 => 4,
            60..72 => 5,
            72..76 => 6,
            76..82 => 7,
            82..85 => 8,
            _ => 9,
        };
        let target = if numbers.below(4) == 0 {
            numbers.below(CODE)
        } else {
            at / PAGE * PAGE + numbers.below(PAGE)
        };
        let low = if op == 5 || op == 6 { target as u32 } else { numbers.next() as u32 & 0xFF };
        let word = op << 24 | (numbers.next() as u32 & 0x0003_0300) | low;
        code.extend(word.to_le_bytes());
    }
    code
}

fn start(numbers: &mut Numbers) -> (Toy, Host) {
    let mut toy =
        Toy { r: [0; 4], pc: numbers.below(CODE), time: numbers.below(1000), data: [0; 256] };
    // Small counters, so that loops end
    toy.r = [numbers.below(9), numbers.below(9), numbers.below(30), numbers.next()];
    toy.data.iter_mut().for_each(|byte| *byte = numbers.next() as u8);
    let host =
        Host { code: program(numbers), contact_every: 1 + numbers.below(20), ..Host::default() };
    (toy, host)
}

fn jit(fault: bool, check: Check) -> Jit<Front> {
    Jit::new(Front::new(fault), Settings { verify: true, ..Settings::default() }, check).unwrap()
}

/// Runs both from the same state, run after run with limits that look random, and checks that each run ends alike, with the same state
/// and what the host was given. Gives the number of runs.
fn same_as_the_interpreter(jit: &mut Jit<Front>, numbers: &mut Numbers, runs: u64) {
    let (mut toy, mut host) = start(numbers);
    let (mut alone, mut alone_host) = (toy.clone(), host.clone());
    let mut reference = Front::new(false);
    for run in 0..runs {
        let limit = toy.time + 1 + numbers.below(400);
        let end = jit.run(&mut toy, &mut host, limit);
        let expected = interpreter(&mut reference, &mut alone, &mut alone_host, limit);
        assert_eq!(end, expected, "run {run}");
        assert_eq!(toy, alone, "run {run}");
        assert_eq!(host.log, alone_host.log, "run {run}");
    }
}

#[test]
fn runs_give_what_the_interpreter_alone_gives_for_the_same_limits() {
    let mut numbers = Numbers(0xC0FFEE);
    let mut jit = jit(false, Check::Off);
    for _ in 0..40 {
        same_as_the_interpreter(&mut jit, &mut numbers, 60);
    }
    let counts = jit.counts();
    eprintln!("{counts:#?}");
    // Units ran, the interpreter ran keys without one and SLOW, and units chained and stopped before the limit
    assert!(counts.compiled_in_play > 50 && counts.compiled_cycles > 100_000, "{counts:?}");
    assert!(
        counts.fallbacks > 100 && counts.not_compiled > 100 && counts.limit_steps > 100,
        "{counts:?}"
    );
    // Units of one program are entered at the same keys of the next, whose words are others
    assert!(
        counts.stops[Stop::Contact as usize] > 10 && counts.stops[Stop::Changed as usize] > 10,
        "{counts:?}"
    );
    assert!(counts.entries < counts.compiled_cycles / 4, "units do not chain: {counts:?}");
}

#[test]
fn in_lockstep_runs_are_the_same_and_every_block_is_compared() {
    let mut numbers = Numbers(77);
    let mut jit = jit(false, Check::Lockstep);
    for _ in 0..10 {
        same_as_the_interpreter(&mut jit, &mut numbers, 40);
    }
    let counts = jit.counts();
    assert!(counts.compared > 1000 && counts.compared == counts.entries, "{counts:?}");
}

#[test]
fn lockstep_finds_a_fault_in_the_front_end_s_compiler() {
    let mut numbers = Numbers(5);
    let mut jit = jit(true, Check::Lockstep);
    let (mut toy, mut host) = start(&mut numbers);
    // ADD r0, r1 with r1 not 0, then a jump back
    toy.pc = 0;
    toy.r[1] = 3;
    host.set_word(0, 1 << 24 | 1 << 8);
    host.set_word(1, 6 << 24);
    let limit = toy.time + 100;
    let end = jit.run(&mut toy, &mut host, limit);
    assert!(matches!(&end, RunEnd::Differs(why) if why.contains("0x0")), "{end:?}");
    // Without the fault, the same is fine
    let mut jit = self::jit(false, Check::Lockstep);
    let (mut toy, mut host) = start(&mut Numbers(5));
    toy.pc = 0;
    toy.r[1] = 3;
    host.set_word(0, 1 << 24 | 1 << 8);
    host.set_word(1, 6 << 24);
    let limit = toy.time + 100;
    assert_eq!(jit.run(&mut toy, &mut host, limit), RunEnd::Limit);
}

/// A loop in page 0 that adds r1 to r0 a hundred times, with a word after it that can be changed.
fn loop_program() -> (Toy, Host) {
    let mut host =
        Host { code: vec![0; CODE as usize * 4], contact_every: u64::MAX, ..Host::default() };
    host.set_word(0, 1 << 24 | 1 << 8); // ADD r0, r1
    host.set_word(1, 5 << 24 | 2 << 16); // BNZ r2, 0
    host.set_word(2, 6 << 24 | 2); // JMP 2
    let mut toy = Toy { r: [0; 4], pc: 0, time: 0, data: [0; 256] };
    toy.r = [0, 1, 100, 0];
    (toy, host)
}

#[test]
fn a_unit_whose_words_changed_is_not_entered_and_the_new_words_get_their_own() {
    let (mut toy, mut host) = loop_program();
    let mut jit = jit(false, Check::Off);
    jit.run(&mut toy, &mut host, 1000);
    assert_eq!(toy.r[0], 100);
    let compiled = jit.counts().compiled_in_play;
    assert!(compiled >= 1);
    // ADD r0, r1 becomes XORSH r0, r1: the unit at 0 must not run the old code
    host.set_word(0, 2 << 24 | 1 << 8);
    let (mut alone, mut alone_host) = (toy.clone(), host.clone());
    for state in [&mut toy, &mut alone] {
        state.pc = 0;
        state.r[2] = 50;
    }
    jit.run(&mut toy, &mut host, 2000);
    interpreter(&mut Front::new(false), &mut alone, &mut alone_host, 2000);
    assert_eq!(toy, alone);
    let counts = jit.counts();
    assert!(counts.stops[Stop::Changed as usize] >= 1, "{counts:?}");
    let compiled = counts.compiled_in_play;
    assert!(compiled > 1, "{counts:?}");
    // Back to the first words: the first unit is found again, and nothing is compiled
    host.set_word(0, 1 << 24 | 1 << 8);
    toy.pc = 0;
    toy.r[2] = 10;
    let before = toy.r[0];
    jit.run(&mut toy, &mut host, 3000);
    assert_eq!(toy.r[0], before + 10);
    let counts = jit.counts();
    assert_eq!(counts.compiled_in_play, compiled, "{counts:?}");
    assert!(counts.found_again >= 1, "{counts:?}");
}

#[test]
fn a_hot_list_compiles_its_units_at_the_start_and_nothing_is_compiled_in_play() {
    let mut numbers = Numbers(31);
    let mut first = jit(false, Check::Off);
    let (toy, host) = start(&mut numbers);
    let (mut one, mut one_host) = (toy.clone(), host.clone());
    // Run after run, as `OUT` stops some
    let end = toy.time + 20_000;
    while one.time < end {
        first.run(&mut one, &mut one_host, end);
    }
    let hot = HotList::from_bytes(&first.hot_list().to_bytes()).unwrap();
    assert_eq!(hot, first.hot_list());
    assert!(hot.units.len() >= 3 && hot.front_end == *b"TOY ", "{}", hot.units.len());

    let mut second = jit(false, Check::Off);
    second.set_compile_in_play(false);
    second.prepare(&hot).unwrap();
    let (mut two, mut two_host) = (toy, host);
    while two.time < end {
        second.run(&mut two, &mut two_host, end);
    }
    assert_eq!((one, one_host.log), (two, two_host.log));
    let (a, b) = (first.counts(), second.counts());
    assert_eq!(b.compiled_at_start, hot.units.len() as u64);
    assert_eq!(b.compiled_in_play, 0);
    assert_eq!(b.compiled_cycles, a.compiled_cycles, "{a:?} {b:?}");
    // Its list has the same units again
    assert_eq!(second.hot_list(), hot);
    // A list of another front end is refused, and compiles nothing
    let mut third = jit(false, Check::Off);
    assert!(third.prepare(&HotList { front_end: *b"RSP ", ..hot }).is_err());
    assert_eq!(third.counts().compiled_at_start, 0);
}

#[test]
fn a_key_without_a_unit_asks_for_its_source_ever_more_rarely() {
    // A loop in the last page, which has no source, and only the interpreter
    let (mut toy, mut host) = loop_program();
    host.set_word(CODE - PAGE, 1 << 24 | 1 << 8);
    host.set_word(CODE - PAGE + 1, 5 << 24 | 2 << 16 | (CODE - PAGE) as u32);
    toy.pc = CODE - PAGE;
    toy.r[2] = 1 << 40;
    let mut jit = jit(false, Check::Off);
    jit.run(&mut toy, &mut host, 1_000_000);
    let counts = jit.counts();
    // A step of one cycle each
    assert_eq!(counts.not_compiled, 1_000_000, "{counts:?}");
    // Two keys, each asked about at its first visit and then after 16, 32, ... 4096 visits
    assert!(jit.front.sources < 2 * (1 + 9 + 500_000 / 4096), "{}", jit.front.sources);
    assert_eq!(counts.compiled_in_play, 0);
}

#[test]
fn with_compiling_in_play_off_only_the_interpreter_runs_keys_that_no_unit_has() {
    let mut numbers = Numbers(8);
    let mut jit = jit(false, Check::Off);
    jit.set_compile_in_play(false);
    for _ in 0..10 {
        same_as_the_interpreter(&mut jit, &mut numbers, 50);
    }
    let counts = jit.counts();
    assert_eq!((counts.compiled_in_play, counts.entries, counts.compiled_cycles), (0, 0, 0));
    assert!(counts.not_compiled > 1000);
}

#[test]
fn a_run_at_or_after_its_limit_does_nothing() {
    let (mut toy, mut host) = loop_program();
    toy.time = 50;
    let before = toy.clone();
    let mut jit = jit(false, Check::Off);
    assert_eq!(jit.run(&mut toy, &mut host, 50), RunEnd::Limit);
    assert_eq!(jit.run(&mut toy, &mut host, 10), RunEnd::Limit);
    assert_eq!(toy, before);
    assert_eq!(jit.counts().runs, 2);
    assert_eq!(jit.counts().run_cycles.by_length[0], 2);
}

/// **For developers, in release:** how long the dispatcher takes for a step at a key without a unit, and for a unit's entry and exit that
/// the direct table finds. `cargo test --release -p n64-jit --test dispatch -- --ignored --nocapture`.
#[test]
#[ignore = "a timing, for developers"]
fn timing_of_the_hot_path() {
    use std::time::Instant;
    // Keys without a unit: the interpreter in a loop in the last page
    let (mut toy, mut host) = loop_program();
    host.set_word(CODE - PAGE, 1 << 24 | 1 << 8);
    host.set_word(CODE - PAGE + 1, 5 << 24 | 2 << 16 | (CODE - PAGE) as u32);
    toy.pc = CODE - PAGE;
    toy.r[2] = 1 << 40;
    let mut front = Front::new(false);
    let (mut alone, mut alone_host) = (toy.clone(), host.clone());
    let began = Instant::now();
    interpreter(&mut front, &mut alone, &mut alone_host, 10_000_000);
    let interpreter_ns = began.elapsed().as_nanos() as f64 / 1e7;
    let mut jit = jit(false, Check::Off);
    let began = Instant::now();
    jit.run(&mut toy, &mut host, 10_000_000);
    let run_ns = began.elapsed().as_nanos() as f64 / 1e7;
    eprintln!(
        "a step: interpreter alone {interpreter_ns:.2} ns, in a run at keys without a unit {run_ns:.2} ns"
    );
    // Units: a loop of one block, which leaves at each end as its next key is in the last page; the dispatcher enters it again each time
    let (mut toy, mut host) = loop_program();
    host.set_word(1, 6 << 24 | (CODE - PAGE) as u32); // JMP to the last page
    host.set_word(CODE - PAGE, 6 << 24); // which jumps back
    let mut jit = self::jit(false, Check::Off);
    let began = Instant::now();
    jit.run(&mut toy, &mut host, 10_000_000);
    let elapsed = began.elapsed().as_nanos() as f64;
    let counts = jit.counts();
    eprintln!(
        "an entry and exit of a unit, with a step of the interpreter: {:.2} ns ({} entries)",
        elapsed / counts.entries as f64,
        counts.entries
    );
}
