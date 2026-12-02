//! How a block is made: which instructions it has, and the code for them, with Cranelift.
//!
//! **A block is a sequence of whole steps of the interpreter** (`n64_vr4300::recompile`), from an address on, through branches that are not
//! taken, up to a jump or a branch that is taken, with its delay slot. Its code keeps the general registers, the time and the count of
//! instructions in the host's registers, and writes them back before it calls the interpreter and when it leaves. All that it does itself is
//! what the interpreter's step does for the same instruction, in the same order:
//!
//! 1. **The interlock** (`begin`): where the instruction before was compiled, what it gives late is known here, and so is whether the
//!    current one needs it. Otherwise (at an entry, and after each call), the interpreter's own `block_begin` is called when there is
//!    anything to wait for.
//! 2. **The instruction.** Integer arithmetic, logic, shifts, HI and LO, branches and jumps are compiled. Loads and stores of bytes to
//!    doublewords are compiled for the case that the interpreter takes without a call: kseg0, aligned, the data cache has the line, and its
//!    rest is not still on its way. That includes the wait after a store to the cache (4.6.7). Everything else, and each of these when its
//!    case is not there (and an overflow), is the interpreter's whole step (`block_step`).
//! 3. **The end of the step:** the next instruction becomes the current one, and the one after it comes from the instruction cache: inside the
//!    block from the words that it was made from, and after a branch or jump from the cache's line, when that is in kseg0 and the cache has it.
//!    Otherwise the interpreter's own `block_advance` fetches it. A branch back that is taken calls the interpreter's search for loops that wait.
//!
//! **A block is entered at any of its instructions but a delay slot,** if the processor's current and next word are the block's. Where its
//! code fetches a word of the block itself, it first compares how often that line of the instruction cache was written with what it was when
//! the line's words were last checked ([`LineCheck`]). If the line was written since, its words are compared again, and if they are not the
//! block's any more or the line is not there, the interpreter fetches. After each call, the block goes on only if the processor's words are
//! still the block's.
//!
//! Between two steps, a block leaves when `now` has reached `limit`, as the interpreter would then look at everything (`Vr4300::run`).
//! After a call, it goes on only if the interpreter is at the next instruction, at its start and with nothing that has to be looked at.
//! **At its end, it finds the next block** in a table that its code reads, and gives it back to be run at once.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block as IrBlock, BlockCall, InstBuilder, JumpTableData, MemFlags, SigRef, Signature,
    Type, UserFuncName, Value, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use n64_vr4300::recompile::{
    DATA_DIRTY, DATA_VALID, Instruction, KSEG0_BASE, KSEG0_SIZE, Layout, Needs, general, layout,
};

/// How many instructions a block has at most.
pub const LONGEST: usize = 96;

/// What a block keeps of one of its lines of the instruction cache: how often it was written when its words were last checked, and the
/// words. `kept` is read by the block's code.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct LineCheck {
    /// `Vr4300::code_writes` of the line when its words were last found to be the block's.
    pub kept: u32,
    /// The line of the instruction cache.
    pub line: u32,
    /// Where the block's words begin in the line, and how many there are.
    pub from: u32,
    /// See `from`.
    pub count: u32,
    /// The address and the physical address of the block's first word in the line.
    pub address: u64,
    /// See `address`.
    pub physical: u32,
    /// The block's words in the line.
    pub words: [u32; 8],
}

/// How many places the table of blocks for chaining has, as a power of 2.
pub const TABLE_BITS: u32 = 14;

/// A place of the table for chaining. `key` is 0 where there is none.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct Chain {
    /// The physical address, with the address mode in bit 32 and bit 33 set.
    pub key: u64,
    /// The block's code.
    pub code: u64,
    /// Where it is entered.
    pub start: u64,
    /// The block's number.
    pub block: u64,
}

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

/// Whether a compiled branch or jump is always taken: jumps, and branches whose condition cannot be false, such as BEQ of a register with itself.
#[must_use]
pub fn is_unconditional(word: u32) -> bool {
    let i = Instruction(word);
    match i.opcode() {
        0x00 | 0x02 | 0x03 => true,
        0x04 | 0x14 => i.rs() == i.rt(),
        0x06 | 0x16 => i.rs() == 0,
        0x01 => i.rs() == 0 && i.rt() & 1 == 1,
        _ => false,
    }
}

/// The plan of a block: its instructions, from words that the processor has or the instruction cache has.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The instructions' words, and the word after them that the last one but one fetches inside the block, if any.
    pub words: Vec<u32>,
    /// How many instructions the block runs.
    pub length: usize,
}

impl Plan {
    /// Whether instruction `k` is a delay slot.
    #[must_use]
    pub fn is_slot(&self, k: usize) -> bool {
        k > 0 && classify(self.words[k - 1]) == Op::Branch
    }

    /// Whether the block goes on after the branch at `k`, when it is not taken.
    #[must_use]
    pub fn goes_on_after(&self, k: usize) -> bool {
        !is_unconditional(self.words[k])
            && k + 2 < self.length
            && classify(self.words[k + 1]) != Op::StepAndEnd
    }
}

/// Which instructions a block at `pc` has, from the words that are known there: the current one, the next one, and those that the cache
/// has after them. Inside a block, the step of instruction `k` fetches word `k + 2` itself, but for a branch, its delay slot, and the last.
#[must_use]
pub fn plan(known: &[u32]) -> Plan {
    let most = known.len().min(LONGEST);
    let mut length = 0;
    let mut ends_with_branch = false;
    while length < most {
        match classify(known[length]) {
            Op::Stop => break,
            Op::Branch => {
                // With its delay slot, which may not branch.
                match known.get(length + 1) {
                    Some(&slot) if !is_branch(slot) && length + 1 < most => {}
                    _ => break,
                }
                // A delay slot after which the block has to end ends it.
                let goes_on = !is_unconditional(known[length])
                    && length + 3 < most
                    && classify(known[length + 1]) != Op::StepAndEnd;
                length += 2;
                if !goes_on {
                    ends_with_branch = true;
                    break;
                }
            }
            Op::StepAndEnd => {
                length += 1;
                break;
            }
            _ => length += 1,
        }
    }
    if !ends_with_branch {
        // The last instruction but one fetches word `length` inside the block.
        if length >= known.len() {
            length = known.len().saturating_sub(1);
        }
        // A branch may not lose its delay slot.
        if length > 0 && classify(known[length - 1]) == Op::Branch {
            length -= 1;
        }
    }
    let words = known[..(length + 1).min(known.len())].to_vec();
    Plan { words, length }
}

/// The signature of a block: `fn(*mut Ctx, start: u32) -> u32`. It starts at its instruction `start`, and gives the number of the
/// instruction where it left: so it made that many steps less `start`. That is `start` itself only when the processor's words were not
/// the block's.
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
/// Where the search for loops that wait is in `Ctx`.
pub const CTX_BACK: i32 = 40;
/// Where the table for chaining is in `Ctx`.
pub const CTX_TABLE: i32 = 48;
/// Where a block puts the next block's code, its start and its number, or 0 for the code.
pub const CTX_NEXT: i32 = 56;
/// Where the check of a line's words is in `Ctx`.
pub const CTX_RECHECK: i32 = 80;

/// Where the pipeline is at a boundary between steps.
#[derive(Clone, Copy)]
enum Pipe {
    /// At instruction `k`, which is not a delay slot.
    At(usize),
    /// At the delay slot `k` of the branch before it.
    Slot(usize),
}

/// What is known on the path that the code takes when nothing unusual happens.
#[derive(Clone, Copy)]
struct Fast {
    block: IrBlock,
    /// What the instruction before gives late (`pipe.needed`), if it was compiled.
    needed: Needs,
    pipe: Pipe,
    /// Whether the pipeline's addresses and words in memory are those of this boundary.
    pipe_in_memory: bool,
    /// The block's line of the instruction cache that was checked last on this path.
    checked: Option<usize>,
}

/// What a branch leaves for its delay slot.
#[derive(Clone, Copy)]
struct SlotInfo {
    /// Whether it is taken.
    condition: Value,
    /// Where the program goes after the delay slot.
    after: Value,
    /// The delay slot's word: 0 if it is that of a likely branch that is not taken.
    word: Value,
    likely: bool,
    /// Whether the block goes on when it is not taken.
    goes_on: bool,
    /// Where it goes when taken, if that is known ahead.
    target: Option<u64>,
}

/// Makes the code of a block.
pub struct Compiler<'a> {
    b: FunctionBuilder<'a>,
    layout: Layout,
    ctx: Value,
    cpu: Value,
    now: Variable,
    instructions: Variable,
    waited: Variable,
    limit: Variable,
    /// The word after a delay slot, which the branch fetched.
    slot_next: Variable,
    /// Steps made in rounds of loops inside the block, which what it gives adds.
    rounds: Variable,
    /// The block that returns what it is given.
    leave: IrBlock,
    /// Empty blocks that are to leave with so many steps, filled at the end, so that no block is left before it is finished.
    leaving: Vec<(IrBlock, usize)>,
    /// The registers in host variables, and those of them that memory does not have.
    cached: u32,
    dirty: u32,
    pc: u64,
    words: Vec<u32>,
    wide: bool,
    slot: Option<SlotInfo>,
    /// The block's `LineCheck`s, the number of the one for each word, and their lines of the cache.
    checks: u64,
    line_of: Vec<usize>,
    lines: Vec<usize>,
    /// Where the block can be entered, by instruction: none for a delay slot.
    entries: Vec<Option<IrBlock>>,
    /// Whether a branch back into the block goes on in it. Then what the block gives is not its number of steps.
    loops: bool,
    step_signature: SigRef,
    advance_signature: SigRef,
    begin_signature: SigRef,
}

const I64: Type = types::I64;
const I32: Type = types::I32;

fn flags() -> MemFlags {
    MemFlags::trusted()
}

/// Makes a block's function in `context`. `checks` points to the block's [`LineCheck`]s, `line_of` has the number of the one for each word,
/// and `lines` their lines of the cache.
pub fn build(
    context: &mut Context,
    function_context: &mut FunctionBuilderContext,
    call_conv: CallConv,
    pc: u64,
    wide: bool,
    plan: &Plan,
    checks: *mut LineCheck,
    line_of: &[usize],
    lines: &[usize],
    loops: bool,
) {
    context.func.signature = block_signature(call_conv);
    context.func.name = UserFuncName::user(0, 0);
    let mut b = FunctionBuilder::new(&mut context.func, function_context);
    let mut step = Signature::new(call_conv);
    step.params.extend([AbiParam::new(I64), AbiParam::new(I64)]);
    step.returns.push(AbiParam::new(I32));
    let mut advance = Signature::new(call_conv);
    advance.params.extend([
        AbiParam::new(I64),
        AbiParam::new(I64),
        AbiParam::new(I32),
        AbiParam::new(I64),
    ]);
    advance.returns.push(AbiParam::new(I32));
    let mut begin = Signature::new(call_conv);
    begin.params.push(AbiParam::new(I64));
    begin.returns.push(AbiParam::new(I32));
    let step_signature = b.import_signature(step);
    let advance_signature = b.import_signature(advance);
    let begin_signature = b.import_signature(begin);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let (ctx, start) = (b.block_params(entry)[0], b.block_params(entry)[1]);
    let cpu = b.ins().load(I64, flags(), ctx, 0);
    let [now, instructions, waited, limit] = [(); 4].map(|()| b.declare_var(I64));
    let slot_next = b.declare_var(I32);
    let rounds = b.declare_var(I32);
    let leave = b.create_block();
    b.append_block_param(leave, I32);
    let zero = b.ins().iconst(I32, 0);
    b.def_var(rounds, zero);
    let mut c = Compiler {
        b,
        layout: layout(),
        ctx,
        cpu,
        now,
        instructions,
        waited,
        limit,
        slot_next,
        rounds,
        leave,
        leaving: Vec::new(),
        cached: 0,
        dirty: 0,
        pc,
        words: plan.words.clone(),
        wide,
        slot: None,
        checks: checks as u64,
        line_of: line_of.to_vec(),
        lines: lines.to_vec(),
        entries: Vec::new(),
        loops,
        step_signature,
        advance_signature,
        begin_signature,
    };
    // A block can be entered at each of its instructions but a delay slot.
    let entries: Vec<IrBlock> = (0..plan.length).map(|_| c.b.create_block()).collect();
    let nowhere = c.b.create_block();
    let table: Vec<_> = (0..plan.length)
        .map(|k| {
            let to = if plan.is_slot(k) { nowhere } else { entries[k] };
            BlockCall::new(to, [], &mut c.b.func.dfg.value_lists)
        })
        .collect();
    let default = BlockCall::new(nowhere, [], &mut c.b.func.dfg.value_lists);
    let table = c.b.func.dfg.jump_tables.push(JumpTableData::new(default, &table));
    c.b.ins().br_table(start, table);
    c.b.switch_to_block(nowhere);
    c.give(0);
    c.entries = (0..plan.length).map(|k| (!plan.is_slot(k)).then_some(entries[k])).collect();
    c.compile(plan, &entries);
    for (path, steps) in std::mem::take(&mut c.leaving) {
        c.b.switch_to_block(path);
        c.give(steps);
    }
    c.b.switch_to_block(leave);
    let steps = c.b.block_params(leave)[0];
    c.b.ins().return_(&[steps]);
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

    /// A general register's value. **The general registers stay in the processor's memory:** keeping them in the host's registers made
    /// each entry, exit and call write back and read them, which was most of the code and of the time to compile it.
    fn get(&mut self, number: usize) -> Value {
        if number == 0 {
            return self.constant(0);
        }
        self.field(self.layout.general + 8 * number)
    }

    /// Writes a general register. The first one stays 0.
    fn set(&mut self, number: usize, value: Value) {
        if number != 0 {
            self.set_field(self.layout.general + 8 * number, value);
        }
    }

    /// Writes the registers that memory does not have, on the current path.
    fn store_registers(&mut self) {
        self.store_some_registers(u32::MAX);
    }

    /// The same for some of them. Memory has them all now, so it does nothing.
    #[allow(clippy::unused_self)]
    const fn store_some_registers(&self, _which: u32) {}

    /// Reads registers into their variables again. Memory has them all now, so it does nothing.
    #[allow(clippy::unused_self)]
    const fn reload_registers(&self, _which: u32) {}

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

    /// Adds 1 to the time and the count of instructions: a step's own cycle.
    fn count_step(&mut self) {
        let now = self.b.use_var(self.now);
        let now = self.b.ins().iadd_imm(now, 1);
        self.b.def_var(self.now, now);
        let count = self.b.use_var(self.instructions);
        let count = self.b.ins().iadd_imm(count, 1);
        self.b.def_var(self.instructions, count);
    }

    fn address_of(&self, k: usize) -> u64 {
        self.pc.wrapping_add(4 * k as u64)
    }

    fn store_word(&mut self, offset: usize, word: Value) {
        self.b.ins().store(flags(), word, self.cpu, offset as i32);
    }

    /// Writes the pipeline of a boundary: the addresses and words of the current and the next instruction, and whether it is a delay slot.
    fn store_pipe_values(
        &mut self,
        pc: Value,
        next: Value,
        word: Value,
        next_word: Value,
        slot: bool,
    ) {
        self.set_field(self.layout.pc, pc);
        self.set_field(self.layout.next, next);
        self.store_word(self.layout.word, word);
        self.store_word(self.layout.next_word, next_word);
        let delayed = self.b.ins().iconst(types::I8, i64::from(slot));
        self.b.ins().store(flags(), delayed, self.cpu, self.layout.delayed as i32);
    }

    fn store_pipe(&mut self, pipe: Pipe) {
        match pipe {
            Pipe::At(k) => {
                let pc = self.address_of(k);
                let (word, next_word) =
                    (self.words[k], self.words.get(k + 1).copied().unwrap_or(0));
                let pc = self.constant(pc);
                let next = self.b.ins().iadd_imm(pc, 4);
                let word = self.b.ins().iconst(I32, i64::from(word));
                let next_word = self.b.ins().iconst(I32, i64::from(next_word));
                self.store_pipe_values(pc, next, word, next_word, false);
            }
            Pipe::Slot(k) => {
                let info = self.slot.expect("a branch before a delay slot");
                let pc = self.constant(self.address_of(k));
                let next_word = self.b.use_var(self.slot_next);
                self.store_pipe_values(pc, info.after, info.word, next_word, true);
            }
        }
    }

    /// Writes everything that the interpreter has to see at a boundary, with `needed` for the interlock.
    fn store_all(&mut self, fast: Fast) {
        if !fast.pipe_in_memory {
            self.store_pipe(fast.pipe);
        }
        self.set_field_const(self.layout.needed, fast.needed);
        let waited = self.b.use_var(self.waited);
        self.set_field(self.layout.waited, waited);
        self.store_times();
        self.store_registers();
    }

    /// Leaves, through the one block that returns, so that the host's epilogue is there once.
    fn give(&mut self, steps: usize) {
        let rounds = self.b.use_var(self.rounds);
        let steps = self.b.ins().iadd_imm(rounds, steps as i64);
        self.b.ins().jump(self.leave, &[steps.into()]);
    }

    /// Calls one of the interpreter's functions that take `ctx` and an expected address, and give whether the block can go on there.
    fn call_expecting(&mut self, at: i32, signature: SigRef, expected: u64) -> Value {
        let function = self.b.ins().load(I64, flags(), self.ctx, at);
        let expected = self.constant(expected);
        let call = self.b.ins().call_indirect(signature, function, &[self.ctx, expected]);
        self.b.inst_results(call)[0]
    }

    /// Calls the interpreter's step for the current instruction.
    fn call_step(&mut self, expected: u64) -> Value {
        self.call_expecting(CTX_STEP, self.step_signature, expected)
    }

    fn call_advance(&mut self, after: Value, branches: bool, expected: u64) -> Value {
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_ADVANCE);
        let branches = self.b.ins().iconst(I32, i64::from(branches));
        let expected = self.constant(expected);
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

    /// The word at an address, if the interpreter's fetch would find it in the instruction cache without a call: in kseg0, a multiple of 4,
    /// and its line there. Gives whether it is, and the word.
    fn quick_fetch(&mut self, address: Value) -> (Value, Value) {
        let offset = self.b.ins().iadd_imm(address, KSEG0_BASE.wrapping_neg() as i64);
        let inside = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, offset, KSEG0_SIZE as i64);
        let low = self.b.ins().band_imm(address, 3);
        let aligned = self.b.ins().icmp_imm(IntCC::Equal, low, 0);
        let line = self.b.ins().ushr_imm(address, 5);
        let line = self.b.ins().band_imm(line, 511);
        let tag_at = self.b.ins().ishl_imm(line, 2);
        let tag_at = self.b.ins().iadd(self.cpu, tag_at);
        let tag = self.b.ins().uload32(flags(), tag_at, self.layout.code_tags as i32);
        let want = self.b.ins().band_imm(offset, 0xFFFF_F000);
        let want = self.b.ins().bor_imm(want, i64::from(DATA_VALID));
        let has = self.b.ins().icmp(IntCC::Equal, tag, want);
        let word_at = self.b.ins().band_imm(address, 0x3FFC);
        let word_at = self.b.ins().iadd(self.cpu, word_at);
        let word = self.b.ins().load(I32, flags(), word_at, self.layout.code_words as i32);
        let quick = self.b.ins().band(inside, aligned);
        let quick = self.b.ins().band(quick, has);
        (quick, word)
    }

    /// The dynamic interlock at an entry or after a call, as the interpreter does it, if there is anything to wait for.
    fn begin_from_memory(&mut self, k: usize, merge: IrBlock) {
        let needed = self.field(self.layout.needed);
        let waited = self.b.use_var(self.waited);
        let either = self.b.ins().bor(needed, waited);
        let (call, done) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(either, call, &[], done, &[]);
        self.b.switch_to_block(call);
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_BEGIN);
        let call_inst = self.b.ins().call_indirect(self.begin_signature, function, &[self.ctx]);
        let goes_on = self.b.inst_results(call_inst)[0];
        // The registers that only the variables have are written back before it leaves.
        let (next, leave) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(goes_on, next, &[], leave, &[]);
        self.b.switch_to_block(leave);
        self.store_registers();
        self.give(k + 1);
        self.b.switch_to_block(next);
        self.reload_times();
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        let zero = self.constant(0);
        self.b.def_var(self.waited, zero);
        self.b.ins().jump(merge, &[]);
    }

    /// The whole block.
    #[allow(clippy::too_many_lines)]
    fn compile(&mut self, plan: &Plan, entries: &[IrBlock]) {
        let n = plan.length;
        let mut fast: Option<Fast> = None;
        // Paths on which memory has the pipeline, the interlock and the times, as at an entry or after a call of the interpreter, with the
        // registers whose variables they have.
        let mut pending: Vec<(IrBlock, u32)> = Vec::new();
        for k in 0..n {
            let is_slot = plan.is_slot(k);
            if !is_slot {
                pending.push((entries[k], 0));
            }
            let word = self.words[k];
            let i = Instruction(word);
            let op = classify(word);
            let last = k + 1 == n;
            let merge = self.b.create_block();
            let compiled = !matches!(op, Op::Step | Op::StepAndEnd | Op::Stop);
            // The fast path to the boundary: leave if the limit has come.
            if let Some(f) = fast {
                // It is usually the current block already.
                if self.b.current_block() != Some(f.block) {
                    self.b.switch_to_block(f.block);
                }
                let now = self.b.use_var(self.now);
                let limit = self.b.use_var(self.limit);
                let reached = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, now, limit);
                let (leave, stay) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(reached, leave, &[], stay, &[]);
                self.b.switch_to_block(leave);
                self.store_all(f);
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
                        self.store_all(Fast { needed: 0, ..f });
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
            let had_pending = !pending.is_empty();
            // All paths on which memory has everything meet first, so that what follows is there once.
            let joined = if pending.len() > 1 {
                let join = self.b.create_block();
                for &(path, _) in &pending {
                    self.b.switch_to_block(path);
                    self.b.ins().jump(join, &[]);
                }
                vec![(join, 0)]
            } else {
                pending.clone()
            };
            for &(path, defined) in &joined {
                self.b.switch_to_block(path);
                if !is_slot {
                    // The processor's words have to be the block's.
                    let word = self.b.ins().load(I32, flags(), self.cpu, self.layout.word as i32);
                    let mut differs = self.b.ins().bxor_imm(word, i64::from(self.words[k] as i32));
                    if let Some(&next) = self.words.get(k + 1) {
                        let next_word =
                            self.b.ins().load(I32, flags(), self.cpu, self.layout.next_word as i32);
                        let other = self.b.ins().bxor_imm(next_word, i64::from(next as i32));
                        differs = self.b.ins().bor(differs, other);
                    }
                    let (leave, stay) = (self.b.create_block(), self.b.create_block());
                    self.b.ins().brif(differs, leave, &[], stay, &[]);
                    self.b.switch_to_block(leave);
                    self.store_some_registers(defined);
                    self.give(k);
                    self.b.switch_to_block(stay);
                }
                self.reload_registers(self.cached & !defined);
                self.reload_times();
                if is_slot {
                    let next_word =
                        self.b.ins().load(I32, flags(), self.cpu, self.layout.next_word as i32);
                    self.b.def_var(self.slot_next, next_word);
                }
                if compiled {
                    self.begin_from_memory(k, merge);
                } else {
                    self.b.ins().jump(merge, &[]);
                }
            }
            pending.clear();
            self.b.switch_to_block(merge);
            let pipe = if is_slot { Pipe::Slot(k) } else { Pipe::At(k) };
            let checked = if had_pending { None } else { fast.and_then(|f| f.checked) };
            let here =
                Fast { block: merge, needed: 0, pipe, pipe_in_memory: fast.is_none(), checked };
            fast = None;
            let goes_on_after_slot = is_slot && self.slot.is_some_and(|info| info.goes_on);
            if !compiled {
                // The interpreter's step. `needed` and `waited` are in memory on all paths.
                if !here.pipe_in_memory {
                    self.store_pipe(pipe);
                }
                self.store_times();
                if last || op == Op::StepAndEnd || is_slot && !goes_on_after_slot {
                    self.store_registers();
                    self.call_step(self.address_of(k + 1));
                    self.give(k + 1);
                    break;
                }
                let next = self.step_keeping(i, k);
                pending.push(next);
                if is_slot {
                    self.slot = None;
                }
                continue;
            }
            let mut slow = Vec::new();
            if op == Op::Branch {
                fast = Some(self.branch_step(k, i, here, plan.goes_on_after(k), &mut pending));
                continue;
            }
            if is_slot {
                let info = self.slot.expect("a branch before a delay slot");
                if info.likely {
                    let (body, skip) = (self.b.create_block(), self.b.create_block());
                    self.b.ins().brif(info.condition, body, &[], skip, &[]);
                    let (cached, dirty) = (self.cached, self.dirty);
                    self.b.switch_to_block(body);
                    let needed = self.instruction(k, i, op, here, &mut slow);
                    self.end_path(k, info, Fast { needed, ..here });
                    (self.cached, self.dirty) = (cached, dirty);
                    self.b.switch_to_block(skip);
                    if info.goes_on {
                        let block = self.slot_goes_on(k, here, skip, 0, &mut pending);
                        self.count_step();
                        fast = Some(Fast {
                            block,
                            needed: 0,
                            pipe: Pipe::At(k + 1),
                            pipe_in_memory: false,
                            checked: Some(self.line_of[k + 2]),
                        });
                    } else {
                        self.end_path(k, info, here);
                    }
                } else {
                    let needed = self.instruction(k, i, op, here, &mut slow);
                    if info.goes_on {
                        let (taken, not) = (self.b.create_block(), self.b.create_block());
                        self.b.ins().brif(info.condition, taken, &[], not, &[]);
                        let (cached, dirty) = (self.cached, self.dirty);
                        self.b.switch_to_block(taken);
                        self.end_path(k, info, Fast { needed, ..here });
                        (self.cached, self.dirty) = (cached, dirty);
                        self.b.switch_to_block(not);
                        let block = self.slot_goes_on(k, here, not, needed, &mut pending);
                        self.count_step();
                        fast = Some(Fast {
                            block,
                            needed,
                            pipe: Pipe::At(k + 1),
                            pipe_in_memory: false,
                            checked: Some(self.line_of[k + 2]),
                        });
                    } else {
                        self.end_path(k, info, Fast { needed, ..here });
                    }
                }
                for (path, defined) in slow {
                    if info.goes_on {
                        pending.push((path, defined));
                    } else {
                        self.store_some_registers(defined);
                        self.leaving.push((path, k + 1));
                    }
                }
                self.slot = None;
                if fast.is_none() && pending.is_empty() {
                    break;
                }
                continue;
            }
            let needed = self.instruction(k, i, op, here, &mut slow);
            // The paths that took the interpreter's step.
            let current = self.b.current_block().expect("a block");
            for (path, defined) in slow {
                if last {
                    // Only the registers that this path has: the others are not dirty on it.
                    self.store_some_registers(defined);
                    self.leaving.push((path, n));
                } else {
                    pending.push((path, defined));
                }
            }
            if last {
                // The end of the block: the interpreter fetches what comes after it.
                self.store_all(Fast { needed, ..here });
                let after = self.constant(self.address_of(k + 2));
                self.call_advance(after, false, 0);
                self.give(n);
                break;
            }
            // The next instruction becomes the current one, and the one after it is in the block's words, if its line is still the same.
            let line = self.line_of[k + 2];
            let block = if here.checked == Some(line) {
                current
            } else {
                let ok = self.check_line(line);
                let (fine, miss) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(ok, fine, &[], miss, &[]);
                self.b.switch_to_block(miss);
                self.store_all(Fast { needed, ..here });
                let after = self.constant(self.address_of(k + 2));
                let go_on = self.call_advance(after, false, self.address_of(k + 1));
                let next = self.go_on_or_leave(go_on, k + 1);
                pending.push((next, self.cached));
                self.b.switch_to_block(fine);
                fine
            };
            self.count_step();
            fast = Some(Fast {
                block,
                needed,
                pipe: Pipe::At(k + 1),
                pipe_in_memory: false,
                checked: Some(line),
            });
        }
        // Nothing is left: a block always ends with a step that leaves.
        if let Some(f) = fast {
            if self.b.current_block() != Some(f.block) {
                self.b.switch_to_block(f.block);
            }
            self.store_all(f);
            self.give(n);
        }
        for (path, _) in pending {
            self.b.switch_to_block(path);
            self.give(n);
        }
    }

    /// A branch or jump at `k`, and the end of its step: the delay slot becomes the current instruction, and where the program goes after it
    /// is fetched. Gives the fast path to the delay slot.
    fn branch_step(
        &mut self,
        k: usize,
        i: Instruction,
        here: Fast,
        goes_on: bool,
        pending: &mut Vec<(IrBlock, u32)>,
    ) -> Fast {
        let (condition, after, likely) = self.branch(k, i);
        let slot_word = self.b.ins().iconst(I32, i64::from(self.words[k + 1]));
        let word = if likely {
            let zero = self.b.ins().iconst(I32, 0);
            self.b.ins().select(condition, slot_word, zero)
        } else {
            slot_word
        };
        let joined = self.b.create_block();
        let miss = self.b.create_block();
        if goes_on {
            let (fetch, not) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(condition, fetch, &[], not, &[]);
            self.b.switch_to_block(not);
            let ok = self.check_line(self.line_of[k + 2]);
            let fine = self.b.create_block();
            self.b.ins().brif(ok, fine, &[], miss, &[]);
            self.b.switch_to_block(fine);
            let next_word = self.b.ins().iconst(I32, i64::from(self.words[k + 2]));
            self.b.def_var(self.slot_next, next_word);
            self.b.ins().jump(joined, &[]);
            self.b.switch_to_block(fetch);
        }
        let (quick, fetched) = self.quick_fetch(after);
        let hit = self.b.create_block();
        self.b.ins().brif(quick, hit, &[], miss, &[]);
        self.b.switch_to_block(hit);
        self.b.def_var(self.slot_next, fetched);
        self.b.ins().jump(joined, &[]);
        // A miss, or an address that the interpreter has to fetch: its whole end of the step.
        self.b.switch_to_block(miss);
        self.store_all(here);
        if likely {
            self.store_word(self.layout.next_word, word);
        }
        let go_on = self.call_advance(after, true, self.address_of(k + 1));
        let next = self.go_on_or_leave(go_on, k + 1);
        pending.push((next, self.cached));
        self.b.switch_to_block(joined);
        self.count_step();
        let slot = self.address_of(k + 1);
        let target = match i.opcode() {
            0 => None,
            2 | 3 => Some(i.jump(slot)),
            _ => Some(i.branch(slot)),
        };
        self.slot = Some(SlotInfo { condition, after, word, likely, goes_on, target });
        let at_slot = Fast {
            block: joined,
            needed: 0,
            pipe: Pipe::Slot(k + 1),
            pipe_in_memory: false,
            checked: None,
        };
        // A branch back that is taken is looked at for a loop that waits.
        let slot = self.address_of(k + 1);
        let target = if matches!(i.opcode(), 2 | 3) { i.jump(slot) } else { i.branch(slot) };
        let direct = i.opcode() != 0;
        if direct && target > self.address_of(k) {
            return at_slot;
        }
        let pc = self.address_of(k) as i64;
        let back = self.b.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, after, pc);
        let (look, call, stay) =
            (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.ins().brif(back, look, &[], stay, &[]);
        // What `branched_back` does first, here: while it skips branches, it only counts them.
        self.b.switch_to_block(look);
        let skip = self.b.ins().load(I32, flags(), self.cpu, self.layout.watch_skip as i32);
        let (skips, _) = (self.b.create_block(), ());
        self.b.ins().brif(skip, skips, &[], call, &[]);
        self.b.switch_to_block(skips);
        let less = self.b.ins().iadd_imm(skip, -1);
        self.b.ins().store(flags(), less, self.cpu, self.layout.watch_skip as i32);
        let count = self.field(self.layout.branches_back);
        let count = self.b.ins().iadd_imm(count, 1);
        self.set_field(self.layout.branches_back, count);
        self.b.ins().jump(stay, &[]);
        self.b.switch_to_block(call);
        let (cached, dirty) = (self.cached, self.dirty);
        self.store_all(at_slot);
        let go_on = self.call_expecting(CTX_BACK, self.step_signature, self.address_of(k + 1));
        let next = self.go_on_or_leave(go_on, k + 1);
        pending.push((next, self.cached));
        (self.cached, self.dirty) = (cached, dirty);
        Fast { block: stay, ..at_slot }
    }

    /// The end of a delay slot's step when the branch is taken: the program goes on at `after`, whose word was fetched, and the word after
    /// it is fetched. Then the block leaves, and gives the next block if the table for chaining has one.
    fn end_path(&mut self, k: usize, info: SlotInfo, at_slot: Fast) {
        let after4 = self.b.ins().iadd_imm(info.after, 4);
        let (quick, fetched) = self.quick_fetch(after4);
        let (hit, miss) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(quick, hit, &[], miss, &[]);
        let (cached, dirty) = (self.cached, self.dirty);
        self.b.switch_to_block(miss);
        self.store_all(at_slot);
        self.call_advance(after4, false, 0);
        self.give(k + 1);
        (self.cached, self.dirty) = (cached, dirty);
        self.b.switch_to_block(hit);
        self.count_step();
        let word = self.b.use_var(self.slot_next);
        self.store_pipe_values(info.after, after4, word, fetched, false);
        self.store_all(Fast { pipe_in_memory: true, ..at_slot });
        // The next block, if the limit has not come.
        let now = self.b.use_var(self.now);
        let limit = self.b.use_var(self.limit);
        let early = self.b.ins().icmp(IntCC::UnsignedLessThan, now, limit);
        let (look, done) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(early, look, &[], done, &[]);
        self.b.switch_to_block(look);
        // A loop back into this block goes on in it.
        let inside = info.target.and_then(|target| {
            let at = target.wrapping_sub(self.pc) / 4;
            let entry = (target.wrapping_sub(self.pc) % 4 == 0)
                .then(|| self.entries.get(at as usize).copied().flatten());
            entry.flatten().map(|entry| (target, entry))
        });
        if let Some((target, entry)) = inside.filter(|_| self.loops) {
            let same = self.b.ins().icmp_imm(IntCC::Equal, info.after, target as i64);
            let (again, elsewhere) = (self.b.create_block(), self.b.create_block());
            self.b.ins().brif(same, again, &[], elsewhere, &[]);
            self.b.switch_to_block(again);
            let at = (target.wrapping_sub(self.pc) / 4) as i64;
            let rounds = self.b.use_var(self.rounds);
            let rounds = self.b.ins().iadd_imm(rounds, k as i64 + 1 - at);
            self.b.def_var(self.rounds, rounds);
            self.b.ins().jump(entry, &[]);
            self.b.switch_to_block(elsewhere);
        }
        let offset = self.b.ins().iadd_imm(info.after, KSEG0_BASE.wrapping_neg() as i64);
        let physical = self.b.ins().band_imm(offset, 0xFFFF_FFFF);
        let key = self.b.ins().bor_imm(physical, (i64::from(self.wide) << 32) | 1 << 33);
        let place = self.b.ins().ushr_imm(physical, 2);
        let place = self.b.ins().band_imm(place, (1 << TABLE_BITS) - 1);
        let place = self.b.ins().ishl_imm(place, 5);
        let table = self.b.ins().load(I64, flags(), self.ctx, CTX_TABLE);
        let entry = self.b.ins().iadd(table, place);
        let found = self.b.ins().load(I64, flags(), entry, 0);
        let same = self.b.ins().icmp(IntCC::Equal, found, key);
        let (chain, _) = (self.b.create_block(), ());
        self.b.ins().brif(same, chain, &[], done, &[]);
        self.b.switch_to_block(chain);
        for at in 1..4 {
            let value = self.b.ins().load(I64, flags(), entry, 8 * at);
            self.b.ins().store(flags(), value, self.ctx, CTX_NEXT + 8 * (at - 1));
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.give(k + 1);
    }

    /// Whether a line of the block is still what it was: how often it was written is what its check kept, or its words are compared
    /// again, and are the same. Gives an `i32` that is 0 if not.
    fn check_line(&mut self, check: usize) -> Value {
        let record = self.constant(self.checks + (check * std::mem::size_of::<LineCheck>()) as u64);
        let kept = self.b.ins().load(I32, flags(), record, 0);
        let line = self.lines[check];
        let writes =
            self.b.ins().load(I32, flags(), self.cpu, (self.layout.code_writes + 4 * line) as i32);
        let same = self.b.ins().icmp(IntCC::Equal, kept, writes);
        let done = self.b.create_block();
        self.b.append_block_param(done, I32);
        let call = self.b.create_block();
        let one = self.b.ins().iconst(I32, 1);
        self.b.ins().brif(same, done, &[one.into()], call, &[]);
        self.b.switch_to_block(call);
        let function = self.b.ins().load(I64, flags(), self.ctx, CTX_RECHECK);
        let call_inst =
            self.b.ins().call_indirect(self.step_signature, function, &[self.ctx, record]);
        let result = self.b.inst_results(call_inst)[0];
        self.b.ins().jump(done, &[result.into()]);
        self.b.switch_to_block(done);
        self.b.block_params(done)[0]
    }

    /// A delay slot whose branch was not taken, at `k`, and the block goes on: the word after the next one is the block's, if its line is
    /// still the same, or the interpreter fetches it. Gives the block where the fast path goes on.
    fn slot_goes_on(
        &mut self,
        k: usize,
        at_slot: Fast,
        from: IrBlock,
        needed: Needs,
        pending: &mut Vec<(IrBlock, u32)>,
    ) -> IrBlock {
        self.b.switch_to_block(from);
        let ok = self.check_line(self.line_of[k + 2]);
        let (fine, miss) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(ok, fine, &[], miss, &[]);
        self.b.switch_to_block(miss);
        self.store_all(Fast { needed, ..at_slot });
        let after = self.constant(self.address_of(k + 2));
        let go_on = self.call_advance(after, false, self.address_of(k + 1));
        let next = self.go_on_or_leave(go_on, k + 1);
        pending.push((next, self.cached));
        self.b.switch_to_block(fine);
        fine
    }

    /// The interpreter's step for instruction `k`, from the current path, where memory has the pipeline, the interlock and the times. Only the
    /// registers that the instruction can use are written back first, and read again after it. If the block cannot go on, the others are
    /// written back, and it leaves. Gives the path where it goes on, with the registers whose variables it has.
    fn step_keeping(&mut self, i: Instruction, k: usize) -> (IrBlock, u32) {
        let touched = (1u32 << i.rs() | 1 << i.rt() | 1 << i.rd()) & !1;
        self.store_some_registers(touched);
        let go_on = self.call_step(self.address_of(k + 1));
        let (next, leave) = (self.b.create_block(), self.b.create_block());
        self.b.ins().brif(go_on, next, &[], leave, &[]);
        self.b.switch_to_block(leave);
        self.store_some_registers(!touched);
        self.give(k + 1);
        // `next` stays empty until the path that goes on is made there.
        (next, self.cached)
    }

    /// A slow path in `path`, which the current block has just branched to: the interpreter's step for instruction `k`, after its
    /// interlock. Keeps where it goes on in `slow`. The current block is another one after it.
    fn slow_path(&mut self, path: IrBlock, k: usize, here: Fast, slow: &mut Vec<(IrBlock, u32)>) {
        self.b.switch_to_block(path);
        let at = Fast { needed: 0, ..here };
        if !at.pipe_in_memory {
            self.store_pipe(at.pipe);
        }
        self.set_field_const(self.layout.needed, 0);
        let waited = self.b.use_var(self.waited);
        self.set_field(self.layout.waited, waited);
        self.store_times();
        let i = Instruction(self.words[k]);
        let next = self.step_keeping(i, k);
        slow.push(next);
    }

    /// The instruction's own work on the fast path. Gives what it gives late, for the interlock.
    fn instruction(
        &mut self,
        k: usize,
        i: Instruction,
        op: Op,
        here: Fast,
        slow: &mut Vec<(IrBlock, u32)>,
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

    fn alu(&mut self, k: usize, i: Instruction, here: Fast, slow: &mut Vec<(IrBlock, u32)>) {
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
                        let path = self.b.create_block();
                        let fine = self.b.create_block();
                        self.b.ins().brif(overflow, path, &[], fine, &[]);
                        self.slow_path(path, k, here, slow);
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
                        let path = self.b.create_block();
                        let fine = self.b.create_block();
                        self.b.ins().brif(overflow, path, &[], fine, &[]);
                        self.slow_path(path, k, here, slow);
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
        slow: &mut Vec<(IrBlock, u32)>,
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
        let path = self.b.create_block();
        let fine = self.b.create_block();
        self.b.ins().brif(quick, fine, &[], path, &[]);
        self.slow_path(path, k, here, slow);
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
        slow: &mut Vec<(IrBlock, u32)>,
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

    fn store(
        &mut self,
        k: usize,
        i: Instruction,
        bytes: u8,
        here: Fast,
        slow: &mut Vec<(IrBlock, u32)>,
    ) {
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
