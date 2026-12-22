//! **The engine:** one Cranelift setup and one code heap. It compiles a unit's function from what a front end emits, and enters it.

use std::fmt;

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{AbiParam, Signature, types};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;

use crate::FrontEnd;
use crate::calls::Slots;
use crate::emit::Emit;
use crate::frame::{Exit, RawFrame, Stop};
use crate::heap::Heap;
use crate::jit::OnHost;

/// How the engine compiles. **Developers' settings, never a player's:** they change the speed of compiling and of compiled code, and
/// never what comes out. Read from the command line of `n64emu-dev`, never from the environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Cranelift's optimisations (`opt_level` "speed"). Off is `none`, the default: for the RSP the compiled code itself is a small part of
    /// the time, and in Super Mario 64 (USA), 1200 frames, the run was as fast without them, with less time spent compiling.
    pub optimise: bool,
    /// Cranelift checks each function's IR before compiling it. Slow; on in tests.
    pub verify: bool,
    /// The size of the code heap, in bytes. It is reserved once and never grows.
    pub heap_bytes: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { optimise: false, verify: cfg!(test), heap_bytes: 256 << 20 }
    }
}

/// Why something could not be compiled or run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Cranelift does not support the host, or not these settings.
    Host(String),
    /// The system gave no memory that can be written and run.
    NoMemory,
    /// The code heap is full.
    Full,
    /// The front end's IR was refused: by Cranelift (with `verify`), or by [`Emit`]'s checks, such as an offset outside the state or a
    /// region that the front end does not have.
    Ir(String),
    /// A fault of the front end's that it reports, such as a unit that cannot be made at a key.
    FrontEnd(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(why) => write!(f, "Cranelift cannot compile for this host: {why}"),
            Self::NoMemory => f.write_str("no memory that can be written and run"),
            Self::Full => f.write_str("the recompiler's code heap is full"),
            Self::Ir(why) => write!(f, "a unit's IR was refused: {why}"),
            Self::FrontEnd(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for Error {}

/// A compiled function, which runs from any of its entries. **It stays good as long as the [`Engine`] that made it,** whose heap is never
/// given back; [`Engine::enter`] checks that it is its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    pub(crate) code: *const u8,
    pub(crate) entries: u32,
    pub(crate) bytes: u32,
    pub(crate) engine: u64,
    /// What it was made for: the size of the state, the number of regions and of calls, which its offsets were checked against.
    pub(crate) made_for: (usize, usize, usize),
}

impl Unit {
    /// A unit whose code is not made yet. It is no engine's, so [`Engine::enter`] refuses it.
    pub(crate) const PENDING: Self =
        Self { code: std::ptr::null(), entries: 0, bytes: 0, engine: 0, made_for: (0, 0, 0) };

    /// Whether its code is not made yet.
    pub(crate) const fn is_pending(&self) -> bool {
        self.engine == 0
    }

    /// Whether it can run with front end `F`: its state is at least as large, and it has at least as many regions and calls as the unit
    /// was made for.
    pub(crate) fn fits<F: FrontEnd>(&self) -> bool {
        let (state, regions, calls) = self.made_for;
        size_of::<F::State>() >= state && F::REGIONS >= regions && F::CALL_COUNT >= calls
    }

    /// How many entries it has.
    #[must_use]
    pub const fn entries(&self) -> u32 {
        self.entries
    }

    /// How many bytes of machine code it has.
    #[must_use]
    pub const fn bytes(&self) -> u32 {
        self.bytes
    }
}

/// The machine code of a function. It is copied as it is, and runs at another address than Cranelift's, so it may not need to be told where
/// it is.
pub(crate) fn machine_code<'a>(
    context: &'a mut Context,
    isa: &dyn TargetIsa,
) -> Result<&'a [u8], Error> {
    let compiled = context
        .compile(isa, &mut ControlPlane::default())
        .map_err(|why| Error::Ir(format!("{:?}", why.inner)))?;
    if !compiled.buffer.relocs().is_empty() {
        return Err(Error::Ir("the code needs relocations, which the heap does not make".into()));
    }
    Ok(compiled.code_buffer())
}

/// The type of a unit's function.
type Code = unsafe extern "C" fn(*mut RawFrame, u32) -> u32;

/// One Cranelift setup and one code heap.
pub struct Engine {
    isa: OwnedTargetIsa,
    call_conv: CallConv,
    context: Context,
    function_context: FunctionBuilderContext,
    heap: Heap,
    /// A number of its own, so that a unit of another engine is never entered.
    id: u64,
    settings: Settings,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("settings", &self.settings)
            .field("code_bytes", &self.heap.used())
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// An engine with an empty heap.
    ///
    /// # Errors
    /// The host is not one that Cranelift supports, or the system gives no memory that can be run.
    pub fn new(settings: Settings) -> Result<Self, Error> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if !cfg!(target_endian = "little") {
            return Err(Error::Host("the recompiler needs a little-endian host".into()));
        }
        let mut flags = settings::builder();
        let set = |flags: &mut settings::Builder, name: &str, value: &str| {
            flags.set(name, value).map_err(|why| Error::Host(format!("{name}: {why}")))
        };
        set(&mut flags, "opt_level", if settings.optimise { "speed" } else { "none" })?;
        set(&mut flags, "use_colocated_libcalls", "false")?;
        set(&mut flags, "is_pic", "false")?;
        set(&mut flags, "enable_verifier", if settings.verify { "true" } else { "false" })?;
        let isa = cranelift_native::builder()
            .map_err(|why| Error::Host(why.to_string()))?
            .finish(settings::Flags::new(flags))
            .map_err(|why| Error::Host(why.to_string()))?;
        let call_conv = isa.default_call_conv();
        Ok(Self {
            isa,
            call_conv,
            context: Context::new(),
            function_context: FunctionBuilderContext::new(),
            heap: Heap::new(settings.heap_bytes).ok_or(Error::NoMemory)?,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            settings,
        })
    }

    /// Its settings.
    #[must_use]
    pub const fn settings(&self) -> Settings {
        self.settings
    }

    /// How many bytes of the heap are used.
    #[must_use]
    pub fn code_bytes(&self) -> usize {
        self.heap.used()
    }

    /// The signature of every unit's function: the frame and the entry, and a [`Stop`].
    pub(crate) fn unit_signature(&self) -> Signature {
        let pointer = self.isa.pointer_type();
        let mut signature = Signature::new(self.call_conv);
        signature.params.push(AbiParam::new(pointer));
        signature.params.push(AbiParam::new(types::I32));
        signature.returns.push(AbiParam::new(types::I32));
        signature
    }

    /// The signature of a call's trampoline: the frame, the slot, two arguments, and a result.
    pub(crate) fn call_signature(&self) -> Signature {
        let pointer = self.isa.pointer_type();
        let mut signature = Signature::new(self.call_conv);
        signature.params.extend([AbiParam::new(pointer), AbiParam::new(pointer)]);
        signature.params.extend([AbiParam::new(types::I64), AbiParam::new(types::I64)]);
        signature.returns.push(AbiParam::new(types::I64));
        signature
    }

    /// **Compiles a unit** of `entries` entries for front end `F`: `build` emits its function, starting in the blocks that
    /// [`Emit::entries`] gives. An entry number of `entries` or more returns [`Stop::Fallback`] at key 0 by itself.
    ///
    /// # Errors
    /// What [`Error`] says: the IR was refused, or the heap is full.
    pub fn compile<F: FrontEnd>(
        &mut self,
        entries: u32,
        lockstep: bool,
        build: impl FnOnce(&mut Emit<'_>) -> Result<(), Error>,
    ) -> Result<Unit, Error> {
        self.emit::<F>(entries, lockstep, build)?;
        let code = machine_code(&mut self.context, &*self.isa)?;
        let code = self.heap.add(code).map(|at| (at, code.len())).ok_or(Error::Full)?;
        Ok(self.unit::<F>(entries, code))
    }

    /// The first half of [`Engine::compile`]: a unit's IR, for [`Worker`](crate::worker::Worker) to compile.
    pub(crate) fn ir<F: FrontEnd>(
        &mut self,
        entries: u32,
        build: impl FnOnce(&mut Emit<'_>) -> Result<(), Error>,
    ) -> Result<Context, Error> {
        self.emit::<F>(entries, false, build)?;
        Ok(std::mem::replace(&mut self.context, Context::new()))
    }

    /// The second half: a unit of machine code that was made of [`Engine::ir`] for the same front end and number of entries.
    pub(crate) fn add<F: FrontEnd>(&mut self, entries: u32, code: &[u8]) -> Result<Unit, Error> {
        let at = self.heap.add(code).ok_or(Error::Full)?;
        Ok(self.unit::<F>(entries, (at, code.len())))
    }

    /// The setup for the host, for another thread.
    pub(crate) fn isa(&self) -> OwnedTargetIsa {
        self.isa.clone()
    }

    /// Emits a unit's function into [`Engine::context`].
    fn emit<F: FrontEnd>(
        &mut self,
        entries: u32,
        lockstep: bool,
        build: impl FnOnce(&mut Emit<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let signature = self.unit_signature();
        let call_signature = self.call_signature();
        self.context.clear();
        self.context.func.signature = signature;
        let mut emit = Emit::new(
            &mut self.context.func,
            &mut self.function_context,
            self.isa.pointer_type(),
            call_signature,
            size_of::<F::State>(),
            F::REGIONS,
            F::CALL_COUNT,
            F::FIXED,
            entries,
            lockstep,
        );
        build(&mut emit)?;
        emit.finish()
    }

    /// A unit for front end `F` whose code is in the heap at an address, with so many bytes.
    fn unit<F: FrontEnd>(&self, entries: u32, (code, bytes): (*const u8, usize)) -> Unit {
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX);
        let made_for = (size_of::<F::State>(), F::REGIONS, F::CALL_COUNT);
        Unit { code, entries, bytes, engine: self.id, made_for }
    }

    /// **Enters a unit** at one of its entries, on a host of type `H`, with `left` guest cycles before the limit, and returns when it
    /// stops. It is one call of a unit's function: [`Jit::run`](crate::Jit::run) is the dispatcher that goes from unit to unit. It is for
    /// tests.
    ///
    /// # Panics
    /// If `unit` is another engine's or was made for a front end with a smaller state, or fewer regions or calls, or the unit returned a
    /// number that is no [`Stop`] (a fault in its code).
    pub fn enter<F: OnHost<H>, H: ?Sized>(
        &self,
        unit: Unit,
        entry: u32,
        state: &mut F::State,
        host: &mut H,
        left: i64,
    ) -> Exit {
        assert_eq!(unit.engine, self.id, "a unit of another engine");
        assert!(unit.fits::<F>(), "a unit made for another front end");
        let slots = Slots::<F, H>::new();
        self.enter_with::<F, H>(unit, entry, state, host, &slots, left).0
    }

    /// The same, with a table of calls that [`Slots::new`] made for `F` and `H`, and how many
    /// cycles calls into Rust moved the limit earlier ([`Call::stop_within`](crate::Call::stop_within)), for the dispatcher, which keeps
    /// the limit for the rest of its run.
    pub(crate) fn enter_with<F: OnHost<H>, H: ?Sized>(
        &self,
        unit: Unit,
        entry: u32,
        state: &mut F::State,
        host: &mut H,
        slots: &Slots<F, H>,
        left: i64,
    ) -> (Exit, u64) {
        let (exit, moved, _) =
            self.enter_chain::<F, H>(unit, entry, state, host, slots, left, |_| None);
        (exit, moved)
    }

    /// **The same, and it goes on from unit to unit:** after each [`Stop::Leave`] without a note, `following` is asked for the unit and the
    /// entry at the key where the run goes on, and that one is entered in the same frame, as if both were one unit. The exit is the last
    /// one's, with the cycles of all of them, and the third number is how many units were entered after the first. `following` gives only units
    /// of this engine that were made for `F`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn enter_chain<'u, F: OnHost<H>, H: ?Sized>(
        &self,
        unit: Unit,
        entry: u32,
        state: &mut F::State,
        host: &mut H,
        slots: &Slots<F, H>,
        left: i64,
        following: impl Fn(u64) -> Option<(&'u Unit, u32)>,
    ) -> (Exit, u64, u64) {
        // The dispatcher's units are all made by this engine for `F`; `enter` checks those that it is given
        debug_assert_eq!(unit.engine, self.id, "a unit of another engine");
        debug_assert!(unit.fits::<F>(), "a unit made for another front end");
        let regions = F::regions(state, host);
        // Units of such a front end have the sizes in their code
        if let Some(sizes) = F::FIXED {
            crate::frame::check_fixed(&regions, sizes, F::REGIONS);
        }
        // The frame points to this reference, which is thin whether the host is sized or not
        let mut host: &mut H = host;
        let mut frame = RawFrame {
            state: std::ptr::from_mut(state).cast(),
            host: (&raw mut host).cast(),
            calls: slots.as_ptr(),
            left,
            budget: left,
            next: 0,
            moved: 0,
            contact: 0,
            note: 0,
            regions,
        };
        let (mut code, mut entry) = (unit.code, entry);
        let mut followed = 0;
        let stop = loop {
            // SAFETY: `code` is the start of a function that `compile` copied into this engine's heap, which is never given back while the
            // engine lives (`enter` checks the engine of a unit that it is given; the dispatcher's units, and those that `following` gives,
            // are all its engine's), and
            // which has the signature `Code`. The frame lives on this stack for the whole call, and so does the
            // reference to the host that it points to; its state and host come from the `&mut` given here, which are not used until the
            // last unit returned (only the trampolines of `slots`, which were made
            // for `F` and `H`, make references from them while compiled code waits; `following` has neither). Compiled code reaches memory
            // only through the frame, by
            // `Emit`'s checked offsets and masked regions, and calls only entries below the number that `Emit::call` checked against
            // `F::CALL_COUNT`, which `slots` has, for the state, regions and calls of `F` (`Unit::fits`); that is the contract of `Emit`,
            // which the crate's docs state. The regions stay good from one unit to the next, as only a trampoline can move them, and it
            // makes them again.
            let stop = unsafe {
                let code: Code = std::mem::transmute::<*const u8, Code>(code);
                code(&raw mut frame, entry)
            };
            if stop == Stop::Leave as u32
                && frame.note == 0
                && frame.left > 0
                && let Some((unit, at)) = following(frame.next)
            {
                debug_assert_eq!(unit.engine, self.id, "a unit of another engine");
                debug_assert!(unit.fits::<F>(), "a unit made for another front end");
                (code, entry) = (unit.code, at);
                followed += 1;
                continue;
            }
            break stop;
        };
        let stop = Stop::from_u32(stop).expect("a unit returned no stop");
        let cycles = u64::try_from(left - frame.left - frame.moved).unwrap_or(0);
        let moved = u64::try_from(frame.moved).unwrap_or(0);
        (Exit { stop, next: frame.next, cycles, note: frame.note }, moved, followed)
    }
}
