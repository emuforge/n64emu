//! **How a front end describes a unit's function.** [`Emit`] wraps Cranelift's builder: the front end makes arithmetic and control flow
//! with [`Emit::builder`], and reaches memory, Rust and the exit only through the helpers here, which are what keeps compiled code sound.
//!
//! The function starts in a block of its own that reads the frame and goes to the entry's block ([`Emit::entries`]). Each of the front
//! end's blocks of guest code ends with [`Emit::end_block`] (or [`Emit::end_block_to`]): its cycles are taken from the time left, and it
//! either goes on to the next block of the unit directly or leaves.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    Block, BlockArg, Function, InstBuilder, MemFlags, SigRef, Signature, Type, Value, types,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch, Variable};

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
    region_vars: Vec<(Variable, Variable)>,
    /// The regions' sizes and where they are, when neither changes ([`FrontEnd::FIXED`](crate::FrontEnd::FIXED)).
    fixed: Vec<(Value, u32)>,
    /// The one block that all exits go through, once there is one.
    exit: Option<Block>,
    call_signature: SigRef,
    state_size: usize,
    regions: usize,
    /// How many calls the front end has ([`FrontEnd::CALL_COUNT`](crate::FrontEnd::CALL_COUNT)).
    calls: usize,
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
        calls: usize,
        fixed_sizes: Option<&[u32]>,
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
        let region_count = regions.min(crate::frame::REGIONS);
        let mut region_vars = Vec::with_capacity(region_count);
        let mut fixed = Vec::new();
        for r in 0..region_count {
            if let Some(&size) = fixed_sizes.and_then(|sizes| sizes.get(r)) {
                let at = offset::REGIONS + (r as i32) * offset::REGION_SIZE + offset::REGION_BASE;
                let base = b.ins().load(pointer, MemFlags::trusted(), frame, at);
                fixed.push((base, size));
                continue;
            }
            let base_var = b.declare_var(pointer);
            let mask_var = b.declare_var(types::I64);
            let at = offset::REGIONS + (r as i32) * offset::REGION_SIZE;
            let flags = MemFlags::trusted();
            let base = b.ins().load(pointer, flags, frame, at + offset::REGION_BASE);
            let mask = b.ins().load(types::I64, flags, frame, at + offset::REGION_MASK);
            b.def_var(base_var, base);
            b.def_var(mask_var, mask);
            region_vars.push((base_var, mask_var));
        }
        let blocks: Vec<Block> = (0..entries).map(|_| b.create_block()).collect();
        let none = b.create_block();
        b.set_cold_block(none);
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
            region_vars,
            fixed,
            exit: None,
            call_signature,
            state_size,
            regions,
            calls,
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

    /// **Reads entry `index` of an array in the guest state:** the array starts at byte `offset`, has `count` entries `stride` bytes apart,
    /// and the value has type `ty` at the start of each. **An index past the last entry reads the last one** (it is clamped when it runs),
    /// and the whole array has to be inside the state, which is checked when compiling. For tables that the guest's code picks from, such as
    /// the TLB's entries.
    pub fn load_state_at(
        &mut self,
        ty: Type,
        offset: usize,
        index: Value,
        stride: u32,
        count: u32,
    ) -> Value {
        match self.state_entry(offset, index, stride, count, ty.bytes()) {
            Some(address) => self.b.ins().load(ty, MemFlags::trusted(), address, 0),
            None => self.zero(ty),
        }
    }

    /// Writes entry `index` of such an array, as [`Emit::load_state_at`] reads it.
    pub fn store_state_at(
        &mut self,
        offset: usize,
        index: Value,
        stride: u32,
        count: u32,
        value: Value,
    ) {
        let bytes = self.b.func.dfg.value_type(value).bytes();
        if let Some(address) = self.state_entry(offset, index, stride, count, bytes) {
            self.b.ins().store(MemFlags::trusted(), value, address, 0);
        }
    }

    /// The address of `bytes` in entry `index` of an array in the state, with the index clamped to the last entry.
    fn state_entry(
        &mut self,
        offset: usize,
        index: Value,
        stride: u32,
        count: u32,
        bytes: u32,
    ) -> Option<Value> {
        if count == 0 || stride < bytes {
            self.fault(format!("an array of {count} entries of {stride} bytes for {bytes} bytes"));
            return None;
        }
        let last = (count as usize - 1)
            .checked_mul(stride as usize)
            .and_then(|at| at.checked_add(offset))?;
        // The last entry is inside: then all are
        self.in_state(last, bytes)?;
        let index = match self.b.func.dfg.value_type(index) {
            types::I64 => index,
            ty if ty.is_int() && ty.bits() < 64 => self.b.ins().uextend(types::I64, index),
            ty => {
                self.fault(format!("an index of type {ty} into the state"));
                return None;
            }
        };
        let last = self.b.ins().iconst(types::I64, i64::from(count - 1));
        let index = self.b.ins().umin(index, last);
        let index = self.b.ins().imul_imm(index, i64::from(stride));
        let base = self.b.ins().iadd_imm(self.state, i64::try_from(offset).ok()?);
        Some(self.b.ins().iadd(base, index))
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

    /// An index into a region as 64 bits.
    fn region_index(&mut self, index: Value) -> Option<Value> {
        match self.b.func.dfg.value_type(index) {
            types::I64 => Some(index),
            ty if ty.is_int() && ty.bits() < 64 => Some(self.b.ins().uextend(types::I64, index)),
            ty => {
                self.fault(format!("an index of type {ty} into a region"));
                None
            }
        }
    }

    /// Where a region starts, and `index` masked so that it is inside it, at a multiple of `bytes`, a power of two.
    fn region_place(
        &mut self,
        region: RegionId,
        index: Value,
        bytes: u32,
    ) -> Option<(Value, Value)> {
        let index = self.region_index(index)?;
        let align = !(i64::from(bytes) - 1);
        if let Some(&(base, size)) = self.fixed.get(usize::from(region.0)) {
            if !size.is_power_of_two() || size < bytes {
                self.fault(format!("{bytes} bytes of a region of {size}"));
                return None;
            }
            return Some((base, self.b.ins().band_imm(index, i64::from(size - 1) & align)));
        }
        let Some(&(base_var, mask_var)) = self.region_vars.get(usize::from(region.0)) else {
            self.fault(format!(
                "region {} is not one of the front end's {}",
                region.0, self.regions
            ));
            return None;
        };
        let base = self.b.use_var(base_var);
        let mask = self.b.use_var(mask_var);
        let mask = if bytes == 1 { mask } else { self.b.ins().band_imm(mask, align) };
        Some((base, self.b.ins().band(index, mask)))
    }

    /// The address of `bytes` at `index` in a region: masked so that it is inside it, and aligned to `bytes`.
    fn region_address(&mut self, region: RegionId, index: Value, bytes: u32) -> Option<Value> {
        let (base, index) = self.region_place(region, index, bytes)?;
        Some(self.b.ins().iadd(base, index))
    }

    /// **Goes to `inside` when `bytes` bytes from `index` on do not pass the end of a region** of fixed size
    /// ([`FrontEnd::FIXED`](crate::FrontEnd::FIXED)), with the index masked into it, and to `past` when they do. The builder is in no block
    /// after it. It gives the address, for the accesses of the block `inside`.
    fn region_span(
        &mut self,
        region: RegionId,
        index: Value,
        bytes: u32,
        past: Block,
    ) -> Option<Value> {
        let Some(&(base, size)) = self.fixed.get(usize::from(region.0)) else {
            self.fault(format!("region {} has no fixed size", region.0));
            return None;
        };
        if !size.is_power_of_two() || size < bytes {
            self.fault(format!("{bytes} bytes of a region of {size}"));
            return None;
        }
        let index = self.region_index(index)?;
        let index = self.b.ins().band_imm(index, i64::from(size - 1));
        let over =
            self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, index, i64::from(size - bytes));
        let inside = self.b.create_block();
        self.b.ins().brif(over, past, &[], inside, &[]);
        self.b.switch_to_block(inside);
        Some(self.b.ins().iadd(base, index))
    }

    /// **Reads a value of type `ty` from a region of fixed size at any index,** masked into it, which need not be a multiple of the type's
    /// size. Where the value would pass the region's end, the code goes to `past` in its place, a block of the front end's. The builder is
    /// where the value was read.
    pub fn load_region_at_any(
        &mut self,
        region: RegionId,
        ty: Type,
        index: Value,
        past: Block,
    ) -> Value {
        match self.region_span(region, index, ty.bytes(), past) {
            Some(address) => self.b.ins().load(ty, MemFlags::new().with_notrap(), address, 0),
            None => self.zero(ty),
        }
    }

    /// Writes a value to a region of fixed size at any index, as [`Emit::load_region_at_any`] reads it.
    pub fn store_region_at_any(
        &mut self,
        region: RegionId,
        index: Value,
        value: Value,
        past: Block,
    ) {
        let bytes = self.b.func.dfg.value_type(value).bytes();
        if let Some(address) = self.region_span(region, index, bytes, past) {
            self.b.ins().store(MemFlags::new().with_notrap(), value, address, 0);
        }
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

    /// **Calls into Rust:** the `call`th function of the front end's calls on the host of the run ([`OnHost::call`](crate::OnHost::call)), with two `i64` arguments, and its `i64`
    /// result. Registers that the front end keeps in Cranelift variables are its own to write back before, if the call reads them.
    ///
    /// With `may_stop`, the unit **leaves after the call** with [`Stop::Contact`] at that key, if the call asked it to
    /// ([`Call::stop_now`](crate::Call::stop_now)); the key is where the run goes on after the call.
    ///
    /// A number that is not below [`FrontEnd::CALL_COUNT`](crate::FrontEnd::CALL_COUNT) is a fault that [`Engine::compile`](crate::Engine::compile)
    /// returns.
    pub fn call(&mut self, call: u32, a: Value, b: Value, may_stop: Option<u64>) -> Value {
        if call as usize >= self.calls {
            self.fault(format!("call {call} is not one of the front end's {}", self.calls));
            return self.b.ins().iconst(types::I64, 0);
        }
        let flags = MemFlags::trusted();
        let calls = self.b.ins().load(self.pointer, flags, self.frame, offset::CALLS);
        let slot = self.b.ins().iadd_imm(calls, i64::from(call) * i64::from(offset::SLOT_SIZE));
        let trampoline = self.b.ins().load(self.pointer, flags, slot, offset::SLOT_TRAMPOLINE);
        let inst =
            self.b.ins().call_indirect(self.call_signature, trampoline, &[self.frame, slot, a, b]);
        let result = self.b.inst_results(inst)[0];
        // Reload region pointers and masks in case the call moved any backing buffer.
        for (r, &(base_var, mask_var)) in self.region_vars.iter().enumerate() {
            let at = offset::REGIONS + (r as i32) * offset::REGION_SIZE;
            let base = self.b.ins().load(self.pointer, flags, self.frame, at + offset::REGION_BASE);
            let mask = self.b.ins().load(types::I64, flags, self.frame, at + offset::REGION_MASK);
            self.b.def_var(base_var, base);
            self.b.def_var(mask_var, mask);
        }
        if let Some(next) = may_stop {
            let contact = self.b.ins().load(types::I32, flags, self.frame, offset::CONTACT);
            let (stop, go_on) = (self.b.create_block(), self.b.create_block());
            self.b.set_cold_block(stop);
            self.b.ins().brif(contact, stop, &[], go_on, &[]);
            self.b.switch_to_block(stop);
            self.exit_at(Stop::Contact, next);
            self.b.switch_to_block(go_on);
        }
        result
    }

    /// **Leaves the unit** with this stop, going on at `next`. All exits share one block that returns.
    pub fn exit(&mut self, stop: Stop, next: Value) {
        let exit = *self.exit.get_or_insert_with(|| {
            let exit = self.b.create_block();
            self.b.append_block_param(exit, types::I64);
            self.b.append_block_param(exit, types::I32);
            exit
        });
        let stop = self.b.ins().iconst(types::I32, i64::from(stop as u32));
        self.b.ins().jump(exit, &[BlockArg::Value(next), BlockArg::Value(stop)]);
    }

    /// The same, at a key known when compiling.
    pub fn exit_at(&mut self, stop: Stop, next: u64) {
        let next = self.b.ins().iconst(types::I64, next.cast_signed());
        self.exit(stop, next);
    }

    /// **Spends cycles in the middle of a block,** before an exit there, so that [`Exit::cycles`](crate::Exit::cycles) has them: the
    /// time left gets less by `cycles` (an `i64`), which is not checked against the limit here.
    pub fn spend(&mut self, cycles: Value) {
        let left = self.left();
        let left = self.b.ins().isub(left, cycles);
        self.b.ins().store(MemFlags::trusted(), left, self.frame, offset::LEFT);
    }

    /// **Spends the cycles of a block and goes on at `then`,** a block of this unit that looks at the time itself before anything else runs
    /// ([`Emit::begin_block`]): then the end of this one need not, as with no time left the unit leaves there with the same stop and key.
    /// The current block is ended. In lockstep, use [`Emit::end_block`], as the unit has to leave.
    pub fn go_on(&mut self, cycles: u32, then: Block) {
        self.spend_known(cycles);
        self.b.ins().jump(then, &[]);
    }

    /// [`Emit::spend`] with cycles known when compiling.
    pub fn spend_known(&mut self, cycles: u32) {
        if cycles != 0 {
            let left = self.left();
            let left = self.b.ins().iadd_imm(left, -i64::from(cycles));
            self.b.ins().store(MemFlags::trusted(), left, self.frame, offset::LEFT);
        }
    }

    /// **Notes a number for the front end's counters** ([`Exit::note`](crate::Exit::note)), such as why the unit leaves next: an `i32`.
    /// The last one before the exit is the exit's. It is 0 at each entry.
    pub fn note(&mut self, note: Value) {
        self.b.ins().store(MemFlags::trusted(), note, self.frame, offset::NOTE);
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
        self.b.set_cold_block(stop);
        self.b.ins().brif(short, stop, &[], go_on, &[]);
        self.b.switch_to_block(stop);
        self.exit_at(Stop::Limit, key);
        self.b.switch_to_block(go_on);
    }

    /// **The same as [`Emit::begin_block`], with cycles known only when it runs** (an `i64`) and a key that can be too: when fewer are
    /// left, `leaving` emits what the front end writes before it leaves (such as the registers that it keeps in variables), and the unit
    /// leaves with [`Stop::Limit`] at `key`. The builder is in the block where the guest code goes on after it.
    pub fn begin_block_by(
        &mut self,
        cycles: Value,
        key: Value,
        leaving: &mut dyn FnMut(&mut Self),
    ) {
        let left = self.left();
        let short = self.b.ins().icmp(IntCC::SignedLessThan, left, cycles);
        let (stop, go_on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(stop);
        self.b.ins().brif(short, stop, &[], go_on, &[]);
        self.b.switch_to_block(stop);
        leaving(self);
        self.exit(Stop::Limit, key);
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
        let cycles = self.b.ins().iconst(types::I64, i64::from(cycles));
        self.end_block_by(cycles, next, then, &mut |_| {});
    }

    /// **The same, with cycles known only when it runs** (an `i64`), and what the front end writes before the unit leaves: `leaving`
    /// emits it on the ways out (at the limit, and to a key outside the unit), and not on the way to `then`, so that a front end can keep
    /// what it writes at a boundary in variables while it goes on.
    pub fn end_block_by(
        &mut self,
        cycles: Value,
        next: Value,
        then: Option<Block>,
        leaving: &mut dyn FnMut(&mut Self),
    ) {
        let flags = MemFlags::trusted();
        let left = self.left();
        let left = self.b.ins().isub(left, cycles);
        self.b.ins().store(flags, left, self.frame, offset::LEFT);
        let over = self.b.ins().icmp_imm(IntCC::SignedLessThanOrEqual, left, 0);
        let (limit, go_on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(limit);
        self.b.ins().brif(over, limit, &[], go_on, &[]);
        self.b.switch_to_block(limit);
        leaving(self);
        self.exit(Stop::Limit, next);
        self.b.switch_to_block(go_on);
        match then.filter(|_| !self.lockstep) {
            Some(then) => {
                self.b.ins().jump(then, &[]);
            }
            None => {
                leaving(self);
                self.exit(Stop::Leave, next);
            }
        }
    }

    /// Ends the function: seals its blocks and gives the first fault, if there was one.
    pub(crate) fn finish(mut self) -> Result<(), Error> {
        if let Some(exit) = self.exit {
            self.b.switch_to_block(exit);
            let (next, stop) = (self.b.block_params(exit)[0], self.b.block_params(exit)[1]);
            self.b.ins().store(MemFlags::trusted(), next, self.frame, offset::NEXT);
            self.b.ins().return_(&[stop]);
        }
        self.b.seal_all_blocks();
        self.b.finalize();
        self.error.map_or(Ok(()), Err)
    }
}
