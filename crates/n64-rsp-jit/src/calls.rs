//! **What units call in Rust,** through `n64-jit`'s table ([`n64_jit::Calls`]): only the RSP itself, never the console. Each is the
//! interpreter's own function (`n64_rsp::recompile`). During a unit, the state's time is that of its entry: a call that needs the time
//! adds what the unit spent ([`Call::spent`]).

use n64_jit::{Call, CallFn};

use crate::front::Front;
use crate::key;

/// A store to DMEM follows at the address `a`, whose lines a mark has not copied ([`n64_rsp::Rsp::store_follows`]).
pub const STORE: u32 = 0;
/// The interpreter does the instruction `a` at the address `b`: one that calls no bus and is no branch, with the registers as they are in
/// the state.
pub const EXECUTE: u32 = 1;
/// MFC0 from the RSP's own register `a`; gives its value.
pub const READ: u32 = 2;
/// MTC0 of the value `b` to the RSP's own register `a` (0, 1, 5, 6 or 7).
pub const WRITE: u32 = 3;
/// **After a step with a jump or branch back that was taken,** for loops that wait ([`arrive`]): `a` is the key of the delay slot with
/// the pipeline after the step, and `b` has the target in its lowest 12 bits and, from bit 16 on, the cycles of the unit's node up to the
/// end of the step that were not spent yet.
pub const ARRIVE: u32 = 4;

/// The `b` bytes of DMEM (up to 8) from the address `a` on, where they go on at its start: the first one in the lowest bits.
pub const LOAD_ACROSS: u32 = 5;
/// Stores the bytes of `b` to DMEM, the lowest one first, where they go on at its start: `a` is the address, and from bit 32 on how many.
pub const STORE_ACROSS: u32 = 6;

/// How many there are.
pub const COUNT: usize = 7;

/// The table, in the order of the numbers above.
pub fn table() -> [CallFn<Front, ()>; COUNT] {
    [store, execute, read, write, arrive, load_across, store_across]
}

fn store(call: &mut Call<'_, Front, ()>, address: u64, _: u64) -> u64 {
    call.state.store_follows(address as u32);
    0
}

fn execute(call: &mut Call<'_, Front, ()>, word: u64, pc: u64) -> u64 {
    call.state.execute_alone_at(pc as u16, word as u32);
    0
}

fn read(call: &mut Call<'_, Front, ()>, register: u64, _: u64) -> u64 {
    u64::from(call.state.read_own_register(register as u8))
}

fn write(call: &mut Call<'_, Front, ()>, register: u64, value: u64) -> u64 {
    call.state.write_own_register(register as u8, value as u32);
    0
}

fn load_across(call: &mut Call<'_, Front, ()>, address: u64, bytes: u64) -> u64 {
    (0..bytes.min(8)).fold(0, |value, n| {
        value | u64::from(call.state.dmem[((address + n) & 0xfff) as usize]) << (8 * n)
    })
}

fn store_across(call: &mut Call<'_, Front, ()>, place: u64, value: u64) -> u64 {
    for n in 0..(place >> 32).min(8) {
        call.state.dmem[((place + n) & 0xfff) as usize] = (value >> (8 * n)) as u8;
    }
    0
}

/// **What the interpreter does after a step with a jump or branch back that was taken** ([`n64_rsp::Rsp::arrive_compiled`]), which can
/// pass rounds of a loop that waits and move the time on. The unit wrote back all registers and the count of instructions for it first.
///
/// It spends the rounds that were passed; the unit spends the node's cycles at its end. **If no step may start after that** (the limit
/// was reached by passing rounds), it spends the node's cycles up to the end of the step too, and asks the unit to stop now, in the delay
/// slot ([`Call::stop_now`]): the state is then left as the
/// interpreter's is there (the program counter in the delay slot, the target next, the pipeline after the step), and the unit leaves with
/// [`Stop::Contact`](n64_jit::Stop::Contact) at [`key::NONE`].
fn arrive(call: &mut Call<'_, Front, ()>, slot: u64, packed: u64) -> u64 {
    let pending = packed >> 16 & 0xffff;
    let target = (packed & key::PC_MASK) as u16;
    let entry = call.state.clock;
    let spent = call.spent();
    // The limit is the same all through a unit's run: where it was entered, and the cycles that it was given.
    let limit = entry + spent + u64::try_from(call.left()).unwrap_or(0);
    let now = entry + spent + pending;
    let rsp = &mut *call.state;
    key::place(rsp, slot);
    rsp.scalar.next_pc = target;
    rsp.scalar.delay = true;
    rsp.clock = now;
    // A round that read the RDP's registers: the interpreter does the check with the console, after the run, which ends here.
    let deferred = rsp.dpc_read_pending();
    if deferred {
        rsp.defer_arrive();
    } else {
        rsp.arrive_compiled(limit);
    }
    let reached = rsp.clock;
    rsp.clock = entry;
    if reached >= limit || deferred {
        call.spend(reached - entry - spent);
        call.stop_now();
    } else {
        call.spend(reached - now);
        call.state.scalar.delay = false;
    }
    0
}
