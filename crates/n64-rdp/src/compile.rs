//! Compiles shaders ahead of their first use, on threads of their own. This is n64emu's own code, and is not ported.
//!
//! **A shader's result does not depend on who compiled it or when:** while a specialized rasterizer compiles in the background, the
//! precompiled ubershader for the same scale runs in its place and produces bit-exact identical output. So nothing here can change
//! a byte of RDRAM or of a picture.
//!
//! The list of what a game used ([`list`] and [`parse`]) lets a front end keep it between runs. It is only a hint: what is in it is
//! compiled, and nothing else is done with it. Entries that this build does not know are skipped.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::batch::{
    GROUP, PRIMITIVES, S_CONSTANTS, S_UPSCALING_SHIFT, SIZE, STATIC_STATES, TILE, TILE_INSTANCES,
};
use crate::vi::{EXTRACT_STATUS_MASK, Stage};
use crate::vulkan::Pipeline;
use crate::{Error, Gpu, shaders};

/// One shader with its constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Shader {
    Load,
    SpanSetup,
    /// With how many squares it can take.
    Binning(u32),
    ClearCounts,
    /// The state of [`crate::batch`]'s rasterizer: combiner, flags, dither, size and format.
    Rasterizer([u32; 8]),
    /// Unspecialized rasterizer ubershader for scale `1 << log2`: reads flags, dither, combiner inputs,
    /// and tile format/size dynamically from storage buffers, with bit-exact output matching [`Shader::Rasterizer`].
    RasterizerUber(u32),
    /// Color format, color and depth at one address, and pass.
    Blender(u32, bool, u32),
    Vi(Stage),
    /// The same for the upscaled picture, by the power of two of its scale.
    ScaledSpanSetup(u32),
    ScaledBinning(u32),
    /// Color format, color and depth at one address, and the power of two.
    ScaledBlender(u32, bool, u32),
    /// The power of two, and what it does: 0 before a batch or a picture, 1 after a batch.
    UpscaleSync(u32, u32),
    /// The VI's status, and the power of two.
    ScaledExtract(u32, u32),
}

impl Shader {
    /// Whether this shader is recorded in [`crate::Rdp::shader_list`] for future precompilation.
    fn is_recorded(self) -> bool {
        matches!(
            self,
            Shader::Rasterizer(_)
                | Shader::Blender(..)
                | Shader::Vi(_)
                | Shader::ScaledSpanSetup(_)
                | Shader::ScaledBinning(_)
                | Shader::ScaledBlender(..)
                | Shader::UpscaleSync(..)
                | Shader::ScaledExtract(..)
        )
    }

    /// Whether this is a specialized rasterizer for an upscaled target (`scale > 1`).
    fn is_scaled_rasterizer(self) -> bool {
        matches!(self, Shader::Rasterizer(state) if ((state[4] >> S_UPSCALING_SHIFT) & 3) != 0)
    }
}

/// How many squares of work an upscaled batch has room for. More than that only spoils the upscaled picture.
pub(crate) fn scaled_instances(log2: u32) -> usize {
    TILE_INSTANCES << (2 * log2).min(3)
}

/// Essential 1x passes needed immediately for frame 1: the 1x ubershader (`RasterizerUber(0)`),
/// core draw passes, and the primary 16-bit AA + dither filter VI pipeline.
pub(crate) fn always_core() -> Vec<Shader> {
    let fill = Shader::Rasterizer([0, 0, 0, 0, 0x1000, 0, 0, 0]);
    vec![
        Shader::ClearCounts,
        Shader::RasterizerUber(0),
        Shader::SpanSetup,
        Shader::Binning(TILE_INSTANCES as u32),
        Shader::Load,
        Shader::Blender(2, false, 0),
        Shader::Blender(2, true, 0),
        fill,
        // Primary 16-bit AA + dither filter VI pipeline (SM64, OoT, etc.).
        Shader::Vi(Stage::Extract { status: 0x2_0002 }),
        Shader::Vi(Stage::Fetch { status: 0x3_0000, bug: false }),
        Shader::Vi(Stage::Divot { bug: false }),
        Shader::Vi(Stage::Scale { status: 0x6_0004, bug: false }),
    ]
}

/// Speculative 1x fallback passes (32-bit framebuffer and uncommon VI mode combinations) compiled
/// only after core passes, active frame shaders, and any preloaded shader list finish.
pub(crate) fn always_speculative() -> Vec<Shader> {
    vec![
        Shader::Blender(4, false, 0),
        // Common additional 1x VI modes (fetch bug, 32-bit, no-AA/point, gamma on/off).
        Shader::Vi(Stage::Divot { bug: true }),
        Shader::Vi(Stage::Extract { status: 0x0_0002 }),
        Shader::Vi(Stage::Extract { status: 0x2_0003 }),
        Shader::Vi(Stage::Extract { status: 0x0_0003 }),
        Shader::Vi(Stage::Fetch { status: 0x3_0000, bug: true }),
        Shader::Vi(Stage::Fetch { status: 0x2_0000, bug: false }),
        Shader::Vi(Stage::Fetch { status: 0x2_0000, bug: true }),
        Shader::Vi(Stage::Fetch { status: 0x0_0000, bug: false }),
        Shader::Vi(Stage::Fetch { status: 0x0_0000, bug: true }),
        Shader::Vi(Stage::Scale { status: 0x6_0004, bug: true }),
        Shader::Vi(Stage::Scale { status: 0x6_0000, bug: false }),
        Shader::Vi(Stage::Scale { status: 0x6_0000, bug: true }),
        Shader::Vi(Stage::Scale { status: 0x6_000C, bug: false }),
        Shader::Vi(Stage::Scale { status: 0x4_0004, bug: false }),
        Shader::Vi(Stage::Scale { status: 0x4_0004, bug: true }),
        Shader::Vi(Stage::Scale { status: 0x4_0000, bug: false }),
        Shader::Vi(Stage::Scale { status: 0x4_0000, bug: true }),
        Shader::Vi(Stage::Scale { status: 0x0_0000, bug: false }),
    ]
}

/// Essential upscaled passes at `1 << log2`, compiled at highest priority as soon as
/// [`crate::Rdp::set_render_scale`] turns upscaling on.
pub(crate) fn always_scaled_core(log2: u32) -> Vec<Shader> {
    let fill = Shader::Rasterizer([0, 0, 0, 0, 0x1000 | log2 << S_UPSCALING_SHIFT, 0, 0, 0]);
    vec![
        Shader::RasterizerUber(log2),
        Shader::UpscaleSync(log2, 0),
        Shader::UpscaleSync(log2, 1),
        Shader::ScaledSpanSetup(log2),
        Shader::ScaledBinning(log2),
        Shader::ScaledBlender(2, false, log2),
        Shader::ScaledBlender(2, true, log2),
        fill,
        Shader::ScaledExtract(0x2_0002, log2),
    ]
}

/// Less-common upscaled passes at `1 << log2` (32-bit blender and alternate extract modes),
/// queued at speculative priority so they do not delay active scaled rasterizers.
pub(crate) fn always_scaled_speculative(log2: u32) -> Vec<Shader> {
    vec![
        Shader::ScaledBlender(4, false, log2),
        Shader::ScaledExtract(0x0_0002, log2),
        Shader::ScaledExtract(0x2_0003, log2),
        Shader::ScaledExtract(0x0_0003, log2),
    ]
}

/// Makes the pipeline of a shader. `size` is RDRAM's size.
pub(crate) fn build(gpu: &Gpu, size: u32, shader: Shader) -> Result<Arc<Pipeline>, Error> {
    let small = gpu.small_types();
    match shader {
        Shader::Load => {
            Pipeline::new(gpu, shaders::TMEM_UPDATE, &[3, 1], 4, &[(0, GROUP as u32), (1, size)])
        }
        Shader::SpanSetup => {
            Pipeline::new(gpu, shaders::SPAN_SETUP, &[4, 1], 0, &[(0, GROUP as u32), (1, 0)])
        }
        Shader::Binning(limit) => {
            let code = if small { shaders::TILE_BINNING_1 } else { shaders::TILE_BINNING_0 };
            let constants = [
                (1, TILE as u32),
                (2, TILE as u32),
                (3, PRIMITIVES as u32),
                (4, SIZE as u32),
                (5, TILE_INSTANCES as u32),
                (6, 1),
                (7, limit.min(TILE_INSTANCES as u32)),
                (8, STATIC_STATES as u32),
            ];
            Pipeline::new(gpu, code, &[8], 12, &constants)
        }
        Shader::ClearCounts => {
            Pipeline::new(gpu, shaders::CLEAR_INDIRECT, &[1], 0, &[(0, GROUP as u32)])
        }
        Shader::Rasterizer(state) => {
            let [rgb0, alpha0, rgb1, alpha1, flags, dither, size, format] = state;
            let code = if small { shaders::RASTERIZER_1 } else { shaders::RASTERIZER_0 };
            let constants = [
                (0, TILE as u32),
                (1, TILE as u32),
                (2, flags | S_CONSTANTS),
                (3, rgb0),
                (4, alpha0),
                (5, rgb1),
                (6, alpha1),
                (7, dither | size << 8 | format << 16),
            ];
            Pipeline::new(gpu, code, &[13, 1, 1], 0, &constants)
        }
        Shader::RasterizerUber(log2) => {
            let code = if small { shaders::RASTERIZER_1 } else { shaders::RASTERIZER_0 };
            // Only `SCALING_LOG2` (bits 26..=27 of `STATIC_STATE_FLAGS`) is compile-time static in `shading.h`;
            // clearing `S_CONSTANTS` (bit 30) and `S_STATIC_FORMAT` (bit 29) makes every other flag, dither mode,
            // combiner input, and tile format/size read dynamically from `StaticRasterStateBuffer` and `TileInfoBuffer`.
            let constants = [
                (0, TILE as u32),
                (1, TILE as u32),
                (2, (log2 & 3) << S_UPSCALING_SHIFT),
                (3, 0),
                (4, 0),
                (5, 0),
                (6, 0),
                (7, 0),
            ];
            Pipeline::new(gpu, code, &[13, 1, 1], 0, &constants)
        }
        Shader::Blender(format, same, pass) => {
            let code = if small { shaders::DEPTH_BLEND_1 } else { shaders::DEPTH_BLEND_0 };
            let constants = [
                (0, size),
                (1, format),
                (2, u32::from(same)),
                (3, TILE as u32),
                (4, TILE as u32),
                (5, PRIMITIVES as u32),
                (6, SIZE as u32),
                (7, 0),
                (8, pass),
            ];
            Pipeline::new(gpu, code, &[10, 13, 1], 20, &constants)
        }
        Shader::Vi(stage) => crate::vi::build(gpu, size, stage),
        Shader::ScaledSpanSetup(log2) => Pipeline::new(
            gpu,
            shaders::SPAN_SETUP,
            &[4, 1],
            0,
            &[(0, (GROUP as u32) << log2), (1, log2)],
        ),
        Shader::ScaledBinning(log2) => {
            let code = if small { shaders::TILE_BINNING_1 } else { shaders::TILE_BINNING_0 };
            let instances = scaled_instances(log2) as u32;
            let constants = [
                (1, TILE as u32),
                (2, TILE as u32),
                (3, PRIMITIVES as u32),
                (4, (SIZE as u32) << log2),
                (5, instances),
                (6, 1 << log2),
                (7, instances),
                (8, STATIC_STATES as u32),
            ];
            Pipeline::new(gpu, code, &[8], 12, &constants)
        }
        Shader::ScaledBlender(format, same, log2) => {
            let code = if small { shaders::DEPTH_BLEND_1 } else { shaders::DEPTH_BLEND_0 };
            let constants = [
                (0, size),
                (1, format),
                (2, u32::from(same)),
                (3, TILE as u32),
                (4, TILE as u32),
                (5, PRIMITIVES as u32),
                (6, (SIZE as u32) << log2),
                (7, log2 << 1),
                (8, 0),
            ];
            Pipeline::new(gpu, code, &[10, 13, 1], 20, &constants)
        }
        Shader::UpscaleSync(log2, mode) => Pipeline::new(
            gpu,
            shaders::UPSCALE_SYNC,
            &[6],
            8,
            &[(0, size), (1, 1 << (2 * log2)), (2, mode)],
        ),
        Shader::ScaledExtract(status, log2) => Pipeline::new(
            gpu,
            shaders::EXTRACT_VRAM,
            &[3],
            24,
            &[(0, size), (1, status), (2, log2)],
        ),
    }
}

/// Compilation priority tiers, drained in ascending order by background workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    /// Core startup passes and ubershaders needed immediately for frame 1.
    Core = 0,
    /// Specialized scaled (`scale > 1`) rasterizers actively drawn right now (4x–16x pixel payoff).
    ActiveScaled = 1,
    /// Specialized 1x rasterizers actively drawn right now.
    Active = 2,
    /// Game-specific shaders from [`crate::Rdp::compile_ahead`] (scaled rasterizers before 1x).
    Preload = 3,
    /// Speculative fallback VI and 32-bit/alternate modes compiled only after higher-priority work.
    Speculative = 4,
}

impl Priority {
    const COUNT: usize = 5;
}

enum Slot {
    /// Waiting for a thread in `State::queues[priority]`.
    Queued(Priority),
    /// Somebody compiles it now.
    Running,
    Done(Result<Arc<Pipeline>, Error>),
}

#[derive(Default)]
struct State {
    slots: HashMap<Shader, Slot>,
    queues: [VecDeque<Shader>; Priority::COUNT],
    /// What [`Compiler::get`] or [`Compiler::try_get_or_queue`] was asked for, in the order of the first time.
    /// The list for a front end.
    used: Vec<Shader>,
    used_set: HashSet<Shader>,
    threads: Vec<std::thread::JoinHandle<()>>,
    stop: bool,
}

impl State {
    fn record_used(&mut self, shader: Shader) {
        if shader.is_recorded() && self.used_set.insert(shader) {
            self.used.push(shader);
        }
    }

    fn queued_len(&self) -> usize {
        self.queues.iter().map(VecDeque::len).sum()
    }

    fn pop_next(&mut self) -> Option<Shader> {
        self.queues.iter_mut().find_map(VecDeque::pop_front)
    }

    /// Enqueues `shader` at `priority` (back of that tier), or promotes it if it is currently queued
    /// at a lower priority. Returns `true` if `shader` was newly added or moved.
    fn enqueue_or_promote(&mut self, shader: Shader, priority: Priority) -> bool {
        match self.slots.entry(shader) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Slot::Queued(priority));
                self.queues[priority as usize].push_back(shader);
                true
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => match *slot.get() {
                Slot::Queued(current) if priority < current => {
                    self.queues[current as usize].retain(|queued| *queued != shader);
                    slot.insert(Slot::Queued(priority));
                    self.queues[priority as usize].push_back(shader);
                    true
                }
                _ => false,
            },
        }
    }

    /// Enqueues `shaders` at the front of `priority` (preserving their order), promoting any that
    /// were already queued at the same or lower priority.
    fn enqueue_front(&mut self, shaders: impl IntoIterator<Item = Shader>, priority: Priority) {
        let mut prioritized = Vec::new();
        for shader in shaders {
            if prioritized.contains(&shader) {
                continue;
            }
            match self.slots.entry(shader) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(Slot::Queued(priority));
                    prioritized.push(shader);
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => match *slot.get() {
                    Slot::Queued(current) if priority <= current => {
                        self.queues[current as usize].retain(|queued| *queued != shader);
                        slot.insert(Slot::Queued(priority));
                        prioritized.push(shader);
                    }
                    _ => {}
                },
            }
        }
        let queue = &mut self.queues[priority as usize];
        for shader in prioritized.into_iter().rev() {
            queue.push_front(shader);
        }
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Nothing under the lock can stop halfway: a panic while it is held leaves a state that is still whole.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Compiles `shader`, which this caller marked as running, and says that it is done.
    fn compile(&self, gpu: &Gpu, size: u32, shader: Shader) -> Result<Arc<Pipeline>, Error> {
        let made = build(gpu, size, shader);
        self.lock().slots.insert(shader, Slot::Done(made.clone()));
        self.changed.notify_all();
        made
    }
}

/// Shaders, compiled by whoever needs them first or by threads ahead of time. Dropping it waits for what the threads compile now: they have the
/// device, and a front end can close its own right after.
pub(crate) struct Compiler {
    gpu: Gpu,
    size: u32,
    shared: Arc<Shared>,
    most_threads: usize,
}

impl Drop for Compiler {
    fn drop(&mut self) {
        let threads = {
            let mut state = self.shared.lock();
            state.stop = true;
            std::mem::take(&mut state.threads)
        };
        self.shared.changed.notify_all();
        for thread in threads {
            // A thread that panicked has let go of the device too.
            let _ = thread.join();
        }
    }
}

impl Compiler {
    pub(crate) fn new(gpu: &Gpu, size: u32) -> Compiler {
        // Half the logical cores (clamped to 2..=6) so shader compilation runs well in parallel
        // while leaving room for emulation and driver threads.
        let most_threads =
            std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 6));
        Compiler {
            gpu: gpu.clone(),
            size,
            shared: Arc::new(Shared { state: Mutex::default(), changed: Condvar::new() }),
            most_threads,
        }
    }

    fn spawn_workers(&self, state: &mut State) {
        let wanted = state.queued_len().min(self.most_threads);
        while state.threads.len() < wanted {
            let (shared, gpu, size) = (self.shared.clone(), self.gpu.clone(), self.size);
            let started = std::thread::Builder::new()
                .name("n64-rdp shaders".into())
                .spawn(move || work(&shared, &gpu, size));
            // Without a thread, each shader is compiled when it is needed, as before.
            let Ok(thread) = started else { break };
            state.threads.push(thread);
        }
    }

    fn queue_at(&self, shaders: impl IntoIterator<Item = Shader>, priority: Priority) {
        let mut state = self.shared.lock();
        for shader in shaders {
            state.enqueue_or_promote(shader, priority);
        }
        self.spawn_workers(&mut state);
        drop(state);
        self.shared.changed.notify_all();
    }

    /// Queues core startup passes at highest priority.
    pub(crate) fn ahead_core(&self, shaders: impl IntoIterator<Item = Shader>) {
        self.queue_at(shaders, Priority::Core);
    }

    /// Places core passes (e.g. `always_scaled_core`) at the very front of the core queue,
    /// preserving their order so ubershaders and scaled fixed passes compile immediately.
    pub(crate) fn ahead_core_front(&self, shaders: impl IntoIterator<Item = Shader>) {
        let mut state = self.shared.lock();
        state.enqueue_front(shaders, Priority::Core);
        self.spawn_workers(&mut state);
        drop(state);
        self.shared.changed.notify_all();
    }

    /// Queues speculative fallback shaders compiled only after core, active, and preloaded work.
    pub(crate) fn ahead_speculative(&self, shaders: impl IntoIterator<Item = Shader>) {
        self.queue_at(shaders, Priority::Speculative);
    }

    /// Has these compiled by threads at preload priority, those that are not there or on their way.
    pub(crate) fn ahead(&self, shaders: impl IntoIterator<Item = Shader>) {
        self.queue_at(shaders, Priority::Preload);
    }

    /// Preloads a game's shader list ahead of speculative startup shaders, prioritizing scaled
    /// rasterizers and fixed passes before 1x rasterizers (since upscaled rasterizers shade 4x–16x
    /// more pixels per batch).
    pub(crate) fn preload(&self, shaders: Vec<Shader>) {
        let mut high = Vec::new();
        let mut raster_1x = Vec::new();
        for shader in shaders {
            if matches!(shader, Shader::Rasterizer(_)) && !shader.is_scaled_rasterizer() {
                raster_1x.push(shader);
            } else {
                high.push(shader);
            }
        }
        self.queue_at(high.into_iter().chain(raster_1x), Priority::Preload);
    }

    /// Non-blocking lookup for `shader`: returns `Some` if it has already finished compiling,
    /// or queues/promotes it into the active tier (scaled rasterizers ahead of 1x) without waiting.
    pub(crate) fn try_get_or_queue(&self, shader: Shader) -> Option<Result<Arc<Pipeline>, Error>> {
        let mut state = self.shared.lock();
        state.record_used(shader);
        let priority =
            if shader.is_scaled_rasterizer() { Priority::ActiveScaled } else { Priority::Active };
        match state.slots.get(&shader) {
            Some(Slot::Done(made)) => Some(made.clone()),
            Some(Slot::Running) => None,
            Some(Slot::Queued(current)) if *current <= priority => None,
            Some(Slot::Queued(_)) | None => {
                state.enqueue_or_promote(shader, priority);
                self.spawn_workers(&mut state);
                drop(state);
                self.shared.changed.notify_all();
                None
            }
        }
    }

    /// The pipeline of `shader`: compiled here, or waited for if a thread compiles it now.
    pub(crate) fn get(&self, shader: Shader) -> Result<Arc<Pipeline>, Error> {
        let mut state = self.shared.lock();
        state.record_used(shader);
        loop {
            match state.slots.get(&shader) {
                Some(Slot::Done(made)) => return made.clone(),
                Some(Slot::Running) => {
                    state = self.shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
                Some(Slot::Queued(priority)) => {
                    let priority = *priority;
                    state.queues[priority as usize].retain(|queued| *queued != shader);
                    state.slots.insert(shader, Slot::Running);
                    drop(state);
                    return self.shared.compile(&self.gpu, self.size, shader);
                }
                None => {
                    state.slots.insert(shader, Slot::Running);
                    drop(state);
                    return self.shared.compile(&self.gpu, self.size, shader);
                }
            }
        }
    }

    /// The shaders that were used, as [`list`] has them.
    pub(crate) fn used(&self) -> Vec<Shader> {
        self.shared.lock().used.clone()
    }
}

/// What a thread does: compile what is queued, until the compiler is dropped.
fn work(shared: &Shared, gpu: &Gpu, size: u32) {
    let mut state = shared.lock();
    loop {
        if state.stop {
            return;
        }
        let Some(shader) = state.pop_next() else {
            state = shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        state.slots.insert(shader, Slot::Running);
        drop(state);
        // An error stays in the slot, and whoever needs this shader gets it. Nobody else does.
        let _ = shared.compile(gpu, size, shader);
        state = shared.lock();
    }
}

/// How a list starts, with its version.
const MAGIC: &[u8; 12] = b"n64-rdp sh 1";

/// Shaders as bytes, for a front end to keep: [`MAGIC`], then 36 bytes for each: a kind and 8 numbers, little-endian.
/// Kinds 4..=8 extend version 1 compatibly (older builds skip unknown kinds).
pub(crate) fn list(shaders: &[Shader]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for shader in shaders {
        let words: [u32; 9] = match *shader {
            Shader::Rasterizer(s) => [1, s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]],
            Shader::Blender(format, same, pass) => {
                [2, format, u32::from(same), pass, 0, 0, 0, 0, 0]
            }
            Shader::Vi(stage) => {
                let (kind, status, bug) = stage.parts();
                [3, kind, status, u32::from(bug), 0, 0, 0, 0, 0]
            }
            Shader::ScaledSpanSetup(log2) => [4, log2, 0, 0, 0, 0, 0, 0, 0],
            Shader::ScaledBinning(log2) => [5, log2, 0, 0, 0, 0, 0, 0, 0],
            Shader::ScaledBlender(format, same, log2) => {
                [6, format, u32::from(same), log2, 0, 0, 0, 0, 0]
            }
            Shader::UpscaleSync(log2, mode) => [7, log2, mode, 0, 0, 0, 0, 0, 0],
            Shader::ScaledExtract(status, log2) => [8, status, log2, 0, 0, 0, 0, 0, 0],
            _ => continue,
        };
        out.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    }
    out
}

/// The other way round. Anything that is not such a list gives nothing, and entries that cannot be made are skipped.
pub(crate) fn parse(bytes: &[u8]) -> Vec<Shader> {
    let Some(rest) = bytes.strip_prefix(MAGIC) else { return Vec::new() };
    let words = |entry: &[u8]| -> [u32; 9] {
        std::array::from_fn(|i| {
            u32::from_le_bytes([entry[i * 4], entry[i * 4 + 1], entry[i * 4 + 2], entry[i * 4 + 3]])
        })
    };
    rest.as_chunks::<36>()
        .0
        .iter()
        .filter_map(|entry| {
            let w = words(entry);
            match w[0] {
                1 => Some(Shader::Rasterizer([w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8]])),
                2 if w[1] < 5 && w[2] < 2 && w[3] < 3 => {
                    Some(Shader::Blender(w[1], w[2] == 1, w[3]))
                }
                3 if w[3] < 2 => Stage::from_parts(w[1], w[2], w[3] == 1).map(Shader::Vi),
                4 if matches!(w[1], 1 | 2) => Some(Shader::ScaledSpanSetup(w[1])),
                5 if matches!(w[1], 1 | 2) => Some(Shader::ScaledBinning(w[1])),
                6 if w[1] < 5 && w[2] < 2 && matches!(w[3], 1 | 2) => {
                    Some(Shader::ScaledBlender(w[1], w[2] == 1, w[3]))
                }
                7 if matches!(w[1], 1 | 2) && w[2] < 2 => Some(Shader::UpscaleSync(w[1], w[2])),
                8 if matches!(w[2], 1 | 2) => {
                    Some(Shader::ScaledExtract(w[1] & EXTRACT_STATUS_MASK, w[2]))
                }
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_gives_back_the_shaders_that_it_was_made_of_and_skips_what_it_does_not_know() {
        let shaders = vec![
            Shader::Rasterizer([1, 2, 3, 4, 5, 6, 7, 8]),
            Shader::Blender(2, true, 1),
            Shader::Vi(Stage::Scale { status: 0x60004, bug: true }),
            Shader::Vi(Stage::Divot { bug: false }),
            Shader::ScaledSpanSetup(1),
            Shader::ScaledBinning(2),
            Shader::ScaledBlender(2, false, 1),
            Shader::UpscaleSync(1, 0),
            Shader::UpscaleSync(2, 1),
            Shader::ScaledExtract(0x2_0002, 1),
        ];
        let mut bytes = list(&shaders);
        assert_eq!(parse(&bytes), shaders);
        // An unknown kind, invalid entries (bad format/scale/mode), and a piece that is cut off.
        bytes.extend([9u32, 0, 0, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend([2u32, 7, 0, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend([4u32, 3, 0, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend([6u32, 2, 0, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend([7u32, 1, 2, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend([8u32, 0, 5, 0, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend([1, 2, 3]);
        assert_eq!(parse(&bytes), shaders);
        assert_eq!(parse(b"something else"), []);
        assert_eq!(parse(&[]), []);
    }

    #[test]
    fn always_and_always_scaled_include_ubershaders_and_fixed_passes() {
        let base_core = always_core();
        let base_spec = always_speculative();
        assert!(base_core.contains(&Shader::RasterizerUber(0)));
        assert!(base_core.contains(&Shader::ClearCounts));
        assert!(base_core.contains(&Shader::SpanSetup));
        assert!(base_core.contains(&Shader::Load));
        assert!(base_core.contains(&Shader::Vi(Stage::Divot { bug: false })));
        assert!(base_spec.contains(&Shader::Vi(Stage::Divot { bug: true })));
        // Ubershaders are always precompiled and never serialized into `shader_list`.
        assert!(!Shader::RasterizerUber(0).is_recorded());
        assert_eq!(parse(&list(&[Shader::RasterizerUber(0), Shader::RasterizerUber(1)])), []);

        for log2 in [1, 2] {
            let scaled_core = always_scaled_core(log2);
            let scaled_spec = always_scaled_speculative(log2);
            assert_eq!(scaled_core[0], Shader::RasterizerUber(log2));
            assert!(scaled_core.contains(&Shader::UpscaleSync(log2, 0)));
            assert!(scaled_core.contains(&Shader::UpscaleSync(log2, 1)));
            assert!(scaled_core.contains(&Shader::ScaledSpanSetup(log2)));
            assert!(scaled_core.contains(&Shader::ScaledBinning(log2)));
            assert!(scaled_core.contains(&Shader::ScaledBlender(2, false, log2)));
            assert!(scaled_core.contains(&Shader::ScaledBlender(2, true, log2)));
            assert!(scaled_core.contains(&Shader::ScaledExtract(0x2_0002, log2)));
            assert!(scaled_spec.contains(&Shader::ScaledBlender(4, false, log2)));
        }
    }

    #[test]
    fn priority_queue_promotes_active_scaled_and_preloaded_shaders_ahead_of_speculative() {
        let mut state = State::default();
        let core_1x = Shader::SpanSetup;
        let core_2x = Shader::RasterizerUber(1);
        let spec_vi = Shader::Vi(Stage::Divot { bug: true });
        let r1x_a = Shader::Rasterizer([1, 0, 0, 0, 0, 0, 0, 0]);
        let r1x_b = Shader::Rasterizer([2, 0, 0, 0, 0, 0, 0, 0]);
        let r2x_a = Shader::Rasterizer([1, 0, 0, 0, 1 << S_UPSCALING_SHIFT, 0, 0, 0]);
        let r2x_b = Shader::Rasterizer([2, 0, 0, 0, 1 << S_UPSCALING_SHIFT, 0, 0, 0]);

        // Startup queues core + speculative; set_render_scale pushes scaled core to front of Core.
        assert!(state.enqueue_or_promote(core_1x, Priority::Core));
        assert!(state.enqueue_or_promote(spec_vi, Priority::Speculative));
        state.enqueue_front([core_2x], Priority::Core);

        // Preload queues game shaders into Preload (including promoting a speculative VI shader).
        for shader in [r2x_a, r2x_b, spec_vi, r1x_a, r1x_b] {
            state.enqueue_or_promote(shader, Priority::Preload);
        }

        // Active frame promotes r1x_b to Active and r2x_b to ActiveScaled (even though already queued!).
        assert!(state.enqueue_or_promote(r1x_b, Priority::Active));
        assert!(state.enqueue_or_promote(r2x_b, Priority::ActiveScaled));
        // Repeated promotion at the same priority is a no-op.
        assert!(!state.enqueue_or_promote(r2x_b, Priority::ActiveScaled));

        let mut drained = Vec::new();
        while let Some(shader) = state.pop_next() {
            drained.push(shader);
        }
        assert_eq!(drained, vec![core_2x, core_1x, r2x_b, r1x_b, r2x_a, spec_vi, r1x_a]);
    }
}
