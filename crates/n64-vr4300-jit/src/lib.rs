//! **An experimental block recompiler for the VR4300,** on Cranelift. Off by default: the interpreter in `n64-vr4300` is the reference,
//! and this has to give exactly what it gives, in every state and every call to the bus.
//!
//! A block is made from the words that the processor has fetched and the instruction cache has after them, at a physical address in kseg0.
//! It is kept by that address and its words: before it runs, its words are compared with the cache's, so a line that was filled again
//! with other words, or invalidated, makes a new block, and code that changes itself or a DMA without CACHE are seen as the console sees them.
//! [`compile`] says what a block does.
//!
//! **All `unsafe` code of the recompiler is in this crate,** each block with why it is sound.

pub mod compile;
mod lockstep;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use cranelift_codegen::Context;
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use n64_vr4300::recompile::{Blocks, KSEG0_BASE, KSEG0_SIZE};
use n64_vr4300::{Bus, Vr4300};

/// What compiled code gets: the processor, the bus, and the interpreter's functions that it calls. `compile` has its offsets.
#[repr(C)]
struct Ctx {
    cpu: *mut Vr4300,
    bus: *mut u8,
    step: unsafe extern "C" fn(*mut Ctx, u64) -> u32,
    advance: unsafe extern "C" fn(*mut Ctx, u64, u32, u64) -> u32,
    begin: unsafe extern "C" fn(*mut Ctx) -> u32,
}

const _: () = {
    assert!(std::mem::offset_of!(Ctx, step) == compile::CTX_STEP as usize);
    assert!(std::mem::offset_of!(Ctx, advance) == compile::CTX_ADVANCE as usize);
    assert!(std::mem::offset_of!(Ctx, begin) == compile::CTX_BEGIN as usize);
};

/// The interpreter's step, for an instruction that the block does not do itself. Whether the block can go on at `expected`.
///
/// # Safety
/// `ctx` is the `Ctx` that [`Jit::call`] made for this call of a block, with a bus of type `B`.
unsafe extern "C" fn step<B: Bus>(ctx: *mut Ctx, expected: u64) -> u32 {
    // SAFETY: `Jit::call` made `ctx` on its stack, with pointers from its `&mut Vr4300` and `&mut B`, which it does not use while the
    // block runs. The block's code does not touch memory while this runs, so these are the only references.
    let (cpu, bus) = unsafe { (&mut *(*ctx).cpu, &mut *(*ctx).bus.cast::<B>()) };
    cpu.block_step(bus);
    u32::from(cpu.can_go_on(expected, 1))
}

/// The end of a step that ended as usual, by the interpreter.
///
/// # Safety
/// As for [`step`].
unsafe extern "C" fn advance<B: Bus>(
    ctx: *mut Ctx,
    after: u64,
    branches: u32,
    expected: u64,
) -> u32 {
    // SAFETY: as in `step`.
    let (cpu, bus) = unsafe { (&mut *(*ctx).cpu, &mut *(*ctx).bus.cast::<B>()) };
    cpu.block_advance(bus, after, branches != 0);
    u32::from(cpu.can_go_on(expected, 1))
}

/// The interlock, by the interpreter.
///
/// # Safety
/// As for [`step`].
unsafe extern "C" fn begin(ctx: *mut Ctx) -> u32 {
    // SAFETY: as in `step`; the bus is not used.
    let cpu = unsafe { &mut *(*ctx).cpu };
    u32::from(cpu.block_begin())
}

/// A block's code, and the instruction where it starts.
type Code = unsafe extern "C" fn(*mut Ctx, u32) -> u32;

/// A block, kept by its physical address and words.
struct Block {
    /// The words of its instructions, and the one after them that it fetches itself.
    words: Vec<u32>,
    length: usize,
    /// Whether it ends with a branch and its delay slot.
    branches: bool,
    /// None for a place where no block can be made.
    code: Option<Code>,
}

/// **For developers:** what the recompiler did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Blocks that were made.
    pub compiled: u64,
    /// The time that making them took, in nanoseconds. **It is the host's clock,** and is only reported.
    pub compile_nanos: u64,
    /// Blocks that were made again, as their words were not the cache's any more.
    pub dropped: u64,
    /// Blocks that were run.
    pub runs: u64,
    /// Steps that blocks made, including the interpreter's inside of them.
    pub block_steps: u64,
    /// Steps that the interpreter made outside of blocks, at an address outside of kseg0.
    pub outside_kseg0: u64,
    /// The same inside kseg0: in a delay slot, before a branch on a coprocessor's condition, or with something to look at first.
    pub elsewhere: u64,
    /// Blocks that were compared with the interpreter (lockstep).
    pub compared: u64,
}

/// The recompiler and its blocks.
pub struct Jit {
    module: JITModule,
    context: Context,
    function_context: FunctionBuilderContext,
    call_conv: CallConv,
    blocks: Vec<Block>,
    /// Blocks by the physical address and the address mode of each of their instructions where they can be entered, with its number in the block.
    by_place: HashMap<u64, (u32, u32)>,
    /// The last ones that were found, by the address's bits: the key, the block, and the instruction.
    recent: Vec<(u64, u32, u32)>,
    counts: Counts,
    lockstep: bool,
}

impl std::fmt::Debug for Jit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jit")
            .field("blocks", &self.blocks.len())
            .field("counts", &self.counts)
            .finish_non_exhaustive()
    }
}

/// How many places the table of recently found blocks has.
const RECENT: usize = 1 << 13;

impl Jit {
    /// A recompiler without blocks. `lockstep` compares the whole state and all calls to the bus with the interpreter after each block, and
    /// panics with what differs: it is slow, and for finding faults. **The host has to be little-endian,** as the data cache's words are read in place.
    ///
    /// # Panics
    /// If Cranelift does not support the host.
    #[must_use]
    pub fn new(lockstep: bool) -> Self {
        assert!(cfg!(target_endian = "little"), "the recompiler needs a little-endian host");
        let mut flags = settings::builder();
        // Read for experiments: N64_JIT_OPT (none, speed) and N64_JIT_REGALLOC (backtracking, single_pass). **Developers only.**
        let opt = std::env::var("N64_JIT_OPT").unwrap_or_else(|_| "speed".into());
        let regalloc = std::env::var("N64_JIT_REGALLOC").unwrap_or_else(|_| "backtracking".into());
        flags.set("opt_level", &opt).expect("a Cranelift setting");
        flags.set("regalloc_algorithm", &regalloc).expect("a Cranelift setting");
        flags.set("use_colocated_libcalls", "false").expect("a Cranelift setting");
        flags.set("is_pic", "false").expect("a Cranelift setting");
        flags.set("enable_verifier", "false").expect("a Cranelift setting");
        let isa = cranelift_native::builder()
            .expect("a host that Cranelift supports")
            .finish(settings::Flags::new(flags))
            .expect("Cranelift's settings");
        let call_conv = isa.default_call_conv();
        let module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
        Self {
            context: module.make_context(),
            module,
            function_context: FunctionBuilderContext::new(),
            call_conv,
            blocks: Vec::new(),
            by_place: HashMap::new(),
            recent: vec![(0, 0, 0); RECENT],
            counts: Counts::default(),
            lockstep,
        }
    }

    /// What it did.
    #[must_use]
    pub const fn counts(&self) -> Counts {
        self.counts
    }

    /// Runs the processor as [`Vr4300::run`] does, with blocks where there are some.
    pub fn run<B: Bus>(&mut self, cpu: &mut Vr4300, bus: &mut B, until: u64) {
        cpu.run_with(bus, until, self);
    }

    /// The words that are known at the current instruction: the current one, the next one, and those that the instruction cache has after
    /// them, as long as its lines have the physical addresses that follow.
    fn known_words(cpu: &Vr4300, pc: u64, physical: u32, first: [u32; 2]) -> Vec<u32> {
        let mut words = first.to_vec();
        while words.len() < compile::LONGEST + 1 {
            let at = 4 * words.len() as u64;
            let (address, place) = (pc.wrapping_add(at), physical.wrapping_add(at as u32));
            if address.wrapping_sub(KSEG0_BASE) >= KSEG0_SIZE {
                break;
            }
            match cpu.cached_line(address, place) {
                Some(line) => words.push(line[(address >> 2 & 7) as usize]),
                None => break,
            }
        }
        words
    }

    /// Whether the block's words are still those that the processor and the cache have.
    /// It is entered at its instruction `start`, at `pc`.
    fn still_good(
        cpu: &Vr4300,
        block: &Block,
        start: usize,
        pc: u64,
        physical: u32,
        first: [u32; 2],
    ) -> bool {
        let words = &block.words[start..];
        if words.first() != Some(&first[0]) || words.len() > 1 && words[1] != first[1] {
            return false;
        }
        let mut at = 2;
        while at < words.len() {
            let address = pc.wrapping_add(4 * at as u64);
            let Some(line) = cpu.cached_line(address, physical.wrapping_add(4 * at as u32)) else {
                return false;
            };
            let from = (address >> 2 & 7) as usize;
            let count = (8 - from).min(words.len() - at);
            if line[from..from + count] != words[at..at + count] {
                return false;
            }
            at += count;
        }
        true
    }

    /// Makes a block.
    fn make(&mut self, pc: u64, wide: bool, known: &[u32]) -> Block {
        let plan = compile::plan(known);
        if plan.length == 0 {
            return Block { words: plan.words, length: 0, branches: false, code: None };
        }
        let started = Instant::now();
        self.module.clear_context(&mut self.context);
        compile::build(
            &mut self.context,
            &mut self.function_context,
            self.call_conv,
            pc,
            wide,
            &plan,
        );
        let signature = compile::block_signature(self.call_conv);
        let id = self
            .module
            .declare_anonymous_function(&signature)
            .expect("Cranelift declares a function");
        if let Err(error) = self.module.define_function(id, &mut self.context) {
            panic!(
                "Cranelift refused a block at {pc:X}: {error:?}\n{}",
                self.context.func.display()
            );
        }
        self.module.finalize_definitions().expect("Cranelift finishes a block");
        let pointer = self.module.get_finalized_function(id);
        // SAFETY: the function was made by `compile::build` with `compile::block_signature`, which is `Code`'s, for this host's
        // calling convention, and it is finished.
        let code = unsafe { std::mem::transmute::<*const u8, Code>(pointer) };
        self.counts.compiled += 1;
        self.counts.compile_nanos += Duration::as_nanos(&started.elapsed()) as u64;
        Block { words: plan.words, length: plan.length, branches: plan.branches, code: Some(code) }
    }

    /// Makes a block that starts at the entry, and keeps it for each place where it can be entered that has none, and for the entry.
    fn add(
        &mut self,
        cpu: &Vr4300,
        entry: &n64_vr4300::recompile::Entry,
        key: u64,
        first: [u32; 2],
    ) -> usize {
        let known = Self::known_words(cpu, entry.pc, entry.physical, first);
        let block = self.make(entry.pc, entry.wide, &known);
        let index = self.blocks.len();
        let places =
            if block.code.is_some() { block.length - usize::from(block.branches) } else { 1 };
        for k in 1..places {
            self.by_place.entry(key + 4 * k as u64).or_insert((index as u32, k as u32));
        }
        self.by_place.insert(key, (index as u32, 0));
        self.blocks.push(block);
        index
    }

    /// Runs a block's code, and gives how many steps it made.
    fn call<B: Bus>(code: Code, start: u32, cpu: &mut Vr4300, bus: &mut B) -> u32 {
        let mut ctx = Ctx {
            cpu: std::ptr::from_mut(cpu),
            bus: std::ptr::from_mut(bus).cast(),
            step: step::<B>,
            advance: advance::<B>,
            begin,
        };
        // SAFETY: `code` was made by `compile::build`. It only reads and writes fields of the processor at the offsets of
        // `recompile::layout`, with their types, and the data cache's arrays at indexes that it masks to their sizes. It calls only the
        // functions in `ctx`, with `ctx`. `cpu` and `bus` are not used here until it returns, so its pointers are the only way to them.
        let end = unsafe { code(&raw mut ctx, start) };
        end - start
    }
}

impl<B: Bus> Blocks<B> for Jit {
    fn run_block(&mut self, cpu: &mut Vr4300, bus: &mut B) -> bool {
        let Some(entry) = cpu.block_entry() else {
            if cpu.pc().wrapping_sub(KSEG0_BASE) < KSEG0_SIZE {
                self.counts.elsewhere += 1;
            } else {
                self.counts.outside_kseg0 += 1;
            }
            return false;
        };
        let key = u64::from(entry.physical) | u64::from(entry.wide) << 32 | 1 << 33;
        let slot = (entry.physical >> 2) as usize & (RECENT - 1);
        let first = [entry.word, entry.next_word];
        let (mut index, mut start) = match self.recent[slot] {
            (found, index, start) if found == key => (index as usize, start as usize),
            _ => match self.by_place.get(&key) {
                Some(&(index, start)) => (index as usize, start as usize),
                None => (self.add(cpu, &entry, key, first), 0),
            },
        };
        if !Self::still_good(cpu, &self.blocks[index], start, entry.pc, entry.physical, first) {
            self.counts.dropped += 1;
            (index, start) = (self.add(cpu, &entry, key, first), 0);
        }
        self.recent[slot] = (key, index as u32, start as u32);
        let Some(code) = self.blocks[index].code else {
            self.counts.elsewhere += 1;
            return false;
        };
        self.counts.runs += 1;
        let start = start as u32;
        let steps = if self.lockstep {
            self.counts.compared += 1;
            lockstep::run(code, start, cpu, bus, self.blocks[index].length)
        } else {
            Self::call(code, start, cpu, bus)
        };
        self.counts.block_steps += u64::from(steps);
        true
    }
}
