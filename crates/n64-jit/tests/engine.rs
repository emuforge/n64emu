//! The engine, the frame and the exit protocol, with a made-up front end: a loop that adds a word of memory to a register in each block.

use std::mem::offset_of;

use n64_jit::ir::{InstBuilder, types};
use n64_jit::{
    Call, Calls, Emit, Engine, Error, Exit, FrontEnd, REGIONS, RawRegion, RegionId, Settings,
    Source, Stop,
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

struct Front {
    calls: Calls<Front>,
}

/// Counts the call, writes the register to the host's memory at 16, and asks to stop once it reached `stop_at`.
fn note(call: &mut Call<'_, Front>, acc: u64, _: u64) -> u64 {
    call.state.calls += 1;
    call.host.memory[16..24].copy_from_slice(&acc.to_le_bytes());
    if acc >= call.host.stop_at {
        call.stop_now();
    }
    acc
}

impl FrontEnd for Front {
    type State = Toy;
    type Host = Host;
    const REGIONS: usize = 1;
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
    fn regions(_: &mut Toy, host: &mut Host) -> [RawRegion; REGIONS] {
        let mut regions = [RawRegion::none(); REGIONS];
        regions[0] = RawRegion::of(&mut host.memory).unwrap();
        regions
    }
    fn source(&mut self, _: &Toy, _: &Host, _: u64) -> Option<Source> {
        None
    }
    fn entries(&mut self, _: &Source, wanted: u64) -> Vec<u64> {
        vec![wanted]
    }
    fn build(&mut self, _: &Source, _: &[u64], _: &mut Emit<'_>) -> Result<(), Error> {
        Ok(())
    }
    fn interpret(&mut self, _: &mut Toy, _: &mut Host) {}
    fn calls(&self) -> &Calls<Self> {
        &self.calls
    }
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
    let front = Front { calls: Calls::new(&[note]) };
    let mut memory = vec![0; 256];
    memory[8..16].copy_from_slice(&5u64.to_le_bytes());
    (engine, front, Toy::default(), Host { memory, stop_at })
}

#[test]
fn a_unit_runs_whole_blocks_until_no_time_is_left() {
    let (mut engine, front, mut toy, mut host) = setup(u64::MAX);
    let unit = toy_unit(&mut engine, 8).unwrap();
    let exit = engine.enter(unit, 0, &mut toy, &mut host, front.calls(), 35);
    assert_eq!(exit, Exit { stop: Stop::Limit, next: 1, cycles: 40 });
    assert_eq!((toy.acc, toy.calls), (20, 4));
    assert_eq!(host.memory[16..24], 20u64.to_le_bytes());
}

#[test]
fn a_call_that_asks_to_stop_ends_the_run_after_it_and_spends_nothing_more() {
    let (mut engine, front, mut toy, mut host) = setup(10);
    let unit = toy_unit(&mut engine, 8).unwrap();
    let exit = engine.enter(unit, 0, &mut toy, &mut host, front.calls(), 1000);
    // The second call sees 10: it stops before its block's end, so only the first block's cycles were spent.
    assert_eq!(exit, Exit { stop: Stop::Contact, next: 7, cycles: 10 });
    assert_eq!(toy.acc, 10);
}

#[test]
fn an_index_outside_a_region_is_masked_into_it() {
    let (mut engine, front, mut toy, mut host) = setup(u64::MAX);
    // 256 + 8 + 3: masked to 8, aligned to 8 bytes.
    let unit = toy_unit(&mut engine, 256 + 8 + 3).unwrap();
    engine.enter(unit, 0, &mut toy, &mut host, front.calls(), 1);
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
    let (mut engine, front, mut toy, mut host) = setup(u64::MAX);
    let unit = engine
        .compile::<Front>(1, true, |emit| {
            let entry = emit.entries()[0];
            emit.builder().switch_to_block(entry);
            emit.end_block(3, 9, Some(entry));
            Ok(())
        })
        .unwrap();
    let exit = engine.enter(unit, 0, &mut toy, &mut host, front.calls(), 100);
    assert_eq!(exit, Exit { stop: Stop::Leave, next: 9, cycles: 3 });
}
