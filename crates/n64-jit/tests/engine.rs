//! The engine, the frame and the exit protocol, with a made-up front end: a loop that adds a word of memory to a register in each block.

use std::mem::offset_of;

use n64_jit::ir::{InstBuilder, types};
use n64_jit::{
    Call, CallFn, Emit, Engine, Error, Exit, FrontEnd, OnHost, REGIONS, RawRegion, RegionId,
    Settings, Source, Stop,
};

#[repr(C)]
#[derive(Clone, Debug, Default)]
struct Toy {
    acc: u64,
    time: u64,
    calls: u64,
}

struct Host {
    memory: Vec<u8>,
    stop_at: u64,
}

struct Front;

/// Counts the call, writes the register to the host's memory at 16, and asks to stop once it reached `stop_at`.
fn note(call: &mut Call<'_, Front, Host>, acc: u64, _: u64) -> u64 {
    call.state.calls += 1;
    call.host.memory[16..24].copy_from_slice(&acc.to_le_bytes());
    if acc >= call.host.stop_at {
        call.stop_now();
    }
    acc
}

impl FrontEnd for Front {
    type State = Toy;
    const REGIONS: usize = 1;
    const CALL_COUNT: usize = 1;
    const NAME: [u8; 4] = *b"TOY ";
    fn key(_: &Toy) -> u64 {
        0
    }
    fn now(state: &Toy) -> u64 {
        state.time
    }
    fn spend(state: &mut Toy, cycles: u64) {
        state.time += cycles;
    }
    fn source(&mut self, _: &mut Toy, _: u64) -> Option<Source> {
        None
    }
    fn entries(&mut self, _: &Source, wanted: u64) -> Vec<u64> {
        vec![wanted]
    }
    fn build(&mut self, _: &Source, _: &[u64], _: &mut Emit<'_>) -> Result<(), Error> {
        Ok(())
    }
}

impl OnHost<Host> for Front {
    fn call(_: usize) -> CallFn<Self, Host> {
        note
    }
    fn regions(_: &mut Toy, host: &mut Host) -> [RawRegion; REGIONS] {
        let mut regions = [RawRegion::none(); REGIONS];
        regions[0] = RawRegion::of(&mut host.memory).unwrap();
        regions
    }
    fn interpret(&mut self, _: &mut Toy, _: &mut Host) {}
}

/// A loop: acc += the word at `index` of region 0; the call; 10 cycles; again.
fn toy_unit(engine: &mut Engine, index: i64) -> Result<n64_jit::Unit, Error> {
    engine.compile::<Front>(1, false, |emit| {
        let body = emit.builder().create_block();
        let entry = emit.entries()[0];
        emit.builder().switch_to_block(entry);
        emit.builder().ins().jump(body, &[]);
        emit.builder().switch_to_block(body);
        let acc = emit.load_state(types::I64, offset_of!(Toy, acc));
        let at = emit.builder().ins().iconst(types::I64, index);
        let word = emit.load_region(RegionId(0), types::I64, at);
        let acc = emit.builder().ins().iadd(acc, word);
        emit.store_state(offset_of!(Toy, acc), acc);
        let zero = emit.builder().ins().iconst(types::I64, 0);
        emit.call(0, acc, zero, Some(7));
        emit.end_block(10, 1, Some(body));
        Ok(())
    })
}

fn setup(stop_at: u64) -> (Engine, Front, Toy, Host) {
    let engine = Engine::new(Settings { verify: true, ..Settings::default() }).unwrap();
    let front = Front;
    let mut memory = vec![0; 256];
    memory[8..16].copy_from_slice(&5u64.to_le_bytes());
    (engine, front, Toy::default(), Host { memory, stop_at })
}

#[test]
fn a_unit_runs_whole_blocks_until_no_time_is_left() {
    let (mut engine, _, mut toy, mut host) = setup(u64::MAX);
    let unit = toy_unit(&mut engine, 8).unwrap();
    let exit = engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 35);
    assert_eq!(exit, Exit { stop: Stop::Limit, next: 1, cycles: 40, note: 0 });
    assert_eq!((toy.acc, toy.calls), (20, 4));
    assert_eq!(host.memory[16..24], 20u64.to_le_bytes());
}

#[test]
fn a_call_that_asks_to_stop_ends_the_run_after_it_and_spends_nothing_more() {
    let (mut engine, _, mut toy, mut host) = setup(10);
    let unit = toy_unit(&mut engine, 8).unwrap();
    let exit = engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 1000);
    // The second call sees 10: it stops before its block's end, so only the first block's cycles were spent.
    assert_eq!(exit, Exit { stop: Stop::Contact, next: 7, cycles: 10, note: 0 });
    assert_eq!(toy.acc, 10);
}

#[test]
fn an_index_outside_a_region_is_masked_into_it() {
    let (mut engine, _, mut toy, mut host) = setup(u64::MAX);
    // 256 + 8 + 3: masked to 8, aligned to 8 bytes.
    let unit = toy_unit(&mut engine, 256 + 8 + 3).unwrap();
    engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 1);
    assert_eq!(toy.acc, 5);
}

#[test]
fn an_offset_outside_the_state_is_refused_when_compiling() {
    let (mut engine, ..) = setup(u64::MAX);
    let result = engine.compile::<Front>(1, false, |emit| {
        let entry = emit.entries()[0];
        emit.builder().switch_to_block(entry);
        emit.load_state(types::I64, size_of::<Toy>() - 4);
        emit.exit_at(Stop::Limit, 0);
        Ok(())
    });
    assert!(matches!(result, Err(Error::Ir(_))), "{result:?}");
}

#[test]
fn a_region_that_the_front_end_does_not_have_is_refused_when_compiling() {
    let (mut engine, ..) = setup(u64::MAX);
    let result = engine.compile::<Front>(1, false, |emit| {
        let entry = emit.entries()[0];
        emit.builder().switch_to_block(entry);
        let at = emit.builder().ins().iconst(types::I64, 0);
        emit.load_region(RegionId(1), types::I64, at);
        emit.exit_at(Stop::Limit, 0);
        Ok(())
    });
    assert!(matches!(result, Err(Error::Ir(_))), "{result:?}");
}

#[test]
fn in_lockstep_every_block_leaves_at_its_end() {
    let (mut engine, _, mut toy, mut host) = setup(u64::MAX);
    let unit = engine
        .compile::<Front>(1, true, |emit| {
            let entry = emit.entries()[0];
            emit.builder().switch_to_block(entry);
            emit.end_block(3, 9, Some(entry));
            Ok(())
        })
        .unwrap();
    let exit = engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 100);
    assert_eq!(exit, Exit { stop: Stop::Leave, next: 9, cycles: 3, note: 0 });
}

#[test]
fn a_call_that_the_front_end_does_not_have_is_refused_when_compiling() {
    let (mut engine, ..) = setup(u64::MAX);
    let result = engine.compile::<Front>(1, false, |emit| {
        let entry = emit.entries()[0];
        emit.builder().switch_to_block(entry);
        let zero = emit.builder().ins().iconst(types::I64, 0);
        emit.call(1, zero, zero, None);
        emit.exit_at(Stop::Limit, 0);
        Ok(())
    });
    assert!(matches!(result, Err(Error::Ir(_))), "{result:?}");
}

#[test]
fn cycles_spent_in_the_middle_of_a_block_and_a_note_are_in_the_exit() {
    let (mut engine, _, mut toy, mut host) = setup(u64::MAX);
    let unit = engine
        .compile::<Front>(1, false, |emit| {
            let entry = emit.entries()[0];
            emit.builder().switch_to_block(entry);
            let cycles = emit.builder().ins().iconst(types::I64, 7);
            emit.spend(cycles);
            let note = emit.builder().ins().iconst(types::I32, 42);
            emit.note(note);
            emit.exit_at(Stop::Fallback, 5);
            Ok(())
        })
        .unwrap();
    let exit = engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 100);
    assert_eq!(exit, Exit { stop: Stop::Fallback, next: 5, cycles: 7, note: 42 });
}

#[test]
fn a_block_with_cycles_known_when_it_runs_writes_what_the_front_end_gives_only_where_it_leaves() {
    let (mut engine, _, mut toy, mut host) = setup(u64::MAX);
    // acc += 1 in a variable each round of 4 cycles; acc is written to the state only on the way out
    let unit = engine
        .compile::<Front>(1, false, |emit| {
            let acc = emit.builder().declare_var(types::I64);
            let (entry, body) = (emit.entries()[0], emit.builder().create_block());
            emit.builder().switch_to_block(entry);
            let start = emit.load_state(types::I64, offset_of!(Toy, acc));
            emit.builder().def_var(acc, start);
            emit.builder().ins().jump(body, &[]);
            emit.builder().switch_to_block(body);
            let four = emit.builder().ins().iconst(types::I64, 4);
            let here = emit.builder().ins().iconst(types::I64, 3);
            let mut write = |emit: &mut Emit<'_>| {
                let value = emit.builder().use_var(acc);
                emit.store_state(offset_of!(Toy, acc), value);
            };
            emit.begin_block_by(four, here, &mut write);
            let value = emit.builder().use_var(acc);
            let value = emit.builder().ins().iadd_imm(value, 1);
            emit.builder().def_var(acc, value);
            emit.end_block_by(four, here, Some(body), &mut write);
            Ok(())
        })
        .unwrap();
    let exit = engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 18);
    // Four rounds fit in 18 cycles (16), the fifth does not start
    assert_eq!(exit, Exit { stop: Stop::Limit, next: 3, cycles: 16, note: 0 });
    assert_eq!(toy.acc, 4);
}

#[test]
fn an_entry_of_an_array_in_the_state_is_reached_by_an_index_that_is_clamped_to_its_last() {
    let (mut engine, _, mut toy, mut host) = setup(u64::MAX);
    // The array is acc, time and calls: three u64s. Index 7 reads the last
    let unit = engine
        .compile::<Front>(1, false, |emit| {
            let entry = emit.entries()[0];
            emit.builder().switch_to_block(entry);
            let seven = emit.builder().ins().iconst(types::I64, 7);
            let last = emit.load_state_at(types::I64, offset_of!(Toy, acc), seven, 8, 3);
            let one = emit.builder().ins().iconst(types::I32, 1);
            emit.store_state_at(offset_of!(Toy, acc), one, 8, 3, last);
            emit.exit_at(Stop::Leave, 0);
            Ok(())
        })
        .unwrap();
    toy.calls = 99;
    engine.enter::<Front, Host>(unit, 0, &mut toy, &mut host, 10);
    assert_eq!((toy.acc, toy.time, toy.calls), (0, 99, 99));
    // An array that does not fit in the state is refused
    let result = engine.compile::<Front>(1, false, |emit| {
        let entry = emit.entries()[0];
        emit.builder().switch_to_block(entry);
        let zero = emit.builder().ins().iconst(types::I64, 0);
        emit.load_state_at(types::I64, offset_of!(Toy, acc), zero, 8, 4);
        emit.exit_at(Stop::Leave, 0);
        Ok(())
    });
    assert!(matches!(result, Err(Error::Ir(_))), "{result:?}");
}

#[test]
fn regions_of_words_are_their_bytes_in_the_host_s_order_and_need_a_power_of_two() {
    let mut words = [0x1122_3344u32, 0x5566_7788, 0, 0];
    let region = RawRegion::of_words(&mut words).unwrap();
    assert_eq!(region.bytes(), 16);
    assert!(RawRegion::of_words(&mut [0u32; 3]).is_none());
    assert!(RawRegion::of_doublewords(&mut [0u64; 4]).is_some_and(|region| region.bytes() == 32));
    assert_eq!(RawRegion::none().bytes(), 0);
}
