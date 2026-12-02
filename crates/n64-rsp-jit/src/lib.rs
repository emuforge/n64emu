//! **An experimental recompiler for the RSP,** on Cranelift. Off by default: the interpreter in `n64-rsp` is the reference.
//!
//! It compiles the runs of steps that `n64-rsp`'s blocks hand to a [`Recompiler`]: no branch, BREAK, COP0 or delay slot in them, so no
//! call of the bus. Scalar instructions and the scalar unit's loads and stores are machine code that works on the RSP's registers and
//! DMEM in place. Everything else (the vector unit, for now) calls the interpreter for that one instruction. Code is kept by what the
//! steps are (words and cycles), so it is found again when a microcode comes back into IMEM.
//!
//! **All `unsafe` code of the recompiler is in this crate,** each block with why it is sound.

mod compile;

use std::collections::HashMap;

use compile::Exit;
use cranelift_codegen::Context;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use n64_rsp::Rsp;
use n64_rsp::pipeline::Pipeline;
use n64_rsp::recompile::Recompiler;

/// What compiled code gets, and what it leaves. `compile` has its offsets.
#[repr(C)]
struct Ctx {
    registers: *mut u32,
    dmem: *mut u8,
    rsp: *mut Rsp,
    execute: unsafe extern "C" fn(*mut Rsp, u32),
    store: unsafe extern "C" fn(*mut Rsp, u32),
    copied: *mut u64,
    vector: *mut n64_rsp::vector::Vector,
    arrive: unsafe extern "C" fn(*mut Ctx, u32) -> u64,
    elapsed: u64,
    unseen: u32,
    target: u32,
    table: *const Slot,
    region: u32,
    /// Not seen by the code.
    clock: u64,
    limit: u64,
    exits: *const *const Exit,
}

/// An entry of the table by address that compiled code chains through: the number of the pipeline there, the entry, and the code.
#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    id: u32,
    entry: u32,
    code: *const u8,
}

/// No pipeline has this number.
const NO_ID: u32 = u32::MAX;

impl Default for Slot {
    fn default() -> Self {
        Self { id: NO_ID, entry: 0, code: std::ptr::null() }
    }
}

/// What is kept for one microcode (one content of IMEM), for the whole session.
struct Microcode {
    table: Box<[Slot]>,
    /// The pipeline of each slot, for entries from Rust.
    pipelines: Box<[Pipeline]>,
}

const _: () = {
    assert!(std::mem::offset_of!(Ctx, registers) == compile::CTX_REGISTERS as usize);
    assert!(std::mem::offset_of!(Ctx, dmem) == compile::CTX_DMEM as usize);
    assert!(std::mem::offset_of!(Ctx, rsp) == compile::CTX_RSP as usize);
    assert!(std::mem::offset_of!(Ctx, execute) == compile::CTX_EXECUTE as usize);
    assert!(std::mem::offset_of!(Ctx, store) == compile::CTX_STORE as usize);
    assert!(std::mem::offset_of!(Ctx, copied) == compile::CTX_COPIED as usize);
    assert!(std::mem::offset_of!(Ctx, vector) == compile::CTX_VECTOR as usize);
    assert!(std::mem::offset_of!(Ctx, arrive) == compile::CTX_ARRIVE as usize);
    assert!(std::mem::offset_of!(Ctx, elapsed) == compile::CTX_ELAPSED as usize);
    assert!(std::mem::offset_of!(Ctx, unseen) == compile::CTX_UNSEEN as usize);
    assert!(std::mem::offset_of!(Ctx, target) == compile::CTX_TARGET as usize);
    assert!(std::mem::offset_of!(Ctx, table) == compile::CTX_TABLE as usize);
    assert!(std::mem::offset_of!(Ctx, region) == compile::CTX_REGION as usize);
    assert!(std::mem::offset_of!(Slot, id) == compile::SLOT_ID as usize);
    assert!(std::mem::offset_of!(Slot, entry) == compile::SLOT_ENTRY as usize);
    assert!(std::mem::offset_of!(Slot, code) == compile::SLOT_CODE as usize);
    assert!(std::mem::size_of::<Slot>() == compile::SLOT_SIZE as usize);
};

/// One instruction by the interpreter.
///
/// # Safety
/// `rsp` is the pointer that [`Jit::run`] put into the `Ctx`, from its `&mut Rsp`, which it does not use while the code runs. The code
/// does not touch memory while this runs.
unsafe extern "C" fn execute(rsp: *mut Rsp, word: u32) {
    // SAFETY: as above, this is the only reference to the RSP while it lives.
    unsafe { &mut *rsp }.execute_alone(word);
}

/// A store to DMEM follows, which a mark has to know of.
///
/// # Safety
/// As for [`execute`].
unsafe extern "C" fn store(rsp: *mut Rsp, address: u32) {
    // SAFETY: as in `execute`.
    unsafe { &mut *rsp }.store_follows(address);
}

/// The RSP's state at an exit of compiled code, with the time and the count that the code left in the context.
fn materialize(rsp: &mut Rsp, ctx: &Ctx, exit: Exit) {
    rsp.clock = ctx.clock + ctx.elapsed;
    rsp.add_unseen(ctx.unseen);
    let target = ctx.target as u16;
    let scalar = &mut rsp.scalar;
    match exit {
        Exit::Before { pc, pipeline } => {
            scalar.pc = pc;
            scalar.next_pc = (pc + 4) & 0xfff;
            scalar.delay = false;
            rsp.pipeline = pipeline;
        }
        Exit::AfterBranch { slot, pipeline, taken, target: known } => {
            scalar.pc = slot;
            scalar.delay = taken;
            scalar.next_pc = if taken { known.unwrap_or(target) } else { (slot + 4) & 0xfff };
            rsp.pipeline = pipeline;
        }
        Exit::AfterSlot { pc, pipeline, taken } => {
            let pc = pc.unwrap_or(target);
            scalar.pc = pc;
            scalar.next_pc = (pc + 4) & 0xfff;
            scalar.delay = false;
            rsp.pipeline = if taken { pipeline.jumped(pc) } else { pipeline };
        }
    }
}

/// What the interpreter does after a branch back that was taken, in the middle of compiled code. Gives the cycles since the code started.
///
/// # Safety
/// `ctx` is the `Ctx` of [`Jit::run`], whose `rsp` is as for [`execute`], and `exit` one of its exits.
unsafe extern "C" fn arrive(ctx: *mut Ctx, exit: u32) -> u64 {
    // SAFETY: `Jit::run` made `ctx` on its stack and does not use it while the code runs, and the code does not touch memory while
    // this runs. Its `exits` point to the region's exits, which live in the `Jit` while it runs.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: as in `execute`.
    let rsp = unsafe { &mut *ctx.rsp };
    // SAFETY: as above. `exits` points to the start of each region's exits, by the region's number that the code stored, and `exit`
    // is an index that `compile::build` gave for that region.
    let exit = unsafe { *(*ctx.exits.add(ctx.region as usize)).add(exit as usize) };
    materialize(rsp, ctx, exit);
    rsp.arrive_compiled(ctx.limit);
    rsp.clock - ctx.clock
}

/// The trampoline into compiled code: the context, the budget of cycles, the entry and the code. Gives the exit.
type Trampoline = unsafe extern "C" fn(*mut Ctx, u64, u32, *const u8) -> u32;

/// A region's code.
struct Region {
    code: Option<*const u8>,
    exits: Vec<Exit>,
}

/// For developers: what the recompiler did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Regions that were compiled.
    pub compiled: u64,
    /// Their steps.
    pub compiled_steps: u64,
    /// Calls of compiled code.
    pub runs: u64,
    /// The RSP's cycles in them.
    pub cycles: u64,
    /// Calls that ended at the budget.
    pub budget_exits: u64,
    /// Places without code (the next step needs the interpreter).
    pub none: u64,
    /// Nanoseconds spent compiling.
    pub compile_nanos: u64,
}

/// The most nodes in a region.
const MOST: usize = 256;

/// The recompiler.
pub struct Jit {
    module: JITModule,
    context: Context,
    function_context: FunctionBuilderContext,
    call_conv: cranelift_codegen::isa::CallConv,
    regions: Vec<Region>,
    /// Where each region's exits start, by its number, for the code's helpers.
    exit_lists: Vec<*const Exit>,
    /// The trampoline.
    trampoline: Trampoline,
    /// The numbers of pipelines.
    ids: HashMap<Pipeline, u32>,
    /// By IMEM's hash.
    microcodes: HashMap<u64, Box<Microcode>>,
    /// The region and its entry, by IMEM's hash, the address and the pipeline there. For the whole session.
    by_place: HashMap<(u64, u16, Pipeline), (u32, u32)>,
    /// The most nodes in a region.
    most: usize,
    /// What it did, for developers.
    pub counts: Counts,
}

impl Jit {
    /// The same with at most this many nodes in a region, for tests.
    #[must_use]
    pub fn with_most(most: usize) -> Self {
        let mut jit = Self::new();
        jit.most = most.max(1);
        jit
    }

    /// A recompiler with no code yet.
    ///
    /// # Panics
    /// If Cranelift does not support the host.
    #[must_use]
    pub fn new() -> Self {
        let mut flags = settings::builder();
        flags.set("opt_level", "speed").expect("a Cranelift setting");
        flags.set("use_colocated_libcalls", "false").expect("a Cranelift setting");
        flags.set("is_pic", "false").expect("a Cranelift setting");
        flags.set("enable_verifier", "false").expect("a Cranelift setting");
        // Cranelift's tail calls, which chain regions, need frame pointers.
        flags.set("preserve_frame_pointers", "true").expect("a Cranelift setting");
        let isa = cranelift_native::builder()
            .expect("a host that Cranelift supports")
            .finish(settings::Flags::new(flags))
            .expect("Cranelift's settings");
        let call_conv = isa.default_call_conv();
        let mut module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
        let mut context = module.make_context();
        let mut function_context = FunctionBuilderContext::new();
        compile::build_trampoline(&mut context, &mut function_context, call_conv);
        let id = module
            .declare_anonymous_function(&context.func.signature.clone())
            .expect("Cranelift declares a function");
        module.define_function(id, &mut context).expect("Cranelift makes the trampoline");
        module.finalize_definitions().expect("Cranelift finishes the trampoline");
        // SAFETY: the function was made by `compile::build_trampoline` with `compile::trampoline_signature`, which is `Trampoline`'s, for
        // this host's calling convention, and it is finished.
        let trampoline = unsafe {
            std::mem::transmute::<*const u8, Trampoline>(module.get_finalized_function(id))
        };
        Self {
            context,
            module,
            function_context,
            call_conv,
            regions: Vec::new(),
            exit_lists: Vec::new(),
            trampoline,
            ids: HashMap::new(),
            microcodes: HashMap::new(),
            by_place: HashMap::new(),
            most: MOST,
            counts: Counts::default(),
        }
    }

    /// Compiles the region that starts where the RSP is, and keeps all of its entries.
    fn compile(&mut self, rsp: &mut Rsp, hash: u64) -> (u32, u32) {
        let places = &self.by_place;
        let elsewhere = |pc: u16, pipeline: &Pipeline| places.contains_key(&(hash, pc, *pipeline));
        let nodes = rsp.plan_region(rsp.scalar.pc, rsp.pipeline, self.most, &elsewhere);
        let index = self.regions.len() as u32;
        if nodes[0].steps.is_empty() {
            self.regions.push(Region { code: None, exits: Vec::new() });
            return (index, 0);
        }
        let started = std::time::Instant::now();
        self.module.clear_context(&mut self.context);
        let ids = &mut self.ids;
        let mut number = |pipeline: &Pipeline| {
            let next = ids.len() as u32;
            *ids.entry(*pipeline).or_insert(next)
        };
        let (exits, entries) = compile::build(
            &mut self.context,
            &mut self.function_context,
            self.call_conv,
            &nodes,
            index,
            &mut number,
        );
        let id = self
            .module
            .declare_anonymous_function(&self.context.func.signature.clone())
            .expect("Cranelift declares a function");
        if let Err(error) = self.module.define_function(id, &mut self.context) {
            panic!("Cranelift refused a region: {error:?}\n{}", self.context.func.display());
        }
        self.module.finalize_definitions().expect("Cranelift finishes a region");
        let code = self.module.get_finalized_function(id);
        self.regions.push(Region { code: Some(code), exits });
        self.exit_lists = self.regions.iter().map(|region| region.exits.as_ptr()).collect();
        let microcode = self.microcodes.entry(hash).or_insert_with(|| {
            Box::new(Microcode {
                table: vec![Slot::default(); 1024].into_boxed_slice(),
                pipelines: vec![Pipeline::default(); 1024].into_boxed_slice(),
            })
        });
        for (entry, (pc, pipeline)) in entries.into_iter().enumerate() {
            self.by_place.entry((hash, pc, pipeline)).or_insert((index, entry as u32));
            let slot = usize::from(pc >> 2) & 1023;
            if microcode.table[slot].id == NO_ID {
                let id = *self.ids.get(&pipeline).unwrap_or(&NO_ID);
                let id = if id == NO_ID {
                    let next = self.ids.len() as u32;
                    *self.ids.entry(pipeline).or_insert(next)
                } else {
                    id
                };
                microcode.table[slot] = Slot { id, entry: entry as u32, code };
                microcode.pipelines[slot] = pipeline;
            }
        }
        self.counts.compiled += 1;
        self.counts.compiled_steps += nodes.iter().map(|node| node.steps.len() as u64).sum::<u64>();
        self.counts.compile_nanos += started.elapsed().as_nanos() as u64;
        (index, 0)
    }
}

/// For developers: what it did, at the end, if `N64_RSP_JIT_COUNTS` is set.
impl Drop for Jit {
    fn drop(&mut self) {
        if std::env::var_os("N64_RSP_JIT_COUNTS").is_some() {
            eprintln!("rsp_jit {:?}", self.counts);
        }
    }
}

impl Default for Jit {
    fn default() -> Self {
        Self::new()
    }
}

impl Recompiler for Jit {
    fn run(&mut self, rsp: &mut Rsp, limit: u64) -> bool {
        let hash = rsp.imem_hash();
        let (pc, pipeline) = (rsp.scalar.pc, rsp.pipeline);
        let slot = usize::from(pc >> 2) & 1023;
        // The quick way: the table has code for this address and pipeline.
        let quick = self.microcodes.get(&hash).and_then(|microcode| {
            let found = microcode.table[slot];
            (found.id != NO_ID && microcode.pipelines[slot] == pipeline).then_some(found)
        });
        let (code, entry) = match quick {
            Some(found) => (found.code, found.entry),
            None => {
                let (index, entry) = match self.by_place.get(&(hash, pc, pipeline)) {
                    Some(&found) => found,
                    None => {
                        let found = self.compile(rsp, hash);
                        self.by_place.insert((hash, pc, pipeline), found);
                        found
                    }
                };
                let Some(code) = self.regions[index as usize].code else {
                    self.counts.none += 1;
                    return false;
                };
                // The table now has this one for its address.
                if let Some(microcode) = self.microcodes.get_mut(&hash) {
                    let id = {
                        let next = self.ids.len() as u32;
                        *self.ids.entry(pipeline).or_insert(next)
                    };
                    microcode.table[slot] = Slot { id, entry, code };
                    microcode.pipelines[slot] = pipeline;
                }
                (code, entry)
            }
        };
        let table = self
            .microcodes
            .get(&hash)
            .map_or(std::ptr::null(), |microcode| microcode.table.as_ptr());
        let registers = rsp.scalar.r.as_mut_ptr();
        let dmem = rsp.dmem.as_mut_ptr();
        let copied: *mut u64 = rsp.copied_lines();
        let vector: *mut n64_rsp::vector::Vector = &raw mut rsp.vector;
        let clock = rsp.clock;
        let rsp_pointer: *mut Rsp = rsp;
        let mut ctx = Ctx {
            registers,
            dmem,
            rsp: rsp_pointer,
            execute,
            store,
            copied,
            vector,
            arrive,
            elapsed: 0,
            unseen: 0,
            target: 0,
            clock,
            limit,
            exits: self.exit_lists.as_ptr(),
            table,
            region: 0,
        };
        // SAFETY: the code was made for `Ctx` by `compile::build`, and the trampoline by `compile::build_trampoline`. It reads and writes
        // only the registers (32 words), DMEM (4096 bytes, each address masked with 0xFFF), the vector unit and the copied lines through
        // these pointers, which come from the `&mut Rsp` that is not used otherwise until it returns, its own fields of the context, and
        // the table (1024 slots, indexes masked), whose code is all made the same way. It calls `execute`, `store` and `arrive` with the
        // same RSP while it touches no memory itself. The budget is more than 0, as the caller only runs it before `limit`.
        let exit = unsafe { (self.trampoline)(&raw mut ctx, limit - clock, entry, code) };
        // SAFETY: the code has returned, and the RSP is only used through `rsp` again.
        let rsp = unsafe { &mut *rsp_pointer };
        let exits = &self.regions[ctx.region as usize].exits;
        materialize(rsp, &ctx, exits[exit as usize]);
        self.counts.runs += 1;
        self.counts.cycles += rsp.clock - clock;
        self.counts.budget_exits += u64::from(rsp.clock >= limit);
        true
    }
}
