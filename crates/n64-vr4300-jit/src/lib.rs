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
mod heap;
mod lockstep;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use n64_vr4300::recompile::{Blocks, KSEG0_BASE, KSEG0_SIZE};
use n64_vr4300::{Bus, Vr4300};

/// What compiled code gets: the processor, the bus, the interpreter's functions that it calls, the table for chaining, and where a block puts
/// the next one. `compile` has its offsets.
#[repr(C)]
struct Ctx {
    cpu: *mut Vr4300,
    bus: *mut u8,
    step: unsafe extern "C" fn(*mut Ctx, u64) -> u32,
    advance: unsafe extern "C" fn(*mut Ctx, u64, u32, u64) -> u32,
    begin: unsafe extern "C" fn(*mut Ctx) -> u32,
    back: unsafe extern "C" fn(*mut Ctx, u64) -> u32,
    table: *const compile::Chain,
    next_code: u64,
    next_start: u64,
    next_block: u64,
    recheck: unsafe extern "C" fn(*mut Ctx, *mut compile::LineCheck) -> u32,
}

const _: () = {
    assert!(std::mem::offset_of!(Ctx, step) == compile::CTX_STEP as usize);
    assert!(std::mem::offset_of!(Ctx, advance) == compile::CTX_ADVANCE as usize);
    assert!(std::mem::offset_of!(Ctx, begin) == compile::CTX_BEGIN as usize);
    assert!(std::mem::offset_of!(Ctx, back) == compile::CTX_BACK as usize);
    assert!(std::mem::offset_of!(Ctx, table) == compile::CTX_TABLE as usize);
    assert!(std::mem::offset_of!(Ctx, next_code) == compile::CTX_NEXT as usize);
    assert!(std::mem::offset_of!(Ctx, recheck) == compile::CTX_RECHECK as usize);
    assert!(std::mem::size_of::<compile::Chain>() == 32);
};

/// After a branch back that was taken, the search for loops that wait.
///
/// # Safety
/// As for [`step`].
unsafe extern "C" fn back(ctx: *mut Ctx, expected: u64) -> u32 {
    // SAFETY: as in `step`; the bus is not used.
    let cpu = unsafe { &mut *(*ctx).cpu };
    u32::from(cpu.block_branched_back(expected))
}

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

/// Compares a line of the instruction cache with a block's words again, after it was written. If they are the same, the check keeps how often it
/// was written now. Whether they are.
///
/// # Safety
/// As for [`step`], and `check` is one of the block's, which it keeps as long as its code can run.
unsafe extern "C" fn recheck(ctx: *mut Ctx, check: *mut compile::LineCheck) -> u32 {
    // SAFETY: as in `step`; the processor is only read, and `check` is the block's own, which nothing else uses while it runs.
    let (cpu, check) = unsafe { (&*(*ctx).cpu, &mut *check) };
    let (from, count) = (check.from as usize, check.count as usize);
    let same = cpu
        .cached_line(check.address, check.physical)
        .is_some_and(|line| line[from..from + count] == check.words[..count]);
    if same {
        check.kept = cpu.code_writes(check.line as usize);
    }
    u32::from(same)
}

/// A block's code, and the instruction where it starts.
type Code = unsafe extern "C" fn(*mut Ctx, u32) -> u32;

/// A block, kept by its physical address and words.
struct Block {
    /// The words of its instructions, and the one after them that it fetches itself.
    words: Vec<u32>,
    plan: compile::Plan,
    /// None for a place where no block can be made.
    code: Option<Code>,
    /// Its address and physical address.
    pc: u64,
    physical: u32,
    /// The checks of its lines of the instruction cache, which its code reads and the interpreter's `recheck` writes. Only kept here,
    /// so that they live as long as the code.
    #[allow(dead_code)]
    checks: Box<[compile::LineCheck]>,
    /// Whether addresses have 64 bits in it.
    wide: bool,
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
    /// Blocks that were run from another one without going back to the interpreter's loop.
    pub chained: u64,
    /// Times that a block found a line written since its words were checked, and they were still the same.
    pub rechecked: u64,
    /// Steps of the interpreter at places that have not run often enough to be compiled yet.
    pub not_yet: u64,
    /// Bytes of compiled code.
    pub code_bytes: u64,
}

/// A block that was made, as a front end can keep it ([`Jit::blocks`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptBlock {
    /// Its address.
    pub pc: u64,
    /// Its physical address.
    pub physical: u32,
    /// Whether addresses have 64 bits in it.
    pub wide: bool,
    /// Its words.
    pub words: Vec<u32>,
}

/// The recompiler and its blocks.
pub struct Jit {
    isa: OwnedTargetIsa,
    heap: heap::Heap,
    context: Context,
    function_context: FunctionBuilderContext,
    call_conv: CallConv,
    blocks: Vec<Block>,
    /// Blocks by the physical address and the address mode of each of their instructions where they can be entered, with its number in the block.
    by_place: HashMap<u64, (u32, u32)>,
    /// The table for chaining, which compiled code reads: the last block that was found at each place, by the address's bits.
    table: Box<[compile::Chain]>,
    /// How often places without a block were reached.
    reached: HashMap<u64, u32>,
    /// How often a place is reached before a block is made there.
    lazy: u32,
    counts: Counts,
    lockstep: bool,
    /// For developers: blocks are not chained (`N64_JIT_NO_CHAINS`).
    no_chains: bool,
}

impl std::fmt::Debug for Jit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jit")
            .field("blocks", &self.blocks.len())
            .field("counts", &self.counts)
            .finish_non_exhaustive()
    }
}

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
        let verify = if std::env::var_os("N64_JIT_VERIFY").is_some() { "true" } else { "false" };
        flags.set("enable_verifier", verify).expect("a Cranelift setting");
        let isa = cranelift_native::builder()
            .expect("a host that Cranelift supports")
            .finish(settings::Flags::new(flags))
            .expect("Cranelift's settings");
        let call_conv = isa.default_call_conv();
        Self {
            context: Context::new(),
            isa,
            heap: heap::Heap::new(),
            function_context: FunctionBuilderContext::new(),
            call_conv,
            blocks: Vec::new(),
            by_place: HashMap::new(),
            table: vec![compile::Chain::default(); 1 << compile::TABLE_BITS].into_boxed_slice(),
            reached: HashMap::new(),
            lazy: std::env::var("N64_JIT_LAZY").ok().and_then(|n| n.parse().ok()).unwrap_or(50),
            counts: Counts::default(),
            lockstep,
            no_chains: std::env::var_os("N64_JIT_NO_CHAINS").is_some(),
        }
    }

    /// What it did.
    #[must_use]
    pub const fn counts(&self) -> Counts {
        Counts { code_bytes: self.heap.used() as u64, ..self.counts }
    }

    /// The blocks that were made, so that a front end can keep them for a game and have them made again at its next start
    /// ([`Jit::prepare`]): the address, the physical address, the address mode, and the words.
    #[must_use]
    pub fn blocks(&self) -> Vec<KeptBlock> {
        self.blocks
            .iter()
            .filter(|block| block.code.is_some())
            .map(|block| KeptBlock {
                pc: block.pc,
                physical: block.physical,
                wide: block.wide,
                words: block.words.clone(),
            })
            .collect()
    }

    /// Makes blocks that were kept, before they are needed. Each is only used where the processor and its cache have its words, as any other.
    pub fn prepare(&mut self, cpu: &Vr4300, kept: &[KeptBlock]) {
        for block in kept {
            let key = u64::from(block.physical) | u64::from(block.wide) << 32 | 1 << 33;
            if self.by_place.contains_key(&key) {
                continue;
            }
            let entry = n64_vr4300::recompile::Entry {
                pc: block.pc,
                physical: block.physical,
                wide: block.wide,
                word: block.words.first().copied().unwrap_or(0),
                next_word: block.words.get(1).copied().unwrap_or(0),
                now: 0,
                limit: 0,
            };
            self.add_words(cpu, &entry, key, &block.words);
        }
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

    /// Makes a block.
    fn make(&mut self, cpu: &Vr4300, pc: u64, physical: u32, wide: bool, known: &[u32]) -> Block {
        let plan = compile::plan(known);
        let words = plan.words.clone();
        // A check for each line of the cache that the words are in.
        let mut checks: Vec<compile::LineCheck> = Vec::new();
        let mut line_of = Vec::new();
        for (at, &word) in words.iter().enumerate() {
            let address = pc.wrapping_add(4 * at as u64);
            let line = (address >> 5 & 511) as u32;
            if checks.last().is_none_or(|check| check.line != line) {
                checks.push(compile::LineCheck {
                    kept: cpu.code_writes(line as usize),
                    line,
                    from: (address >> 2 & 7) as u32,
                    count: 0,
                    address,
                    physical: physical.wrapping_add(4 * at as u32),
                    words: [0; 8],
                });
            }
            let check = checks.last_mut().expect("a check");
            check.words[check.count as usize] = word;
            check.count += 1;
            line_of.push(checks.len() - 1);
        }
        let lines: Vec<usize> = checks.iter().map(|check| check.line as usize).collect();
        let mut checks = checks.into_boxed_slice();
        if plan.length == 0 {
            return Block { words, plan, code: None, checks, wide, pc, physical };
        }
        let started = Instant::now();
        self.context.clear();
        compile::build(
            &mut self.context,
            &mut self.function_context,
            self.call_conv,
            pc,
            wide,
            &plan,
            checks.as_mut_ptr(),
            &line_of,
            &lines,
            std::env::var_os("N64_JIT_NO_LOOPS").is_none(),
        );
        if std::env::var("N64_JIT_DUMP").is_ok_and(|at| at == format!("{pc:X}")) {
            let shown: Vec<String> = plan.words.iter().map(|word| format!("{word:08X}")).collect();
            eprintln!("block at {pc:X}: {}\n{}", shown.join(" "), self.context.func.display());
        }
        let compiled = match self.context.compile(&*self.isa, &mut ControlPlane::default()) {
            Ok(compiled) => compiled,
            Err(error) => panic!(
                "Cranelift refused a block at {pc:X}: {:?}\n{}",
                error.inner,
                error.func.display()
            ),
        };
        assert!(compiled.buffer.relocs().is_empty(), "a block's code has no relocations");
        let Some(pointer) = self.heap.add(compiled.code_buffer()) else {
            return Block { words, plan, code: None, checks, wide, pc, physical };
        };
        // SAFETY: the function was made by `compile::build` with `compile::block_signature`, which is `Code`'s, for this host's
        // calling convention, and it is in the heap, which keeps it.
        let code = unsafe { std::mem::transmute::<*const u8, Code>(pointer) };
        self.counts.compiled += 1;
        self.counts.compile_nanos += Duration::as_nanos(&started.elapsed()) as u64;
        Block { words, plan, code: Some(code), checks, wide, pc, physical }
    }

    /// The place of the table for chaining for a key.
    const fn place(key: u64) -> usize {
        (key >> 2) as usize & ((1 << compile::TABLE_BITS) - 1)
    }

    /// Makes a block that starts at the entry, and keeps it for each place where it can be entered that has none, and for the entry.
    fn add(&mut self, cpu: &Vr4300, entry: &n64_vr4300::recompile::Entry, key: u64) -> usize {
        let known = Self::known_words(cpu, entry.pc, entry.physical, [entry.word, entry.next_word]);
        self.add_words(cpu, entry, key, &known)
    }

    /// The same with the words that are known.
    fn add_words(
        &mut self,
        cpu: &Vr4300,
        entry: &n64_vr4300::recompile::Entry,
        key: u64,
        known: &[u32],
    ) -> usize {
        let block = self.make(cpu, entry.pc, entry.physical, entry.wide, known);
        let index = self.blocks.len();
        if let Some(code) = block.code {
            for k in 0..block.plan.length {
                if block.plan.is_slot(k) {
                    continue;
                }
                let key = key + 4 * k as u64;
                if k == 0 || !self.by_place.contains_key(&key) {
                    self.by_place.insert(key, (index as u32, k as u32));
                    self.table[Self::place(key)] = compile::Chain {
                        key,
                        code: code as u64,
                        start: k as u64,
                        block: index as u64,
                    };
                }
            }
        } else {
            self.by_place.insert(key, (index as u32, 0));
        }
        self.blocks.push(block);
        index
    }

    /// Runs a block's code, and gives where it left. Then `ctx` has the next block, if there is one.
    fn call(code: Code, start: u32, ctx: &mut Ctx) -> u32 {
        ctx.next_code = 0;
        // SAFETY: `code` was made by `compile::build`. It only reads and writes fields of the processor at the offsets of
        // `recompile::layout`, with their types, the caches' arrays at indexes that it masks to their sizes, its own `writes`, which its
        // block keeps as long as the code can be called, the table for chaining at a masked index, and `ctx`. It calls only the functions in
        // `ctx`, with `ctx`. The processor and the bus are not used by anything else until it returns, so the pointers in `ctx` are the only
        // way to them.
        unsafe { code(ctx, start) }
    }

    /// A `Ctx` for a processor and a bus.
    fn ctx<B: Bus>(&self, cpu: &mut Vr4300, bus: &mut B) -> Ctx {
        Ctx {
            cpu: std::ptr::from_mut(cpu),
            bus: std::ptr::from_mut(bus).cast(),
            step: step::<B>,
            advance: advance::<B>,
            begin,
            back,
            table: self.table.as_ptr(),
            next_code: 0,
            next_start: 0,
            next_block: 0,
            recheck,
        }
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
        let found = self.table[Self::place(key)];
        let (mut index, mut start) = if found.key == key {
            (found.block as usize, found.start as usize)
        } else if let Some(&(index, start)) = self.by_place.get(&key) {
            (index as usize, start as usize)
        } else {
            let reached = self.reached.entry(key).or_insert(0);
            *reached += 1;
            if *reached < self.lazy {
                self.counts.not_yet += 1;
                return false;
            }
            self.reached.remove(&key);
            (self.add(cpu, &entry, key), 0)
        };
        if self.blocks[index].code.is_none() {
            self.counts.elsewhere += 1;
            return false;
        }
        if self.lockstep {
            let code = self.blocks[index].code.expect("code");
            self.counts.runs += 1;
            self.counts.compared += 1;
            let words = self.blocks[index].words.clone();
            let steps = lockstep::run(code, start as u32, cpu, bus, &words, self.table.as_ptr());
            self.counts.block_steps += u64::from(steps);
            if steps == 0 {
                // Its words were not the processor's: a new block at this place, next time.
                self.counts.dropped += 1;
                self.by_place.remove(&key);
                self.table[Self::place(key)] = compile::Chain::default();
                return false;
            }
            return true;
        }
        let mut ctx = self.ctx(cpu, bus);
        let mut made_again = false;
        loop {
            let Some(code) = self.blocks[index].code else { break };
            self.counts.runs += 1;
            let end = Self::call(code, start as u32, &mut ctx);
            if end == start as u32 {
                // The processor's words were not the block's: a new block at this place, once.
                // SAFETY: the block has returned, so nothing else uses the processor.
                let cpu = unsafe { &mut *ctx.cpu };
                let Some(entry) = cpu.block_entry().filter(|_| !made_again) else { break };
                self.counts.dropped += 1;
                made_again = true;
                let key = u64::from(entry.physical) | u64::from(entry.wide) << 32 | 1 << 33;
                (index, start) = (self.add(cpu, &entry, key), 0);
                ctx.table = self.table.as_ptr();
                continue;
            }
            made_again = false;
            self.counts.block_steps += u64::from(end - start as u32);
            if ctx.next_code == 0 || self.no_chains {
                break;
            }
            self.counts.chained += 1;
            (index, start) = (ctx.next_block as usize, ctx.next_start as usize);
        }
        true
    }
}
