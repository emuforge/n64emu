//! **How a front end describes a unit's function.** [`Emit`] wraps Cranelift's builder: the front end makes arithmetic and control flow
//! with [`Emit::builder`], and reaches memory, Rust and the exit only through the helpers here, which are what keeps compiled code sound.
//!
//! The function starts in a block of its own that reads the frame and goes to the entry's block ([`Emit::entries`]). Each of the front
//! end's blocks of guest code ends with [`Emit::end_block`] (or [`Emit::end_block_to`]): its cycles are taken from the time left, and it
//! either goes on to the next block of the unit directly or leaves.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, Function, InstBuilder, MemFlags, SigRef, Signature, Type, Value, types,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};

use crate::engine::Error;
use crate::frame::{Stop, offset};

/// The number of one of a front end's regions, below [`FrontEnd::REGIONS`](crate::FrontEnd::REGIONS).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegionId(pub u8);

/// The number that a unit returns for an entry that it does not have, which [`Engine::enter`](crate::Engine::enter) reports as a fault.
pub(crate) const NO_ENTRY: i64 = 0xFFFF;

/// A unit's function as it is being made. See the module's docs.
pub struct Emit<'a> {
    b: FunctionBuilder<'a>,
    pointer: Type,
    frame: Value,
    state: Value,
    entries: Vec<Block>,
    call_signature: SigRef,
    state_size: usize,
    regions: usize,
    lockstep: bool,
    error: Option<Error>,
}

impl<'a> Emit<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        function: &'a mut Function,
        context: &'a mut FunctionBuilderContext,
        pointer: Type,
        call_signature: Signature,
        state_size: usize,
        regions: usize,
        entries: u32,
        lockstep: bool,
    ) -> Self {
        let mut b = FunctionBuilder::new(function, context);
        let call_signature = b.import_signature(call_signature);
        let start = b.create_block();
        b.append_block_params_for_function_params(start);
        b.switch_to_block(start);
        let (frame, entry) = (b.block_params(start)[0], b.block_params(start)[1]);
        let state = b.ins().load(pointer, MemFlags::trusted(), frame, offset::STATE);
        let blocks: Vec<Block> = (0..entries).map(|_| b.create_block()).collect();
        let none = b.create_block();
        let mut switch = Switch::new();
        for (at, &block) in blocks.iter().enumerate() {
            switch.set_entry(at as u128, block);
        }
        switch.emit(&mut b, entry, none);
        b.switch_to_block(none);
        let fault = b.ins().iconst(types::I32, NO_ENTRY);
        b.ins().return_(&[fault]);
        Self {
            b,
            pointer,
            frame,
            state,
            entries: blocks,
            call_signature,
            state_size,
            regions,
            lockstep,
            error: None,
        }
    }

    /// The block where each entry starts, by its number. Nothing is in them yet: the front end switches to each and fills it.
    #[must_use]
    pub fn entries(&self) -> &[Block] {
        &self.entries
    }

    /// **Cranelift's builder, for arithmetic and control flow only.** Memory is reached through the helpers here (see the crate's docs).
    pub fn builder(&mut self) -> &mut FunctionBuilder<'a> {
        &mut self.b
    }

    /// The host's pointer type.
    #[must_use]
    pub const fn pointer(&self) -> Type {
        self.pointer
    }

    /// Whether the unit is made for lockstep checks: then **every block leaves** at its end ([`Stop::Leave`]), so that the dispatcher can
    /// compare it with the interpreter, and [`Emit::end_block`] does that by itself.
    #[must_use]
    pub const fn lockstep(&self) -> bool {
        self.lockstep
    }

    /// Notes the first fault of the front end's, which [`Engine::compile`](crate::Engine::compile) returns.
    fn fault(&mut self, why: String) {
        self.error.get_or_insert(Error::Ir(why));
    }

    /// Whether `bytes` at `offset` are inside the state.
    fn in_state(&mut self, offset: usize, bytes: u32) -> Option<i32> {
        let end = offset.checked_add(bytes as usize);
        match (end, i32::try_from(offset)) {
            (Some(end), Ok(at)) if end <= self.state_size => Some(at),
            _ => {
                self.fault(format!(
                    "{bytes} bytes at offset {offset} are outside the state of {} bytes",
                    self.state_size
                ));
                None
            }
        }
    }

    /// Reads a value of type `ty` from the guest state, at a byte offset that `std::mem::offset_of!` gives. An offset outside the state is a
    /// fault that [`Engine::compile`](crate::Engine::compile) returns.
    pub fn load_state(&mut self, ty: Type, offset: usize) -> Value {
        match self.in_state(offset, ty.bytes()) {
            Some(at) => self.b.ins().load(ty, MemFlags::trusted(), self.state, at),
            None => self.zero(ty),
        }
    }

    /// Writes a value to the guest state, as [`Emit::load_state`] reads it.
    pub fn store_state(&mut self, offset: usize, value: Value) {
        let ty = self.b.func.dfg.value_type(value);
        if let Some(at) = self.in_state(offset, ty.bytes()) {
            self.b.ins().store(MemFlags::trusted(), value, self.state, at);
        }
    }

    /// A zero of any type, for after a fault.
    fn zero(&mut self, ty: Type) -> Value {
        if ty.is_int() {
            self.b.ins().iconst(ty, 0)
        } else if ty == types::F32 {
            self.b.ins().f32const(0.0)
        } else if ty == types::F64 {
            self.b.ins().f64const(0.0)
        } else {
            let zero = self.b.ins().iconst(types::I64, 0);
            let lanes = self.b.ins().scalar_to_vector(types::I64X2, zero);
            self.b.ins().bitcast(
                ty,
                MemFlags::new().with_endianness(cranelift_codegen::ir::Endianness::Little),
                lanes,
            )
        }
    }

    /// The address of `bytes` at `index` in a region: masked so that it is inside it, and aligned to `bytes`.
    fn region_address(&mut self, region: RegionId, index: Value, bytes: u32) -> Option<Value> {
        if usize::from(region.0) >= self.regions.min(crate::frame::REGIONS) {
            self.fault(format!(
                "region {} is not one of the front end's {}",
                region.0, self.regions
            ));
            return None;
        }
        let at = offset::REGIONS + i32::from(region.0) * offset::REGION_SIZE;
        let flags = MemFlags::trusted();
        let base = self.b.ins().load(self.pointer, flags, self.frame, at + offset::REGION_BASE);
        let mask = self.b.ins().load(types::I64, flags, self.frame, at + offset::REGION_MASK);
        let index = match self.b.func.dfg.value_type(index) {
            types::I64 => index,
            ty if ty.is_int() && ty.bits() < 64 => self.b.ins().uextend(types::I64, index),
            ty => {
                self.fault(format!("an index of type {ty} into a region"));
                return None;
            }
        };
        let align = !(i64::from(bytes) - 1);
        let mask = self.b.ins().band_imm(mask, align);
        let index = self.b.ins().band(index, mask);
        Some(self.b.ins().iadd(base, index))
    }

    /// Reads a value of type `ty` from a region, at `index` bytes from its start, **masked into it and aligned to the type's size.** The
    /// value is in the host's byte order (little-endian): a front end whose guest is big-endian swaps it (`bswap`) or keeps its memory swapped.
    pub fn load_region(&mut self, region: RegionId, ty: Type, index: Value) -> Value {
        match self.region_address(region, index, ty.bytes()) {
            Some(address) => self.b.ins().load(ty, MemFlags::trusted(), address, 0),
            None => self.zero(ty),
        }
    }

    /// Writes a value to a region, as [`Emit::load_region`] reads it.
    pub fn store_region(&mut self, region: RegionId, index: Value, value: Value) {
        let bytes = self.b.func.dfg.value_type(value).bytes();
        if let Some(address) = self.region_address(region, index, bytes) {
            self.b.ins().store(MemFlags::trusted(), value, address, 0);
        }
    }

    /// The guest cycles left before the limit, as an `i64`, after the blocks that ended so far.
    pub fn left(&mut self) -> Value {
        self.b.ins().load(types::I64, MemFlags::trusted(), self.frame, offset::LEFT)
    }

    /// **Calls into Rust:** the `call`th function of the front end's [`Calls`](crate::Calls), with two `i64` arguments, and its `i64`
    /// result. Registers that the front end keeps in Cranelift variables are its own to write back before, if the call reads them.
    ///
    /// With `may_stop`, the unit **leaves after the call** with [`Stop::Contact`] at that key, if the call asked it to
    /// ([`Call::stop_now`](crate::Call::stop_now)); the key is where the run goes on after the call.
    pub fn call(&mut self, call: u32, a: Value, b: Value, may_stop: Option<u64>) -> Value {
        let flags = MemFlags::trusted();
        let calls = self.b.ins().load(self.pointer, flags, self.frame, offset::CALLS);
        let slot = self.b.ins().iadd_imm(calls, i64::from(call) * i64::from(offset::SLOT_SIZE));
        let trampoline = self.b.ins().load(self.pointer, flags, slot, offset::SLOT_TRAMPOLINE);
        let inst =
            self.b.ins().call_indirect(self.call_signature, trampoline, &[self.frame, slot, a, b]);
        let result = self.b.inst_results(inst)[0];
        if let Some(next) = may_stop {
            let contact = self.b.ins().load(types::I32, flags, self.frame, offset::CONTACT);
            let (stop, go_on) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(contact, stop, &[], go_on, &[]);
            self.b.switch_to_block(stop);
            self.exit_at(Stop::Contact, next);
            self.b.switch_to_block(go_on);
        }
        result
    }

    /// **Leaves the unit** with this stop, going on at `next`.
    pub fn exit(&mut self, stop: Stop, next: Value) {
        self.b.ins().store(MemFlags::trusted(), next, self.frame, offset::NEXT);
        let stop = self.b.ins().iconst(types::I32, i64::from(stop as u32));
        self.b.ins().return_(&[stop]);
    }

    /// The same, at a key known when compiling.
    pub fn exit_at(&mut self, stop: Stop, next: u64) {
        let next = self.b.ins().iconst(types::I64, next.cast_signed());
        self.exit(stop, next);
    }

    /// **The start of a block of guest code that takes `cycles`, at `key`:** when fewer cycles are left, the unit leaves with
    /// [`Stop::Limit`] at `key` before any of it runs, and the dispatcher runs the rest of the time up to the limit with the interpreter
    /// ([`Counts::limit_steps`](crate::Counts::limit_steps)). **So compiled code never passes a limit that the interpreter would have
    /// stopped at,** which [`Emit::end_block`] alone does, as it looks at the time only after a block: a front end whose interpreter stops
    /// between instructions, and whose state there can be seen (an interrupt taken at another instruction), begins each block with this.
    pub fn begin_block(&mut self, cycles: u32, key: u64) {
        let left = self.left();
        let short = self.b.ins().icmp_imm(IntCC::SignedLessThan, left, i64::from(cycles));
        let (stop, go_on) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(short, stop, &[], go_on, &[]);
        self.b.switch_to_block(stop);
        self.exit_at(Stop::Limit, key);
        self.b.switch_to_block(go_on);
    }

    /// **The end of a block of guest code** that took `cycles` (known when compiling), which goes on at `next`. If no time is left, it leaves
    /// with [`Stop::Limit`]; otherwise it jumps to `then`, a block of this unit that starts at `next`, or leaves with [`Stop::Leave`] when
    /// that is `None` or in lockstep. The current block is ended, and the builder is in no block after it.
    pub fn end_block(&mut self, cycles: u32, next: u64, then: Option<Block>) {
        let next_value = self.b.ins().iconst(types::I64, next.cast_signed());
        self.end_block_to(cycles, next_value, then);
    }

    /// The same, at a key known only when it runs (a jump to an address in a register): `then`, if any, has to start at that key.
    pub fn end_block_to(&mut self, cycles: u32, next: Value, then: Option<Block>) {
        let flags = MemFlags::trusted();
        let left = self.left();
        let left = self.b.ins().iadd_imm(left, -i64::from(cycles));
        self.b.ins().store(flags, left, self.frame, offset::LEFT);
        let over = self.b.ins().icmp_imm(IntCC::SignedLessThanOrEqual, left, 0);
        let (limit, go_on) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(over, limit, &[], go_on, &[]);
        self.b.switch_to_block(limit);
        self.exit(Stop::Limit, next);
        self.b.switch_to_block(go_on);
        match then.filter(|_| !self.lockstep) {
            Some(then) => {
                self.b.ins().jump(then, &[]);
            }
            None => self.exit(Stop::Leave, next),
        }
    }

    /// Ends the function: seals its blocks and gives the first fault, if there was one.
    pub(crate) fn finish(mut self) -> Result<(), Error> {
        self.b.seal_all_blocks();
        self.b.finalize();
        self.error.map_or(Ok(()), Err)
    }
}
