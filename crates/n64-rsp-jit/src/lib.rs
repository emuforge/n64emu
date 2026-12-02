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

use cranelift_codegen::Context;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
use n64_rsp::Rsp;
use n64_rsp::recompile::{Planned, Recompiler};

/// What compiled code gets. `compile` has its offsets.
#[repr(C)]
struct Ctx {
    registers: *mut u32,
    dmem: *mut u8,
    rsp: *mut Rsp,
    execute: unsafe extern "C" fn(*mut Rsp, u32),
    store: unsafe extern "C" fn(*mut Rsp, u32),
    copied: *mut u64,
}

const _: () = {
    assert!(std::mem::offset_of!(Ctx, registers) == compile::CTX_REGISTERS as usize);
    assert!(std::mem::offset_of!(Ctx, dmem) == compile::CTX_DMEM as usize);
    assert!(std::mem::offset_of!(Ctx, rsp) == compile::CTX_RSP as usize);
    assert!(std::mem::offset_of!(Ctx, execute) == compile::CTX_EXECUTE as usize);
    assert!(std::mem::offset_of!(Ctx, store) == compile::CTX_STORE as usize);
    assert!(std::mem::offset_of!(Ctx, copied) == compile::CTX_COPIED as usize);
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

/// Compiled code: the context, and the budget of cycles. Gives how many steps ran.
type Code = unsafe extern "C" fn(*mut Ctx, u64) -> u32;

/// For developers: what the recompiler did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Runs of steps that were compiled.
    pub compiled: u64,
    /// Runs that were asked for again, and found.
    pub found: u64,
    /// Calls of compiled code.
    pub runs: u64,
    /// The steps that they ran.
    pub steps: u64,
    /// Nanoseconds spent compiling.
    pub compile_nanos: u64,
}

/// The recompiler.
pub struct Jit {
    module: JITModule,
    context: Context,
    function_context: FunctionBuilderContext,
    call_conv: cranelift_codegen::isa::CallConv,
    code: Vec<Code>,
    by_steps: HashMap<Vec<Planned>, u32>,
    /// What it did, for developers.
    pub counts: Counts,
}

impl Jit {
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
            code: Vec::new(),
            by_steps: HashMap::new(),
            counts: Counts::default(),
        }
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
    fn compile(&mut self, steps: &[Planned]) -> Option<u32> {
        if let Some(&code) = self.by_steps.get(steps) {
            self.counts.found += 1;
            return Some(code);
        }
        let started = std::time::Instant::now();
        self.module.clear_context(&mut self.context);
        compile::build(&mut self.context, &mut self.function_context, self.call_conv, steps);
        let id = self
            .module
            .declare_anonymous_function(&self.context.func.signature.clone())
            .expect("Cranelift declares a function");
        if let Err(error) = self.module.define_function(id, &mut self.context) {
            panic!("Cranelift refused a run of steps: {error:?}\n{}", self.context.func.display());
        }
        self.module.finalize_definitions().expect("Cranelift finishes a run");
        let pointer = self.module.get_finalized_function(id);
        // SAFETY: the function was made by `compile::build` with `compile::signature`, which is `Code`'s, for this host's calling
        // convention, and it is finished.
        let code = unsafe { std::mem::transmute::<*const u8, Code>(pointer) };
        let index = u32::try_from(self.code.len()).ok()?;
        self.code.push(code);
        self.by_steps.insert(steps.to_vec(), index);
        self.counts.compiled += 1;
        self.counts.compile_nanos += started.elapsed().as_nanos() as u64;
        Some(index)
    }

    fn run(&mut self, code: u32, rsp: &mut Rsp, budget: u64) -> usize {
        let function = self.code[code as usize];
        let registers = rsp.scalar.r.as_mut_ptr();
        let dmem = rsp.dmem.as_mut_ptr();
        let copied: *mut u64 = rsp.copied_lines();
        let mut ctx = Ctx { registers, dmem, rsp, execute, store, copied };
        // SAFETY: the code was made for `Ctx` by `compile::build`. It reads and writes only the registers (32 words), DMEM (4096 bytes,
        // each address masked with 0xFFF) and the copied lines through these pointers, which come from the `&mut Rsp` that is not used
        // otherwise until it returns, and it calls `execute` and `store` with the same RSP while it touches no memory itself.
        let ran = unsafe { function(&raw mut ctx, budget) };
        self.counts.runs += 1;
        self.counts.steps += u64::from(ran);
        ran as usize
    }
}
