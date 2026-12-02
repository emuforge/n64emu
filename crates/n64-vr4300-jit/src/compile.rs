//! How a block is made: which instructions it has, and the code for them, with Cranelift.
//!
//! **A block is a sequence of whole steps of the interpreter** (`n64_vr4300::recompile`). Its code keeps the general registers, the time
//! and the count of instructions in the host's registers, and writes them back before it calls the interpreter and when it leaves. All that
//! it does itself is what the interpreter's step does for the same instruction, in the same order:
//!
//! 1. **The interlock** (`begin`): where the instruction before was compiled, what it gives late is known here, and so is whether the
//!    current one needs it. Otherwise (at the start, and after each call), the interpreter's own `block_begin` is called when there is
//!    anything to wait for.
//! 2. **The instruction.** Integer arithmetic, logic, shifts, HI and LO, branches and jumps are compiled. Loads and stores of bytes to
//!    doublewords are compiled for the case that the interpreter takes without a call: kseg0, aligned, the data cache has the line, and its
//!    rest is not still on its way. That includes the wait after a store to the cache (4.6.7). Everything else, and each of these when its
//!    case is not there (and an overflow), is the interpreter's whole step (`block_step`).
//! 3. **The end of the step:** the next instruction becomes the current one, and the one after it comes from the instruction cache. Inside a
//!    block, these words were checked when the block was entered. After a branch or jump, and at the end of a block, the interpreter's own
//!    `block_advance` does it, also as it looks for loops that wait.
//!
//! Between two steps, a block leaves when `now` has reached `limit`, as the interpreter would then look at everything ([`Vr4300::run`]).
//! After a call, it goes on only if the interpreter is at the next instruction, at its start and with nothing that has to be looked at.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block as IrBlock, InstBuilder, MemFlags, Signature, Type, UserFuncName, Value, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use n64_vr4300::recompile::{
    DATA_DIRTY, DATA_VALID, Instruction, KSEG0_BASE, Layout, Needs, general, layout,
};

#[allow(unused_imports)]
use n64_vr4300::Vr4300;

/// How many instructions a block has at most.
pub const LONGEST: usize = 64;

/// What is done with an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Compiled arithmetic, logic or a shift, or HI and LO.
    Alu,
    /// A compiled load: bytes, and whether its sign is extended.
    Load(u8, bool),
    /// A compiled store of so many bytes.
    Store(u8),
    /// A compiled branch or jump.
    Branch,
    /// The interpreter's step.
    Step,
    /// The interpreter's step, and the block ends after it: the instruction can change the instruction cache, the TLB or the mode.
    StepAndEnd,
    /// Not in a block: the block ends before it.
    Stop,
}

/// What an instruction is for a block.
#[must_use]
pub fn classify(word: u32) -> Op {
    let i = Instruction(word);
    match i.opcode() {
        0x00 => match i.function() {
            0x00 | 0x02 | 0x03 | 0x04 | 0x06 | 0x07 | 0x0F => Op::Alu,
            0x08 | 0x09 => Op::Branch,
            0x10..=0x14 | 0x16 | 0x17 => Op::Alu,
            0x20..=0x27 | 0x2A..=0x2F => Op::Alu,
            0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => Op::Alu,
            _ => Op::Step,
        },
        0x01 => match i.rt() {
            0x00..=0x03 | 0x10..=0x13 => Op::Branch,
            _ => Op::Step,
        },
        0x02..=0x07 | 0x14..=0x17 => Op::Branch,
        0x08..=0x0F | 0x18 | 0x19 => Op::Alu,
        // The branches on a coprocessor's condition.
        0x10..=0x12 if i.rs() == 8 => Op::Stop,
        0x10 | 0x2F => Op::StepAndEnd,
        0x20 => Op::Load(1, true),
        0x21 => Op::Load(2, true),
        0x23 => Op::Load(4, true),
        0x24 => Op::Load(1, false),
        0x25 => Op::Load(2, false),
        0x27 => Op::Load(4, false),
        0x37 => Op::Load(8, false),
        0x28 => Op::Store(1),
        0x29 => Op::Store(2),
        0x2B => Op::Store(4),
        0x3F => Op::Store(8),
        _ => Op::Step,
    }
}

/// Whether an instruction branches or jumps, including those on a coprocessor's condition.
#[must_use]
pub fn is_branch(word: u32) -> bool {
    matches!(classify(word), Op::Branch | Op::Stop)
}

/// The plan of a block: its instructions, from words that the processor has or the instruction cache has.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The instructions' words, and the word after them that the last one fetches inside the block, if any.
    pub words: Vec<u32>,
    /// How many instructions the block runs.
    pub length: usize,
    /// Whether it ends with a branch and its delay slot.
    pub branches: bool,
}

/// Which instructions a block at `pc` has, from the words that are known there: the current one, the next one, and those that the cache
/// has after them. Inside a block, the step of instruction `k` fetches word `k + 2` itself, but for a branch, its delay slot, and the last.
#[must_use]
pub fn plan(known: &[u32]) -> Plan {
    let mut length = 0;
    while length < known.len().min(LONGEST) {
        let word = known[length];
        match classify(word) {
            Op::Stop => break,
            Op::Branch => {
                // With its delay slot, which may not branch.
                match known.get(length + 1) {
                    Some(&slot) if !is_branch(slot) => {
                        return Plan {
                            words: known[..length + 2].to_vec(),
                            length: length + 2,
                            branches: true,
                        };
                    }
                    _ => break,
                }
            }
            Op::StepAndEnd => {
                length += 1;
                break;
            }
            _ => length += 1,
        }
    }
    // Instruction `length - 2` fetches word `length` inside the block.
    if length >= 2 && length >= known.len() {
        length = known.len() - 1;
    }
    let words = known[..(length + 1).min(known.len())].to_vec();
    Plan { words, length, branches: false }
}

/// The signature of a block: `fn(*mut Ctx, start: u32) -> u32`. It starts at its instruction `start`, and gives the number of the
/// instruction where it left: so it made that many steps less `start`.
pub fn block_signature(call_conv: CallConv) -> Signature {
    let mut signature = Signature::new(call_conv);
    signature.params.push(AbiParam::new(types::I64));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::I32));
    signature
}

/// Where the interpreter's step is in `Ctx`, after the processor and the bus.
pub const CTX_STEP: i32 = 16;
/// Where the end of a step is in `Ctx`.
pub const CTX_ADVANCE: i32 = 24;
/// Where the interlock is in `Ctx`.
pub const CTX_BEGIN: i32 = 32;

/// What is known on the path that the code takes when nothing unusual happens.
#[derive(Clone, Copy)]
struct Fast {
    block: IrBlock,
    /// What the instruction before gives late (`pipe.needed`), if it was compiled.
    needed: Needs,
    /// Whether the pipeline's addresses and words in memory are those of this boundary.
    pipe_in_memory: bool,
}

/// Makes the code of a block.
pub struct Compiler<'a> {
    b: FunctionBuilder<'a>,
    layout: Layout,
    ctx: Value,
    cpu: Value,
    regs: [Variable; 32],
    now: Variable,
    instructions: Variable,
    waited: Variable,
    limit: Variable,
    /// The registers in host variables, and those of them that memory does not have.
    cached: u32,
    dirty: u32,
    pc: u64,
    words: Vec<u32>,
    wide: bool,
    step_signature: cranelift_codegen::ir::SigRef,
    advance_signature: cranelift_codegen::ir::SigRef,
    begin_signature: cranelift_codegen::ir::SigRef,
}

const I64: Type = types::I64;

fn flags() -> MemFlags {
    MemFlags::trusted()
}

/// Makes a block's function in `context`.
pub fn build(
    context: &mut Context,
    function_context: &mut FunctionBuilderContext,
    call_conv: CallConv,
    pc: u64,
    wide: bool,
    plan: &Plan,
) {
    context.func.signature = block_signature(call_conv);
    context.func.name = UserFuncName::user(0, 0);
    let mut b = FunctionBuilder::new(&mut context.func, function_context);
    let mut step = Signature::new(call_conv);
    step.params.extend([AbiParam::new(I64), AbiParam::new(I64)]);
    step.returns.push(AbiParam::new(types::I32));
    let mut advance = Signature::new(call_conv);
    advance.params.extend([
        AbiParam::new(I64),
        AbiParam::new(I64),
        AbiParam::new(types::I32),
        AbiParam::new(I64),
    ]);
    advance.returns.push(AbiParam::new(types::I32));
    let mut begin = Signature::new(call_conv);
    begin.params.push(AbiParam::new(I64));
    begin.returns.push(AbiParam::new(types::I32));
    let step_signature = b.import_signature(step);
    let advance_signature = b.import_signature(advance);
    let begin_signature = b.import_signature(begin);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let (ctx, start) = (b.block_params(entry)[0], b.block_params(entry)[1]);
    let cpu = b.ins().load(I64, flags(), ctx, 0);
    let regs = [(); 32].map(|()| b.declare_var(I64));
    let [now, instructions, waited, limit] = [(); 4].map(|()| b.declare_var(I64));
    let mut c = Compiler {
        b,
        layout: layout(),
        ctx,
        cpu,
        regs,
        now,
        instructions,
        waited,
        limit,
        cached: 0,
        dirty: 0,
        pc,
        words: plan.words.clone(),
        wide,
        step_signature,
        advance_signature,
        begin_signature,
    };
    // A block can be entered at each of its instructions but a delay slot.
    let entries: Vec<IrBlock> = (0..plan.length).map(|_| c.b.create_block()).collect();
    let nowhere = c.b.create_block();
    let table: Vec<_> = (0..plan.length)
        .map(|k| {
            let to = if plan.branches && k + 1 == plan.length { nowhere } else { entries[k] };
            cranelift_codegen::ir::BlockCall::new(to, [], &mut c.b.func.dfg.value_lists)
        })
        .collect();
    let default = cranelift_codegen::ir::BlockCall::new(nowhere, [], &mut c.b.func.dfg.value_lists);
    let table =
        c.b.func.dfg.jump_tables.push(cranelift_codegen::ir::JumpTableData::new(default, &table));
    c.b.ins().br_table(start, table);
    c.b.switch_to_block(nowhere);
    c.give(0);
    c.compile(plan, &entries);
    c.b.seal_all_blocks();
    c.b.finalize();
}

impl Compiler<'_> {
    fn field(&mut self, offset: usize) -> Value {
        self.b.ins().load(I64, flags(), self.cpu, offset as i32)
    }

    fn set_field(&mut self, offset: usize, value: Value) {
        self.b.ins().store(flags(), value, self.cpu, offset as i32);
    }

    fn set_field_const(&mut self, offset: usize, value: u64) {
        let value = self.b.ins().iconst(I64, value as i64);
        self.set_field(offset, value);
    }

    fn constant(&mut self, value: u64) -> Value {
        self.b.ins().iconst(I64, value as i64)
    }

    /// A general register's value.
    fn get(&mut self, number: usize) -> Value {
        if number == 0 {
            return self.constant(0);
        }
        if self.cached >> number & 1 == 0 {
            let value = self.field(self.layout.general + 8 * number);
            self.b.def_var(self.regs[number], value);
            self.cached |= 1 << number;
        }
        self.b.use_var(self.regs[number])
    }

    /// Writes a general register. The first one stays 0.
    fn set(&mut self, number: usize, value: Value) {
        if number != 0 {
            self.b.def_var(self.regs[number], value);
            self.cached |= 1 << number;
            self.dirty |= 1 << number;
        }
    }

    /// Writes the registers that memory does not have, on the current path.
    fn store_registers(&mut self) {
        for number in 1..32 {
            if self.dirty >> number & 1 != 0 {
                let value = self.b.use_var(self.regs[number]);
                self.set_field(self.layout.general + 8 * number, value);
            }
        }
    }

    /// Reads the registers that are kept in variables again, after a call.
    fn reload_registers(&mut self) {
        for number in 1..32 {
            if self.cached >> number & 1 != 0 {
                let value = self.field(self.layout.general + 8 * number);
                self.b.def_var(self.regs[number], value);
            }
        }
    }

    fn reload_times(&mut self) {
        let now = self.field(self.layout.now);
        self.b.def_var(self.now, now);
        let instructions = self.field(self.layout.instructions);
        self.b.def_var(self.instructions, instructions);
        let waited = self.field(self.layout.waited);
        self.b.def_var(self.waited, waited);
        let limit = self.field(self.layout.limit);
        self.b.def_var(self.limit, limit);
    }

    fn store_times(&mut self) {
        let now = self.b.use_var(self.now);
        self.set_field(self.layout.now, now);
        let instructions = self.b.use_var(self.instructions);
        self.set_field(self.layout.instructions, instructions);
    }

    fn address_of(&self, k: usize) -> u64 {
        self.pc.wrapping_add(4 * k as u64)
    }

    /// Writes the pipeline as it is at the start of instruction `k`, which is not a delay slot.
    fn store_pipe(&mut self, k: usize) {
        let pc = self.address_of(k);
        let (word, next_word) = (self.words[k], self.words.get(k + 1).copied().unwrap_or(0));
        self.set_field_const(self.layout.pc, pc);
        self.set_field_const(self.layout.next, pc.wrapping_add(4));
        let word = self.b.ins().iconst(types::I32, i64::from(word));
        self.b.ins().store(flags(), word, self.cpu, self.layout.word as i32);
        let next_word = self.b.ins().iconst(types::I32, i64::from(next_word));
        self.b.ins().store(flags(), next_word, self.cpu, self.layout.next_word as i32);
        let delayed = self.b.ins().iconst(types::I8, 0);
        self.b.ins().store(flags(), delayed, self.cpu, self.layout.delayed as i32);
    }

    /// Writes everything that the interpreter has to see at instruction `k`, with `needed` for the interlock.
    fn store_all(&mut self, k: usize, fast: Fast) {
        if !fast.pipe_in_memory {
            self.store_pipe(k);
        }
        self.set_field_const(self.layout.needed, fast.needed);
        let waited = self.b.use_var(self.waited);
        self.set_field(self.layout.waited, waited);
        self.store_times();
        self.store_registers();
    }

    fn give(&mut self, steps: usize) {
        let steps = self.b.ins().iconst(types::I32, steps as i64);
        self.b.ins().return_(&[steps]);
    }

    /// Calls the interpreter's step for instruction `k`, and gives whether it is at the next one, so that the block can go on.
    fn call_step(&mut self, expected: u64) -> Value {
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_STEP);
        let expected = self.constant(expected);
        let call = self.b.ins().call_indirect(self.step_signature, function, &[self.ctx, expected]);
        self.b.inst_results(call)[0]
    }

    fn call_advance(&mut self, after: Value, branches: bool, expected: Value) -> Value {
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_ADVANCE);
        let branches = self.b.ins().iconst(types::I32, i64::from(branches));
        let call = self.b.ins().call_indirect(
            self.advance_signature,
            function,
            &[self.ctx, after, branches, expected],
        );
        self.b.inst_results(call)[0]
    }

    /// Leaves with `steps` if `go_on` is 0, and goes on in a new block that is given back.
    fn go_on_or_leave(&mut self, go_on: Value, steps: usize) -> IrBlock {
        let (next, leave) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(go_on, next, &[], leave, &[]);
        self.b.switch_to_block(leave);
        self.give(steps);
        next
    }

    /// The whole block.
    fn compile(&mut self, plan: &Plan, entries: &[IrBlock]) {
        let n = plan.length;
        let mut fast: Option<Fast> = None;
        // Paths on which memory has everything, as after a call of the interpreter.
        let mut pending = Vec::new();
        // The branch's condition and where the program goes after the delay slot.
        let mut branch: Option<(Value, Value, bool)> = None;
        for k in 0..n {
            if !(plan.branches && k + 1 == n) {
                pending.push(entries[k]);
            }
            let word = self.words[k];
            let i = Instruction(word);
            let op = classify(word);
            let last = k + 1 == n;
            let slot = plan.branches && last;
            let merge = self.b.create_block();
            let compiled = !matches!(op, Op::Step | Op::StepAndEnd | Op::Stop);
            // The fast path to the boundary: leave if the limit has come.
            if let Some(f) = fast {
                self.b.switch_to_block(f.block);
                let now = self.b.use_var(self.now);
                let limit = self.b.use_var(self.limit);
                let reached = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, now, limit);
                let (leave, stay) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(reached, leave, &[], stay, &[]);
                self.b.switch_to_block(leave);
                self.store_all(k, f);
                self.give(k);
                self.b.switch_to_block(stay);
                if compiled {
                    // The interlock, which is known here.
                    if f.needed & i.needs(true) != 0 {
                        let now = self.b.use_var(self.now);
                        let now = self.b.ins().iadd_imm(now, 1);
                        self.b.def_var(self.now, now);
                        let limit = self.b.use_var(self.limit);
                        let reached =
                            self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, now, limit);
                        let (leave, stay) = (self.b.create_block(), self.b.create_block());
                        self.b.ins().brif(reached, leave, &[], stay, &[]);
                        self.b.switch_to_block(leave);
                        let zero = self.constant(0);
                        self.b.def_var(self.waited, zero);
                        self.store_all(k, Fast { needed: 0, ..f });
                        self.give(k + 1);
                        self.b.switch_to_block(stay);
                    }
                    let zero = self.constant(0);
                    self.b.def_var(self.waited, zero);
                } else {
                    self.set_field_const(self.layout.needed, f.needed);
                    let waited = self.b.use_var(self.waited);
                    self.set_field(self.layout.waited, waited);
                }
                self.b.ins().jump(merge, &[]);
            }
            for &path in &pending {
                self.b.switch_to_block(path);
                self.reload_registers();
                self.reload_times();
                if compiled {
                    // The interlock as the interpreter does it, if there is anything to wait for.
                    let needed = self.field(self.layout.needed);
                    let waited = self.b.use_var(self.waited);
                    let either = self.b.ins().bor(needed, waited);
                    let (call, done) = (self.b.create_block(), self.b.create_block());
                    self.b.ins().brif(either, call, &[], done, &[]);
                    self.b.switch_to_block(call);
                    let function = self.b.ins().load(I64, flags(), self.ctx, CTX_BEGIN);
                    let call_inst =
                        self.b.ins().call_indirect(self.begin_signature, function, &[self.ctx]);
                    let goes_on = self.b.inst_results(call_inst)[0];
                    let next = self.go_on_or_leave(goes_on, k + 1);
                    self.b.switch_to_block(next);
                    self.reload_times();
                    self.b.ins().jump(done, &[]);
                    self.b.switch_to_block(done);
                    let zero = self.constant(0);
                    self.b.def_var(self.waited, zero);
                }
                self.b.ins().jump(merge, &[]);
            }
            let pipe_in_memory = fast.is_none();
            pending.clear();
            self.b.switch_to_block(merge);
            let here = Fast { block: merge, needed: 0, pipe_in_memory };
            if !compiled {
                // The interpreter's step. `needed` and `waited` are in memory on all paths.
                if !here.pipe_in_memory {
                    self.store_pipe(k);
                }
                self.store_times();
                self.store_registers();
                self.dirty = 0;
                let go_on = self.call_step(self.address_of(k + 1));
                if last || op == Op::StepAndEnd {
                    self.give(k + 1);
                    fast = None;
                    break;
                }
                let next = self.go_on_or_leave(go_on, k + 1);
                pending.push(next);
                fast = None;
                continue;
            }
            // What the instruction does. Paths that call the interpreter's step for it come back here.
            let mut slow = Vec::new();
            if slot {
                let (condition, after, likely) = branch.expect("a delay slot after a branch");
                if likely {
                    let (body, skip) = (self.b.create_block(), self.b.create_block());
                    let tail = self.b.create_block();
                    self.b.ins().brif(condition, body, &[], skip, &[]);
                    let (cached, dirty) = (self.cached, self.dirty);
                    self.b.switch_to_block(skip);
                    self.set_field_const(self.layout.needed, 0);
                    let waited = self.b.use_var(self.waited);
                    self.set_field(self.layout.waited, waited);
                    self.store_registers();
                    self.b.ins().jump(tail, &[]);
                    self.b.switch_to_block(body);
                    let fast_here = Fast { block: body, ..here };
                    let needed = self.instruction(k, i, op, fast_here, &mut slow);
                    self.set_field_const(self.layout.needed, needed);
                    let waited = self.b.use_var(self.waited);
                    self.set_field(self.layout.waited, waited);
                    self.store_registers();
                    self.b.ins().jump(tail, &[]);
                    self.b.switch_to_block(tail);
                    (self.cached, self.dirty) = (cached & self.cached, dirty);
                } else {
                    let needed = self.instruction(k, i, op, here, &mut slow);
                    self.set_field_const(self.layout.needed, needed);
                    let waited = self.b.use_var(self.waited);
                    self.set_field(self.layout.waited, waited);
                    self.store_registers();
                }
                self.store_times();
                let after = self.b.ins().iadd_imm(after, 4);
                let anything = self.constant(0);
                self.call_advance(after, false, anything);
                self.give(n);
                for path in slow {
                    self.b.switch_to_block(path);
                    self.give(n);
                }
                return;
            }
            if op == Op::Branch {
                let (condition, after, likely) = self.branch(k, i);
                let next_word = if likely {
                    let slot_word = self.b.ins().iconst(types::I32, i64::from(self.words[k + 1]));
                    let zero = self.b.ins().iconst(types::I32, 0);
                    Some(self.b.ins().select(condition, slot_word, zero))
                } else {
                    None
                };
                self.store_all(k, here);
                if let Some(next_word) = next_word {
                    self.b.ins().store(flags(), next_word, self.cpu, self.layout.next_word as i32);
                }
                let expected = self.constant(self.address_of(k + 1));
                let go_on = self.call_advance(after, true, expected);
                self.dirty = 0;
                let next = self.go_on_or_leave(go_on, k + 1);
                pending.push(next);
                branch = Some((condition, after, likely));
                fast = None;
                continue;
            }
            let needed = self.instruction(k, i, op, here, &mut slow);
            // The paths that took the interpreter's step.
            let current = self.b.current_block().expect("a block");
            for path in slow {
                self.b.switch_to_block(path);
                if last {
                    self.give(n);
                } else {
                    // `call_step` was made there, and its result is the block's only parameter.
                    let go_on = self.b.block_params(path)[0];
                    let next = self.go_on_or_leave(go_on, k + 1);
                    pending.push(next);
                }
            }
            self.b.switch_to_block(current);
            if last {
                // The end of the block: the interpreter fetches what comes after it.
                self.store_all(k, Fast { needed, ..here });
                let after = self.constant(self.address_of(k + 2));
                let anything = self.constant(0);
                self.call_advance(after, false, anything);
                self.give(n);
                fast = None;
                break;
            }
            // The next instruction becomes the current one, and the one after it is in the block's words.
            let now = self.b.use_var(self.now);
            let now = self.b.ins().iadd_imm(now, 1);
            self.b.def_var(self.now, now);
            let count = self.b.use_var(self.instructions);
            let count = self.b.ins().iadd_imm(count, 1);
            self.b.def_var(self.instructions, count);
            fast = Some(Fast { block: current, needed, pipe_in_memory: false });
        }
        // A block that ends without a branch, after a step that went on.
        if let Some(f) = fast {
            self.b.switch_to_block(f.block);
            self.store_all(n, f);
            self.give(n);
        }
        for path in pending {
            self.b.switch_to_block(path);
            self.give(n);
        }
    }

    /// A slow path: the interpreter's step for instruction `k`, after its interlock. Gives the block, whose parameter is whether to go on.
    fn slow_path(&mut self, k: usize, here: Fast, slow: &mut Vec<IrBlock>) -> IrBlock {
        let path = self.b.create_block();
        let after = self.b.create_block();
        self.b.append_block_param(after, types::I32);
        let current = self.b.current_block().expect("a block");
        self.b.switch_to_block(path);
        self.store_all(k, Fast { needed: 0, ..here });
        let go_on = self.call_step(self.address_of(k + 1));
        self.b.ins().jump(after, &[go_on.into()]);
        slow.push(after);
        self.b.switch_to_block(current);
        path
    }

    /// The instruction's own work on the fast path. Gives what it gives late, for the interlock.
    fn instruction(
        &mut self,
        k: usize,
        i: Instruction,
        op: Op,
        here: Fast,
        slow: &mut Vec<IrBlock>,
    ) -> Needs {
        match op {
            Op::Alu => {
                self.alu(k, i, here, slow);
                0
            }
            Op::Load(bytes, signed) => {
                self.load(k, i, bytes, signed, here, slow);
                general(i.rt())
            }
            Op::Store(bytes) => {
                self.store(k, i, bytes, here, slow);
                0
            }
            _ => unreachable!("not compiled"),
        }
    }

    /// The low 32 bits with their sign extended.
    fn word(&mut self, value: Value) -> Value {
        let low = self.b.ins().ireduce(types::I32, value);
        self.b.ins().sextend(I64, low)
    }

    fn alu(&mut self, k: usize, i: Instruction, here: Fast, slow: &mut Vec<IrBlock>) {
        let (rs, rt, rd) = (i.rs(), i.rt(), i.rd());
        let b = |s: &mut Self| s.get(rs);
        let t = |s: &mut Self| s.get(rt);
        match i.opcode() {
            0x00 => {
                let function = i.function();
                let sa = i64::from(i.sa());
                match function {
                    0x00 | 0x02 | 0x03 => {
                        let value = t(self);
                        let low = self.b.ins().ireduce(types::I32, value);
                        let shifted = match function {
                            0x00 => self.b.ins().ishl_imm(low, sa),
                            0x02 => self.b.ins().ushr_imm(low, sa),
                            _ => self.b.ins().sshr_imm(low, sa),
                        };
                        let result = self.b.ins().sextend(I64, shifted);
                        self.set(rd, result);
                    }
                    0x04 | 0x06 | 0x07 => {
                        let (value, by) = (t(self), b(self));
                        let low = self.b.ins().ireduce(types::I32, value);
                        let by = self.b.ins().ireduce(types::I32, by);
                        let by = self.b.ins().band_imm(by, 31);
                        let shifted = match function {
                            0x04 => self.b.ins().ishl(low, by),
                            0x06 => self.b.ins().ushr(low, by),
                            _ => self.b.ins().sshr(low, by),
                        };
                        let result = self.b.ins().sextend(I64, shifted);
                        self.set(rd, result);
                    }
                    0x0F => {}
                    0x10 => {
                        let hi = self.field(self.layout.hi);
                        self.set(rd, hi);
                    }
                    0x12 => {
                        let lo = self.field(self.layout.lo);
                        self.set(rd, lo);
                    }
                    0x11 => {
                        let value = b(self);
                        self.set_field(self.layout.hi, value);
                    }
                    0x13 => {
                        let value = b(self);
                        self.set_field(self.layout.lo, value);
                    }
                    0x14 | 0x16 | 0x17 => {
                        let (value, by) = (t(self), b(self));
                        let by = self.b.ins().band_imm(by, 63);
                        let result = match function {
                            0x14 => self.b.ins().ishl(value, by),
                            0x16 => self.b.ins().ushr(value, by),
                            _ => self.b.ins().sshr(value, by),
                        };
                        self.set(rd, result);
                    }
                    0x20 | 0x22 | 0x2C | 0x2E => {
                        // ADD, SUB, DADD and DSUB, which raise an exception on an overflow: the interpreter does that.
                        let (x, y) = (b(self), t(self));
                        let wide = function >= 0x2C;
                        let (x, y) = if wide {
                            (x, y)
                        } else {
                            (
                                self.b.ins().ireduce(types::I32, x),
                                self.b.ins().ireduce(types::I32, y),
                            )
                        };
                        let (result, overflow) = if function & 2 == 0 {
                            self.b.ins().sadd_overflow(x, y)
                        } else {
                            self.b.ins().ssub_overflow(x, y)
                        };
                        let result = if wide { result } else { self.b.ins().sextend(I64, result) };
                        let path = self.slow_path(k, here, slow);
                        let fine = self.b.create_block();
                        self.b.ins().brif(overflow, path, &[], fine, &[]);
                        self.b.switch_to_block(fine);
                        self.set(rd, result);
                    }
                    0x21 | 0x23 | 0x2D | 0x2F => {
                        let (x, y) = (b(self), t(self));
                        let result = if function & 2 == 0 {
                            self.b.ins().iadd(x, y)
                        } else {
                            self.b.ins().isub(x, y)
                        };
                        let result = if function < 0x2C { self.word(result) } else { result };
                        self.set(rd, result);
                    }
                    0x24..=0x27 => {
                        let (x, y) = (b(self), t(self));
                        let result = match function {
                            0x24 => self.b.ins().band(x, y),
                            0x25 => self.b.ins().bor(x, y),
                            0x26 => self.b.ins().bxor(x, y),
                            _ => {
                                let or = self.b.ins().bor(x, y);
                                self.b.ins().bnot(or)
                            }
                        };
                        self.set(rd, result);
                    }
                    0x2A | 0x2B => {
                        let (x, y) = (b(self), t(self));
                        let cc = if function == 0x2A {
                            IntCC::SignedLessThan
                        } else {
                            IntCC::UnsignedLessThan
                        };
                        let less = self.b.ins().icmp(cc, x, y);
                        let result = self.b.ins().uextend(I64, less);
                        self.set(rd, result);
                    }
                    0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => {
                        let by = i64::from(i.sa()) | i64::from(function & 4) << 3;
                        let value = t(self);
                        let result = match function & 3 {
                            0 => self.b.ins().ishl_imm(value, by),
                            2 => self.b.ins().ushr_imm(value, by),
                            _ => self.b.ins().sshr_imm(value, by),
                        };
                        self.set(rd, result);
                    }
                    _ => unreachable!("not an ALU function"),
                }
            }
            opcode => {
                let immediate = i.signed();
                match opcode {
                    0x08 | 0x18 => {
                        let x = b(self);
                        let wide = opcode == 0x18;
                        let (x, y) = if wide {
                            (x, self.constant(immediate))
                        } else {
                            let low = self.b.ins().ireduce(types::I32, x);
                            (low, self.b.ins().iconst(types::I32, i64::from(immediate as i32)))
                        };
                        let (result, overflow) = self.b.ins().sadd_overflow(x, y);
                        let result = if wide { result } else { self.b.ins().sextend(I64, result) };
                        let path = self.slow_path(k, here, slow);
                        let fine = self.b.create_block();
                        self.b.ins().brif(overflow, path, &[], fine, &[]);
                        self.b.switch_to_block(fine);
                        self.set(rt, result);
                    }
                    0x09 => {
                        let x = b(self);
                        let sum = self.b.ins().iadd_imm(x, immediate as i64);
                        let result = self.word(sum);
                        self.set(rt, result);
                    }
                    0x19 => {
                        let x = b(self);
                        let sum = self.b.ins().iadd_imm(x, immediate as i64);
                        self.set(rt, sum);
                    }
                    0x0A | 0x0B => {
                        let x = b(self);
                        let cc = if opcode == 0x0A {
                            IntCC::SignedLessThan
                        } else {
                            IntCC::UnsignedLessThan
                        };
                        let less = self.b.ins().icmp_imm(cc, x, immediate as i64);
                        let result = self.b.ins().uextend(I64, less);
                        self.set(rt, result);
                    }
                    0x0C..=0x0E => {
                        let x = b(self);
                        let unsigned = i64::from(i.0 & 0xFFFF);
                        let result = match opcode {
                            0x0C => self.b.ins().band_imm(x, unsigned),
                            0x0D => self.b.ins().bor_imm(x, unsigned),
                            _ => self.b.ins().bxor_imm(x, unsigned),
                        };
                        self.set(rt, result);
                    }
                    0x0F => {
                        let result = self.constant(immediate << 16);
                        self.set(rt, result);
                    }
                    _ => unreachable!("not an ALU opcode"),
                }
            }
        }
    }

    /// The address of a load or a store: with 32-bit addresses, only the low 32 bits count, with their sign.
    fn effective(&mut self, i: Instruction) -> Value {
        let base = self.get(i.rs());
        let sum = self.b.ins().iadd_imm(base, i.signed() as i64);
        if self.wide { sum } else { self.word(sum) }
    }

    /// The checks of the interpreter's quick way for a load or store, as in `Vr4300::hits` and `settle`: kseg0 with the shortcuts on,
    /// aligned, the line is in the data cache, and its rest is not on its way. Then the wait after a store to the cache. Gives the
    /// address and the offset of its bytes in the cache's words.
    fn quick_access(
        &mut self,
        k: usize,
        i: Instruction,
        bytes: u8,
        here: Fast,
        slow: &mut Vec<IrBlock>,
    ) -> (Value, Value) {
        let address = self.effective(i);
        let offset = self.b.ins().iadd_imm(address, KSEG0_BASE.wrapping_neg() as i64);
        let direct = self.field(self.layout.direct);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, offset, direct);
        let misaligned = self.b.ins().band_imm(offset, i64::from(bytes) - 1);
        let aligned = self.b.ins().icmp_imm(IntCC::Equal, misaligned, 0);
        let line = self.b.ins().ushr_imm(address, 4);
        let line = self.b.ins().band_imm(line, 511);
        let tag_at = self.b.ins().ishl_imm(line, 2);
        let tag_at = self.b.ins().iadd(self.cpu, tag_at);
        let tag = self.b.ins().uload32(flags(), tag_at, self.layout.data_tags as i32);
        let tag = self.b.ins().band_imm(tag, i64::from(!DATA_DIRTY));
        let want = self.b.ins().band_imm(offset, 0xFFFF_F000);
        let want = self.b.ins().bor_imm(want, i64::from(DATA_VALID));
        let has = self.b.ins().icmp(IntCC::Equal, tag, want);
        let now = self.b.use_var(self.now);
        let filled_at = self.field(self.layout.filled_at);
        let filled = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, now, filled_at);
        let quick = self.b.ins().band(inside, aligned);
        let quick = self.b.ins().band(quick, has);
        let quick = self.b.ins().band(quick, filled);
        let path = self.slow_path(k, here, slow);
        let fine = self.b.create_block();
        self.b.ins().brif(quick, fine, &[], path, &[]);
        self.b.switch_to_block(fine);
        // The wait after a store to the data cache (4.6.7).
        let after_store = self.field(self.layout.after_store);
        let count = self.b.use_var(self.instructions);
        let busy = self.b.ins().icmp(IntCC::Equal, after_store, count);
        let (wait, go) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(busy, wait, &[], go, &[]);
        self.b.switch_to_block(wait);
        self.set_field_const(self.layout.after_store, 0);
        let now = self.b.use_var(self.now);
        let now = self.b.ins().iadd_imm(now, 1);
        self.b.def_var(self.now, now);
        let waited = self.b.use_var(self.waited);
        let waited = self.b.ins().iadd_imm(waited, 1);
        self.b.def_var(self.waited, waited);
        self.b.ins().jump(go, &[]);
        self.b.switch_to_block(go);
        // The bytes in the cache's words, which have the first byte of a word in their highest bits, on a little-endian host.
        let within = self.b.ins().band_imm(address, 0x1FFF);
        let within = match bytes {
            1 => self.b.ins().bxor_imm(within, 3),
            2 => self.b.ins().bxor_imm(within, 2),
            _ => within,
        };
        let at = self.b.ins().iadd(self.cpu, within);
        (at, tag_at)
    }

    fn load(
        &mut self,
        k: usize,
        i: Instruction,
        bytes: u8,
        signed: bool,
        here: Fast,
        slow: &mut Vec<IrBlock>,
    ) {
        let (at, _) = self.quick_access(k, i, bytes, here, slow);
        let offset = self.layout.data_words as i32;
        let value = match (bytes, signed) {
            (1, true) => self.b.ins().sload8(I64, flags(), at, offset),
            (1, false) => self.b.ins().uload8(I64, flags(), at, offset),
            (2, true) => self.b.ins().sload16(I64, flags(), at, offset),
            (2, false) => self.b.ins().uload16(I64, flags(), at, offset),
            (4, true) => self.b.ins().sload32(flags(), at, offset),
            (4, false) => self.b.ins().uload32(flags(), at, offset),
            _ => {
                let both = self.b.ins().load(I64, flags(), at, offset);
                self.b.ins().rotl_imm(both, 32)
            }
        };
        self.set(i.rt(), value);
    }

    fn store(&mut self, k: usize, i: Instruction, bytes: u8, here: Fast, slow: &mut Vec<IrBlock>) {
        let value = self.get(i.rt());
        let (at, tag_at) = self.quick_access(k, i, bytes, here, slow);
        let offset = self.layout.data_words as i32;
        match bytes {
            1 => {
                self.b.ins().istore8(flags(), value, at, offset);
            }
            2 => {
                self.b.ins().istore16(flags(), value, at, offset);
            }
            4 => {
                self.b.ins().istore32(flags(), value, at, offset);
            }
            _ => {
                let both = self.b.ins().rotl_imm(value, 32);
                self.b.ins().store(flags(), both, at, offset);
            }
        }
        let tags = self.layout.data_tags as i32;
        let tag = self.b.ins().load(types::I32, flags(), tag_at, tags);
        let tag = self.b.ins().bor_imm(tag, i64::from(DATA_DIRTY));
        self.b.ins().store(flags(), tag, tag_at, tags);
        let count = self.b.use_var(self.instructions);
        let next = self.b.ins().iadd_imm(count, 1);
        self.set_field(self.layout.after_store, next);
    }

    /// A branch or jump: its condition, where the program goes after its delay slot, and whether it is likely.
    fn branch(&mut self, k: usize, i: Instruction) -> (Value, Value, bool) {
        let pc = self.address_of(k);
        let slot = pc.wrapping_add(4);
        let back = self.constant(pc.wrapping_add(8));
        let target = self.constant(i.branch(slot));
        let one = self.b.ins().iconst(types::I8, 1);
        let mut likely = false;
        let (condition, after) = match i.opcode() {
            0x00 => {
                let rs = self.get(i.rs());
                let after = if self.wide { rs } else { self.word(rs) };
                if i.function() == 0x09 {
                    self.set(i.rd(), back);
                }
                (one, after)
            }
            0x02 | 0x03 => {
                if i.opcode() == 0x03 {
                    self.set(31, back);
                }
                (one, self.constant(i.jump(slot)))
            }
            0x01 => {
                let rs = self.get(i.rs());
                let rt = i.rt();
                let cc = if rt & 1 == 0 {
                    IntCC::SignedLessThan
                } else {
                    IntCC::SignedGreaterThanOrEqual
                };
                let condition = self.b.ins().icmp_imm(cc, rs, 0);
                likely = rt & 2 != 0;
                if rt & 0x10 != 0 {
                    self.set(31, back);
                }
                (condition, self.b.ins().select(condition, target, back))
            }
            opcode => {
                let (rs, rt) = (self.get(i.rs()), self.get(i.rt()));
                let condition = match opcode & 3 {
                    0 => self.b.ins().icmp(IntCC::Equal, rs, rt),
                    1 => self.b.ins().icmp(IntCC::NotEqual, rs, rt),
                    2 => self.b.ins().icmp_imm(IntCC::SignedLessThanOrEqual, rs, 0),
                    _ => self.b.ins().icmp_imm(IntCC::SignedGreaterThan, rs, 0),
                };
                likely = opcode >= 0x14;
                (condition, self.b.ins().select(condition, target, back))
            }
        };
        (condition, after, likely)
    }
}
