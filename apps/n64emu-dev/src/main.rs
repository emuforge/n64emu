//! **Runs n64emu's core for developers, and prints only numbers and states.**
//!
//! ```text
//! n64emu-dev [options] GAME
//! ```
//!
//! `GAME` is a file (`.z64`, `.n64` or `.v64`, also in a ZIP, read as the app reads it), `-` for standard input, or `program:NAME` for one of the core's own test programs (`end-boot`, `rsp-rounds`,
//! `rdram-registers`, and `rdram-steps-08` and `rdram-steps-04`, the RDRAM page's steps with Delay at 08 or at 04, and `rdram-steps-normal`, the same with Delay at 08
//! and the writes to all chips in the MI's normal mode).
//!
//! | Option | What it does |
//! |---|---|
//! | `--frames N` | runs at most so many frames (600) |
//! | `--seconds S` | and at most so many seconds of the computer's time (60) |
//! | `--region R`, `--memory M`, `--save S`, `--cic C` | the settings of the same names, by the ids of their values |
//! | `--unknown-cop0 N=VALUE` | a value for COP0's register N at the start of the boot code, in place of the processor's own after a cold reset. For the same search |
//! | `--unknown-imem OFFSET=WORD`, `--unknown-dmem OFFSET=WORD` | a word of our own choice for IMEM at the start of the boot code, or for DMEM below 40h, in place of 0. `OFFSET` is from the start of that memory, and a multiple of 4. It is for finding out whether a boot code's path depends on what is there, and never a setting for players. It puts in values, and prints none |
//! | `--memory-hash START+LENGTH` | at the end, prints the hash of that part of RDRAM (`memory_hash start … bytes … hash …`), for comparing it with the hash of something else, such as a part of the ROM that a DMA should have copied. Only the hash |
//! | `--unknown-register N=VALUE` | a value for a processor register at the start of the boot code that no source gives. It is for the search of what it has to be, and never a setting for players |
//! | `--gpu NAME` | the Vulkan device of the RDP, by its name or a part of it that only one device has. Without it, a device of the CPU type (llvmpipe) |
//! | `--hashes` | prints the hashes of the memory, the sound, the state and the picture, with the picture's size, after each frame |
//! | `--accesses N` | prints the first N accesses of the processor before the game ends its boot, to devices, the PIF and RDRAM's registers: the time, the address, the size, whether it is a write, and for RDRAM which chip the model chose (`chip 0`, `chip all`, `chip none`). For RDRAM's registers, also which register the model reaches (`register Delay`), and the MI's modes then (`modes repeat+upper`) |
//! | `--press FRAME:BUTTON` | holds a button (an id of the core's `BUTTONS`, such as `start` or `a`) on the first controller for 5 frames from that frame, for a test program's menus. Each run without it presses nothing |
//! | `--stick FROM-TO:X,Y` | holds controller 1's analog stick at `(X, Y)` (`-127..=127`) for frames `FROM..=TO`, for reproducing gameplay bugs from a savestate |
//! | `--hold FROM-TO[/EVERY]:WHAT` | holds controller 1's buttons (`a`, or `a+z`), or its stick (`X,Y`), for frames `FROM..=TO`. With `/EVERY`, for 5 frames in each EVERY frames of them, to press a button again and again |
//! | `--inputs FILE` | the same from a file: `FROM-TO[/EVERY]:WHAT` in each line, and lines that start with `#` are notes |
//! | `--accesses-after N` | the same for the first N accesses after the boot ended, printed at the end as `after_boot_access` lines, to see where a game waits. With `--accesses-memory`, also those to RDRAM itself |
//! | `--accesses-memory` | the same list also has the accesses to RDRAM itself |
//! | `--registers-without-chip zero\|hang` | what a read of an RDRAM chip's register gives that no chip answers. `zero` is the default, from what the pages make likelier |
//! | `--late-writes own\|next` | where a write goes that an RDRAM chip takes late, as its Delay is still that after a reset: to the register at its address (`own`, the default), or to the next one (`next`) |
//! | `--chips` | prints the model's state of each RDRAM chip when the boot ends, or at the end: its id (bits 35 to 20 of its addresses, which is its MiB), whether it is on, whether it can be read, and how late it takes writes. No values of registers |
//! | `--ninth-bits odd-byte\|own-byte` | what a write that is not the RDP's puts in the ninth bits of the bytes that it stores: bit 0 of the second byte of their 16 bits (`odd-byte`, the default), or each byte's own bit 0, for both bytes of the 16 bits that it touches |
//! | `--odd-register-writes both\|zeros\|before` | what a write to an RDRAM register at 4 in its 8 bytes gives the chip in the MI's normal mode: the word (`both`, the default), zeros, or what the last such write had in that half |
//! | `--register-lines answer\|hang` | whether a read of a cache line in the range of RDRAM's registers is answered. `answer` is the default |
//! | `--calls` | counts how long the scheduler's calls into each part run, and prints at the end for each part with calls: `calls PART clock CLOCK calls N per_frame F mean_cycles M`, and `calls_by_length PART` with the calls in each power of two of cycles per call (`LOW:COUNT`, for LOW up to 2·LOW−1 cycles; `0:` is for none). CLOCK is `processor` (93.75 MHz) or `rcp` (62.5 MHz). It changes nothing that comes out (`docs/hw/scheduler.md`) |
//! | `--rsp-counts` | counts how often the RSP would stop the processor with each of its bounds, and prints it (slower) |
//! | `--rsp-spins` | estimates how many of the RSP's cycles are spent going around a loop with the same scalar registers, and how many of them while its DMA runs (slower) |
//! | `--exact-waits` | runs each step of the processor's loops that wait, and passes none. Only the speed may differ |
//! | `--quantum N` | **inexact:** the RSP stops the processor no earlier than N RCP cycles after the last stop or access, whatever its signals say, so that both run in longer pieces. Games run otherwise. For measuring what longer pieces could give |
//! | `--no-lead` | the RSP does not lead the processor up to its next call of the bus. Only the speed may differ |
//! | `--trace FROM-TO` | a hash of the RSP's calls, the processor's accesses and the events after each frame (`trace frame N count C hash H`), and for the RCP's cycles from FROM to before TO each of them as a line: its cycle, what it is, the place, a hash of its value, and the hash so far. No value |
//! | `--no-rsp-jit` | runs the RSP's interpreter alone. **The RSP's recompiler (`n64-rsp-jit`) is on by default,** and at the end the lines `rsp_jit` (its counters) and `rsp_accesses` (what the program accessed of the RSP's and the RDP's registers, and the RSP's cycles between its calls of the rest of the console) are printed; only the speed may differ. `--rsp-jit` is still taken, and changes nothing |
//! | `--rsp-jit-lockstep` | the same, and each block of compiled code is compared with the interpreter (much slower). A difference ends the run with `result rsp-jit-differs`, and a fault of the recompiler (such as a full code heap) with `result rsp-jit-failed` |
//! | `--no-rsp-jit` | runs the RSP's interpreter alone |
//! | `--cpu-hle`, `--rsp-hle`, `--hle` | enables the optional fast HLE CPU dynarec, RSP microcode HLE, or both |
//! | `--rdp-hle` | draws the scaled pictures (`--scale`, `--scaled-pictures`, `--screenshot-scaled`) with the GPU's triangle hardware. Memory, states and exact pictures are the same |
//! | `--rsp-hle-compare` | runs in LLE RSP while shadow-executing RSP HLE on each `OSTask` and reports per-task RDP and audio PCM divergences |
//! | `--gfx-probe FILE` | gives a game's own graphics microcode display lists of ours, and prints the RDP commands that come out (`n64_rsp_hle::probe` has the format). The game goes on without its picture |
//! | `--cpu-hle-lockstep` | compares every compiled fast HLE VR4300 block against the LLE interpreter (`result cpu-hle-differs` on the first mismatch; alias `--cpu-jit-lockstep`) |
//! | `--each-rsp-step` | stops the processor at each step of the RSP, as the exact way does. Only the speed may differ |
//! | `--state FILE` | starts from a savestate of the app (a slot's `.state` file), after the console was made with the other options. Frames and presses count from there |
//! | `--save-state FRAME:PATH` | after that frame, writes the core's state (not the app's file) to PATH, for `--state` |
//! | `--rcp-status` | at the end, the status bits of the RSP, the RDP and the MI: SP_STATUS, SP_SEMAPHORE, SP_DMA_BUSY, DPC_STATUS, MI_INTR and MI_INTR_MASK |
//! | `--isviewer` | IS-Viewer 64 in the cartridge's space (`docs/development.md`): what a program gives it is printed as lines that start with `isviewer `, with `?` for each byte that is not printable ASCII. **It prints what the program wrote: only for our test programs, never for games** |
//! | `--exceptions` | prints each exception that the processor takes before the boot ends: its cycle, its kind (Cause's ExcCode and its name), the vector, EPC (ErrorEPC for an NMI), BadVAddr for the exceptions of addresses and the TLB, whether it was in a delay slot, Cause's interrupt pins, and Status's IE, EXL, ERL and BEV, Cause's CE and Status's CU bits; and before them each change of Status (up to a thousand): its cycle, the address of the instruction and the new value. After a line `after_boot`, the same for the rest of the run, up to a thousand of each. The processor runs one instruction at a time then, which is slower and changes nothing else |
//! | `--compare ID=VALUE` | runs the game twice to where its boot code jumps to the game (the first instruction outside of the RSP's memories), once as the other options say and once with that setting changed (such as `own_start=always`), and prints only where the two differ: `differs NAME` for a register, `differs NAME START+LENGTH hash A B` for a range of a memory, a count for each memory, and in ranges of up to 64 bytes the addresses of the words that differ. **It never prints a value** of a register or a memory. Each run's line `entry` says whether it got there, at which cycle, and which chips' rule for the entry gives that address (`docs/hw/controllers-and-pif.md`) |
//! | `--compare-frames N` | with `--compare`, both runs then go on for N frames without input, and are compared again after a line `after_frames N` |
//! | `--own-start-wait CYCLES` | how many cycles our own start waits before the game begins, in place of its guess. `--compare` sets it for its second run to how long the first one took, unless it is given |
//! | `--own-start-try NAME=VALUE` | a part of our own start with another value, by its name (`n64_pif::boot::OwnStart::try_value`), to find what other chips' boot code leaves with `--compare` |
//! | `--screenshot FRAME:PATH` | writes the picture after that frame to a PNG file, for a person to look at. It is the only thing that shows the game's own output |
//! | `--scale 1\|2\|4` | draws everything a second time at that scale, as the RDP's extra beside the exact picture (`docs/hw/rdp.md`). Nothing exact changes |
//! | `--screenshot-scaled FRAME:PATH` | writes the picture at that scale after that frame to a PNG file, for a person to look at |
//! | `--pace HZ` | runs no more than that many frames a second, as an app does, by sleeping after a frame that was early (for measuring the GPU at the app's rate) |
//! | `--pictures` | makes the picture after each frame, as the app does (`--hashes` makes it too) |
//! | `--pictures-late` | makes the pictures of `--pictures` and `--hashes` one frame later, without waiting for the GPU (`Console::previous_picture`). `--hashes` prints each frame's line when its picture is there, so the lines are the same |
//! | `--rdp-waits` | counts, for each frame, how often the emulator waited for the GPU and why, with the host's time, and prints `rdp_wait` lines at the end |
//! | `--frame-times` | times each frame (core step and picture), and prints percentiles, counts over 16.67 ms and 33.33 ms, and the ten slowest frames |
//! | `--gpu-times` | measures the GPU's time in each of the RDP's passes with timestamps, and prints `gpu_pass NAME MS COUNT` at the end |
//! | `--scaled-pictures` | makes the picture at that scale after each frame, to time it |
//! | `--hot PATH` | the hot code of the recompilers ([`Console::hot_code`]): read before the first frame if the file is there (`hot read BYTES` or `hot unreadable`), and written at the end (`hot written BYTES`, or `hot not_written` and why). With `--no-rsp-jit`, it writes back what it read |
//! | `--shader-list PATH` | compiles the RDP's shaders in that file ahead, if it is there, and writes the list of those that the run used to it at the end |
//! | `--entry` | runs to that place first, prints its `entry` line, and goes on from there |
//! | `--registers` | for each register that no source gives, runs the boot with two values, and prints the first access that is not the same (time, address and size). Then the same for COP0's registers, each against the processor's own value after a cold reset |
//!
//! **It never prints a value that was read or written,** nor anything of IMEM, DMEM, the game's code or data: the core's [`Probe`] does
//! not keep values, and this program prints only counts, times, addresses, sizes and hashes. Hashes are 64-bit FNV-1a, which cannot be
//! turned back into what they were made from in any useful way.
//!
//! Before the boot ends, it also notes the processor's accesses, and prints `imem reads N writes M first_reads … first_writes …`: how many
//! different addresses of IMEM were read and written, and the first 16 of each. Only addresses. Then `unknown_memory_reads N first …`: the
//! words of IMEM and of DMEM below 40h, whose contents at the start are not known, that were read before anything wrote them. On the console,
//! IMEM has the maker's own boot program (IPL2) then, which n64emu does not have.
//!
//! At the end, `processor_place` is the address of the processor's next instruction. The last line is `result` with why it ended: `frames`, `seconds`, `error` and what it was, or `game`, `save` or `graphics` when it could not start.

use std::{
    io::Read,
    process::ExitCode,
    time::{Duration, Instant},
};

use n64emu_core::{
    Chip, Console, Options, Pad, Picture, Probe, SETTINGS, StartError,
    programs::{
        end_boot, file, rdram_registers_first, rdram_steps, rdram_steps_normal, rsp_rounds,
    },
};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

/// Buttons or a place of the stick, held for a range of frames.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    from: u64,
    to: u64,
    /// 0: for the whole range. Else for [`PRESS`] frames in each `every` of it.
    every: u64,
    buttons: u16,
    stick: Option<(i8, i8)>,
}

/// How many frames a press lasts.
const PRESS: u64 = 5;

impl Held {
    /// `FROM-TO[/EVERY]:WHAT`, where WHAT is `a`, `a+z` or `X,Y`.
    fn parse(text: &str) -> Result<Self, String> {
        let form = || format!("FROM-TO[/EVERY]:BUTTONS or :X,Y, not {text}");
        let (range, what) = text.split_once(':').ok_or_else(form)?;
        let (range, every) = match range.split_once('/') {
            Some((range, every)) => (range, number(every)?),
            None => (range, 0),
        };
        let (from, to) = range.split_once('-').ok_or_else(form)?;
        let mut held =
            Self { from: number(from)?, to: number(to)?, every, buttons: 0, stick: None };
        if let Some((x, y)) = what.split_once(',') {
            held.stick = Some((x.parse().map_err(|_| form())?, y.parse().map_err(|_| form())?));
        } else {
            for id in what.split('+') {
                held.buttons |= button(id)?;
            }
        }
        Ok(held)
    }

    /// Whether it is held in the frame with this number, from 1.
    fn holds(&self, frame: u64) -> bool {
        (self.from..=self.to).contains(&frame)
            && (self.every == 0 || (frame - self.from) % self.every < PRESS)
    }
}

/// The bit of a button in [`Pad::buttons`], by its id.
fn button(id: &str) -> Result<u16, String> {
    let place = n64emu_core::BUTTONS.iter().position(|button| button.id == id);
    place.map(|bit| 1 << bit).ok_or_else(|| format!("no button {id}"))
}

/// What the command line says.
struct Run {
    game: String,
    options: Options,
    frames: u64,
    seconds: u64,
    hashes: bool,
    accesses: usize,
    /// How many accesses after the boot `--accesses-after` prints.
    accesses_after: usize,
    registers: bool,
    rsp_counts: bool,
    calls: bool,
    each_rsp_step: bool,
    /// `--rsp-jit`: 1, `--rsp-jit-lockstep`: 2.
    rsp_jit: u8,
    /// `--cpu-hle-lockstep` / `--cpu-jit-lockstep`.
    cpu_hle_lockstep: bool,
    /// `--fast-hle`: portable direct-RDRAM fast HLE CPU interpreter (the `wasm32` CPU path).
    fast_hle: bool,
    /// `--fast-hle-lockstep`: instruction-by-instruction lockstep verification of `fast_hle`.
    fast_hle_lockstep: bool,
    /// `--cpo N`: cycles per instruction for `--fast-hle` (0 = default 2).
    cpo: u32,
    /// `--rsp-hle-compare`.
    rsp_hle_compare: bool,
    /// `--gfx-probe`: the file.
    gfx_probe: Option<String>,
    exact_waits: bool,
    quantum: u64,
    no_lead: bool,
    trace: Option<(u64, u64)>,
    rsp_spins: bool,
    accesses_memory: bool,
    chips: bool,
    exceptions: bool,
    isviewer: bool,
    state: Option<String>,
    rcp_status: bool,
    save_states: Vec<(u64, String)>,
    memory_hashes: Vec<(usize, usize)>,
    compare: Option<(usize, usize)>,
    compare_frames: u64,
    entry: bool,
    screenshots: Vec<(u64, String)>,
    /// `--press`: from which frame, and the bit of the button.
    presses: Vec<(u64, u16)>,
    /// `--stick FROM-TO:X,Y`: holds controller 1's analog stick at `(x, y)` for `from..=to`.
    sticks: Vec<(u64, u64, i8, i8)>,
    /// `--hold` and `--inputs`.
    held: Vec<Held>,
    shader_list: Option<String>,
    hot: Option<String>,
    scale: u32,
    gpu_times: bool,
    pace: u64,
    pictures: bool,
    pictures_late: bool,
    rdp_waits: bool,
    frame_times: bool,
    scaled_pictures: bool,
    scaled_screenshots: Vec<(u64, String)>,
    audio_pcm: Option<String>,
}

fn usage() -> String {
    let settings: Vec<String> = SETTINGS
        .iter()
        .filter(|setting| ["region", "memory", "save", "cic"].contains(&setting.id))
        .map(|setting| {
            let values: Vec<&str> = setting.values.iter().map(|value| value.0).collect();
            format!("  --{} {}", setting.id, values.join("|"))
        })
        .collect();
    format!(
        "n64emu-dev [options] GAME|-|program:end-boot|program:rsp-rounds|program:rdram-registers|program:rdram-steps-08|program:rdram-steps-04|program:rdram-steps-normal\n  --frames N  --seconds S  --gpu NAME  --hashes  --no-rsp-jit  --rsp-jit-lockstep  --shader-list PATH  --hot PATH  --scale 1|2|4  --pace HZ  --pictures  --pictures-late  --rdp-waits  --frame-times  --gpu-times  --scaled-pictures  --screenshot-scaled FRAME:PATH  --compare ID=VALUE  --compare-frames N  --entry  --own-start-wait CYCLES  --own-start-try NAME=VALUE  --screenshot FRAME:PATH  --press FRAME:BUTTON  --stick FROM-TO:X,Y  --hold FROM-TO[/EVERY]:BUTTONS|X,Y  --inputs FILE  --state FILE  --save-state FRAME:PATH  --audio-pcm PATH\n  --accesses N  --accesses-after N  --accesses-memory  --registers  --rsp-counts  --calls  --each-rsp-step  --exact-waits  --quantum N  --no-lead  --rsp-spins  --trace FROM-TO\n  --registers-without-chip zero|hang  --register-lines answer|hang  --late-writes own|next  --odd-register-writes both|zeros|before  --ninth-bits odd-byte|own-byte  --chips  --exceptions  --isviewer\n  --unknown-register N=VALUE  --unknown-cop0 N=VALUE  --unknown-imem OFFSET=WORD  --unknown-dmem OFFSET=WORD  --memory-hash START+LENGTH\n{}",
        settings.join("\n")
    )
}

fn number(text: &str) -> Result<u64, String> {
    let parsed = match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse(),
    };
    parsed.map_err(|_| format!("not a number: {text}"))
}

fn parse(arguments: &[String]) -> Result<Run, String> {
    let mut run = Run {
        game: String::new(),
        options: Options { game: String::new(), ..Options::default() },
        frames: 600,
        seconds: 60,
        hashes: false,
        accesses: 0,
        accesses_after: 0,
        registers: false,
        rsp_counts: false,
        calls: false,
        each_rsp_step: false,
        rsp_jit: 0,
        cpu_hle_lockstep: false,
        fast_hle: false,
        fast_hle_lockstep: false,
        cpo: 0,
        rsp_hle_compare: false,
        gfx_probe: None,
        exact_waits: false,
        quantum: 0,
        no_lead: false,
        trace: None,
        rsp_spins: false,
        accesses_memory: false,
        chips: false,
        exceptions: false,
        isviewer: false,
        state: None,
        rcp_status: false,
        save_states: Vec::new(),
        memory_hashes: Vec::new(),
        compare: None,
        compare_frames: 0,
        entry: false,
        screenshots: Vec::new(),
        presses: Vec::new(),
        sticks: Vec::new(),
        held: Vec::new(),
        shader_list: None,
        hot: None,
        scale: 1,
        gpu_times: false,
        pace: 0,
        pictures: false,
        pictures_late: false,
        rdp_waits: false,
        frame_times: false,
        scaled_pictures: false,
        scaled_screenshots: Vec::new(),
        audio_pcm: None,
    };
    let mut at = 0;
    let value = |at: &mut usize, name: &str| {
        *at += 1;
        arguments.get(*at).cloned().ok_or(format!("{name} needs a value"))
    };
    while at < arguments.len() {
        let argument = arguments[at].as_str();
        match argument {
            "--frames" => run.frames = number(&value(&mut at, argument)?)?,
            "--seconds" => run.seconds = number(&value(&mut at, argument)?)?,
            "--hashes" => run.hashes = true,
            "--shader-list" => run.shader_list = Some(value(&mut at, argument)?),
            "--hot" => run.hot = Some(value(&mut at, argument)?),
            "--scale" => run.scale = number(&value(&mut at, argument)?)? as u32,
            "--scaled-pictures" => run.scaled_pictures = true,
            "--gpu-times" => run.gpu_times = true,
            "--pictures" => run.pictures = true,
            "--pace" => run.pace = number(&value(&mut at, argument)?)?,
            "--pictures-late" => run.pictures_late = true,
            "--rdp-waits" => run.rdp_waits = true,
            "--frame-times" => run.frame_times = true,
            "--screenshot-scaled" => {
                let value = value(&mut at, argument)?;
                let (frame, path) =
                    value.split_once(':').ok_or("--screenshot-scaled FRAME:PATH")?;
                run.scaled_screenshots.push((number(frame)?, path.into()));
            }
            "--gpu" => run.options.graphics.device = Some(value(&mut at, argument)?),
            "--registers" => run.registers = true,
            "--rsp-counts" => run.rsp_counts = true,
            "--calls" => run.calls = true,
            "--each-rsp-step" => run.each_rsp_step = true,
            "--rsp-jit" => run.rsp_jit = 1,
            "--no-rsp-jit" => run.options.rsp_recompiler = false,
            "--rsp-jit-lockstep" => run.rsp_jit = 2,
            "--cpu-hle" => {
                if let Some(idx) = SETTINGS.iter().position(|s| s.id == "cpu_hle") {
                    run.options.settings[idx] = 1;
                }
            }
            "--cpu-hle-lockstep" | "--cpu-jit-lockstep" => {
                run.cpu_hle_lockstep = true;
            }
            "--fast-hle" => {
                run.fast_hle = true;
            }
            "--fast-hle-lockstep" => {
                run.fast_hle_lockstep = true;
            }
            "--cpo" => {
                run.cpo = number(&value(&mut at, argument)?)? as u32;
            }
            "--rsp-hle" => {
                if let Some(idx) = SETTINGS.iter().position(|s| s.id == "rsp_hle") {
                    run.options.settings[idx] = 1;
                }
            }
            "--rdp-hle" => {
                if let Some(idx) = SETTINGS.iter().position(|s| s.id == "rdp_hle") {
                    run.options.settings[idx] = 1;
                }
            }
            "--rsp-hle-compare" => {
                run.rsp_hle_compare = true;
            }
            "--gfx-probe" => run.gfx_probe = Some(value(&mut at, argument)?.to_string()),
            "--hle" => {
                for id in ["cpu_hle", "rsp_hle"] {
                    if let Some(idx) = SETTINGS.iter().position(|s| s.id == id) {
                        run.options.settings[idx] = 1;
                    }
                }
            }
            "--exact-waits" => run.exact_waits = true,
            "--quantum" => run.quantum = number(&value(&mut at, argument)?)?,
            "--no-lead" => run.no_lead = true,
            "--trace" => {
                let text = value(&mut at, argument)?;
                let (from, to) = text.split_once('-').ok_or("--trace FROM-TO")?;
                run.trace = Some((number(from)?, number(to)?));
            }
            "--rsp-spins" => run.rsp_spins = true,
            "--accesses-memory" => run.accesses_memory = true,
            "--chips" => run.chips = true,
            "--exceptions" => run.exceptions = true,
            "--isviewer" => run.isviewer = true,
            "--rcp-status" => run.rcp_status = true,
            "--state" => run.state = Some(value(&mut at, argument)?.to_string()),
            "--entry" => run.entry = true,
            "--compare-frames" => run.compare_frames = number(&value(&mut at, argument)?)?,
            "--save-state" => {
                let given = value(&mut at, argument)?;
                let (frame, path) = given.split_once(':').ok_or("FRAME:PATH")?;
                run.save_states.push((number(frame)?, path.into()));
            }
            "--screenshot" => {
                let given = value(&mut at, argument)?;
                let (frame, path) = given.split_once(':').ok_or("FRAME:PATH")?;
                run.screenshots.push((number(frame)?, path.into()));
            }
            "--audio-pcm" => {
                run.audio_pcm = Some(value(&mut at, argument)?);
            }
            "--press" => {
                let given = value(&mut at, argument)?;
                let (frame, id) = given.split_once(':').ok_or("FRAME:BUTTON")?;
                run.presses.push((number(frame)?, button(id)?));
            }
            "--hold" => run.held.push(Held::parse(&value(&mut at, argument)?)?),
            "--inputs" => {
                let path = value(&mut at, argument)?;
                let text =
                    std::fs::read_to_string(&path).map_err(|why| format!("{path}: {why}"))?;
                for line in text.lines().map(str::trim) {
                    if !line.is_empty() && !line.starts_with('#') {
                        run.held.push(Held::parse(line)?);
                    }
                }
            }
            "--stick" => {
                let given = value(&mut at, argument)?;
                let (range, xy) = given.split_once(':').ok_or("FROM-TO:X,Y")?;
                let (from, to) = range.split_once('-').ok_or("FROM-TO:X,Y")?;
                let (x, y) = xy.split_once(',').ok_or("FROM-TO:X,Y")?;
                let x: i8 = x.parse().map_err(|_| format!("bad stick x {x}"))?;
                let y: i8 = y.parse().map_err(|_| format!("bad stick y {y}"))?;
                run.sticks.push((number(from)?, number(to)?, x, y));
            }
            "--own-start-try" => {
                let given = value(&mut at, argument)?;
                let (name, value) = given.split_once('=').ok_or("NAME=VALUE")?;
                run.options.own_start_tries.push((name.into(), number(value)?));
            }
            "--own-start-wait" => {
                run.options.own_start_wait = Some(number(&value(&mut at, argument)?)?);
            }
            "--compare" => {
                let given = value(&mut at, argument)?;
                let (id, wanted) = given.split_once('=').ok_or("ID=VALUE")?;
                let place = SETTINGS.iter().position(|setting| setting.id == id);
                let place = place.ok_or(format!("not a setting: {id}"))?;
                let found = SETTINGS[place].values.iter().position(|value| value.0 == wanted);
                run.compare = Some((place, found.ok_or(format!("not a value: {wanted}"))?));
            }
            "--ninth-bits" => {
                run.options.guesses.ninth_bits = match value(&mut at, argument)?.as_str() {
                    "odd-byte" => n64emu_core::NinthBits::OddByte,
                    "own-byte" => n64emu_core::NinthBits::OwnByte,
                    other => return Err(format!("odd-byte or own-byte, not {other}")),
                };
            }
            "--odd-register-writes" => {
                run.options.guesses.odd_register_writes = match value(&mut at, argument)?.as_str() {
                    "both" => n64emu_core::OddRegisterWrites::Both,
                    "zeros" => n64emu_core::OddRegisterWrites::Zeros,
                    "before" => n64emu_core::OddRegisterWrites::Before,
                    other => return Err(format!("both, zeros or before, not {other}")),
                };
            }
            "--late-writes" => {
                let next = match value(&mut at, argument)?.as_str() {
                    "own" => false,
                    "next" => true,
                    other => return Err(format!("own or next, not {other}")),
                };
                run.options.guesses.late_writes_take_next_register = next;
            }
            "--registers-without-chip" => {
                let hang = match value(&mut at, argument)?.as_str() {
                    "zero" => false,
                    "hang" => true,
                    other => return Err(format!("zero or hang, not {other}")),
                };
                run.options.guesses.registers_without_chip_hang = hang;
            }
            "--register-lines" => {
                let hang = match value(&mut at, argument)?.as_str() {
                    "answer" => false,
                    "hang" => true,
                    other => return Err(format!("answer or hang, not {other}")),
                };
                run.options.guesses.register_lines_hang = hang;
            }
            "--accesses" => run.accesses = number(&value(&mut at, argument)?)? as usize,
            "--accesses-after" => run.accesses_after = number(&value(&mut at, argument)?)? as usize,
            "--unknown-cop0" => {
                let given = value(&mut at, argument)?;
                let (register, value) = given.split_once('=').ok_or("N=VALUE")?;
                let register = number(register)? as usize;
                let slot = run.options.unknown.cop0.get_mut(register);
                *slot.ok_or("COP0 has 32 registers")? = Some(number(value)?);
            }
            "--memory-hash" => {
                let given = value(&mut at, argument)?;
                let (start, length) = given.split_once('+').ok_or("START+LENGTH")?;
                run.memory_hashes.push((number(start)? as usize, number(length)? as usize));
            }
            "--unknown-imem" | "--unknown-dmem" => {
                let given = value(&mut at, argument)?;
                let (offset, value) = given.split_once('=').ok_or("OFFSET=VALUE")?;
                let offset = number(offset)? as usize;
                let word = u32::try_from(number(value)?).map_err(|_| "a word has 32 bits")?;
                let memory: &mut [u8] = if argument == "--unknown-imem" {
                    &mut run.options.unknown.imem
                } else {
                    &mut run.options.unknown.dmem
                };
                let place = memory
                    .get_mut(offset..offset.saturating_add(4))
                    .filter(|_| offset.is_multiple_of(4));
                place
                    .ok_or("a word's offset in the memory, a multiple of 4")?
                    .copy_from_slice(&word.to_be_bytes());
            }
            "--unknown-register" => {
                let given = value(&mut at, argument)?;
                let (register, value) = given.split_once('=').ok_or("N=VALUE")?;
                let register = number(register)? as usize;
                let slot = run.options.unknown.registers.get_mut(register);
                *slot.ok_or("there are 32 registers")? = number(value)?;
            }
            _ if argument.starts_with("--") => {
                let id = &argument[2..];
                let place = SETTINGS.iter().position(|setting| setting.id == id);
                let place = place.ok_or(format!("not an option: {argument}"))?;
                let wanted = value(&mut at, argument)?;
                let values = SETTINGS[place].values;
                let found = values.iter().position(|value| value.0 == wanted);
                run.options.settings[place] = found.ok_or(format!("not a value: {wanted}"))?;
            }
            _ if run.game.is_empty() => run.game = argument.into(),
            _ => return Err(format!("only one game: {argument}")),
        }
        at += 1;
    }
    if run.game.is_empty() {
        return Err("which game?".into());
    }
    Ok(run)
}

fn read_game(name: &str) -> Result<Vec<u8>, String> {
    match name {
        "-" => {
            let mut data = Vec::new();
            std::io::stdin().read_to_end(&mut data).map_err(|why| why.to_string())?;
            Ok(data)
        }
        "program:end-boot" => Ok(file(&end_boot())),
        "program:rsp-rounds" => Ok(file(&rsp_rounds())),
        "program:rdram-registers" => Ok(file(&rdram_registers_first())),
        "program:rdram-steps-08" => Ok(file(&rdram_steps(0x08))),
        "program:rdram-steps-04" => Ok(file(&rdram_steps(0x04))),
        "program:rdram-steps-normal" => Ok(file(&rdram_steps_normal())),
        _ => forge_app::files::read_game(std::path::Path::new(name), &["z64", "n64", "v64"]),
    }
}

/// 64-bit FNV-1a.
fn hash(data: &[u8]) -> u64 {
    data.iter()
        .fold(0xCBF2_9CE4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3))
}

fn sound_hash(sound: &[i16]) -> u64 {
    let bytes: Vec<u8> = sound.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    hash(&bytes)
}

/// Starts a console, and says how it went. `None` when it cannot start: then the result has been printed.
fn start(game: &[u8], options: &Options, quiet: bool) -> Option<Console> {
    let began = Instant::now();
    match Console::new(game, options) {
        Ok(console) => {
            if !quiet {
                let (cic, by) = console.cic();
                let seconds = began.elapsed().as_secs_f64();
                let own = console.own_start();
                println!("cic {cic:?} chosen_by {by:?} start_seconds {seconds:.3} own_start {own}");
                println!("region {:?}", console.region());
            }
            Some(console)
        }
        Err(StartError::Game(why)) => {
            println!("result game {why}");
            None
        }
        Err(StartError::Save(why)) => {
            println!("result save {why}");
            None
        }
        Err(StartError::Graphics(why)) => {
            println!("result graphics {why}");
            None
        }
    }
}

/// Runs until the boot ends or the frames are over, with the processor's accesses noted.
fn boot_trace(game: &[u8], options: &Options, frames: u64) -> Option<Probe> {
    let mut console = start(game, options, true)?;
    console.probe(Some(Probe { room: 1 << 20, memory: true, ..Probe::default() }));
    for _ in 0..frames {
        if console.boot_ended() || console.run_frame(NO_PADS, false).is_err() {
            break;
        }
    }
    console.probe(None)
}

/// For each register that no source gives, the first access that differs with another value.
/// COP0's registers that a program can write, with their names (NEC's manual, chapter 5).
const COP0: [(usize, &str); 21] = [
    (0, "Index"),
    (1, "Random"),
    (2, "EntryLo0"),
    (3, "EntryLo1"),
    (4, "Context"),
    (5, "PageMask"),
    (6, "Wired"),
    (8, "BadVAddr"),
    (9, "Count"),
    (10, "EntryHi"),
    (11, "Compare"),
    (12, "Status"),
    (13, "Cause"),
    (14, "EPC"),
    (16, "Config"),
    (17, "LLAddr"),
    (18, "WatchLo"),
    (19, "WatchHi"),
    (20, "XContext"),
    (28, "TagLo"),
    (30, "ErrorEPC"),
];

/// Prints the first access that two runs do not have in common.
fn compare(what: &str, one: &Probe, other: &Probe) {
    let first = one.accesses.iter().zip(&other.accesses).position(|(a, b)| a != b);
    match first {
        Some(at) => {
            let access = one.accesses[at];
            println!(
                "{what} first_difference_at_access {at} cycle {} address {:#010x} bytes {} write {}",
                access.at, access.address, access.bytes, access.write
            );
        }
        None if one.hash == other.hash => println!("{what} no_difference"),
        None => println!("{what} difference_after {} accesses", one.accesses.len()),
    }
}

/// For each register that no source gives, the first access that differs with another value: the processor's general registers, and then
/// COP0's, which are otherwise as the processor has them after a cold reset.
fn registers(game: &[u8], run: &Run) {
    let frames = run.frames.min(300);
    let general = |value: u64, register: usize| {
        let mut options = run.options.clone();
        options.unknown.registers[register] = value;
        boot_trace(game, &options, frames)
    };
    for register in 1..32 {
        let (Some(one), Some(other)) =
            (general(0, register), general(0x5555_5555_AAAA_AAAA, register))
        else {
            return;
        };
        compare(&format!("register {register}"), &one, &other);
    }
    let system = |value: Option<u64>, register: usize| {
        let mut options = run.options.clone();
        options.unknown.cop0[register] = value;
        boot_trace(game, &options, frames)
    };
    for (register, name) in COP0 {
        // The processor's own value against 0, and against another one
        let Some(own) = system(None, register) else { return };
        for value in [0, 0x5555_5555_AAAA_AAAA] {
            let Some(other) = system(Some(value), register) else { return };
            compare(&format!("cop0 {register} {name} value {value:#x}"), &own, &other);
        }
    }
}

/// How many different addresses of IMEM were read and written, and the first of them. Only addresses.
fn imem(probe: &Probe) {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for access in probe.accesses.iter().filter(|access| access.address & 0xFFFF_F000 == 0x0400_1000)
    {
        let list = if access.write { &mut writes } else { &mut reads };
        if !list.contains(&access.address) {
            list.push(access.address);
        }
    }
    let first = |list: &[u32]| {
        let shown: Vec<String> =
            list.iter().take(16).map(|address| format!("{address:#010x}")).collect();
        shown.join(",")
    };
    println!(
        "imem reads {} writes {} first_reads {} first_writes {}",
        reads.len(),
        writes.len(),
        first(&reads),
        first(&writes)
    );
    let unwritten = unwritten_reads(&probe.accesses);
    println!("unknown_memory_reads {} first {}", unwritten.len(), first(&unwritten));
}

/// The bytes of the RSP's memories whose start is not known ([`n64emu_core::Unknown`]'s `dmem` and `imem`: DMEM below 40h, and all of
/// IMEM) that were read before anything wrote them, as the addresses of their words, in the order of the first read. Only addresses.
fn unwritten_reads(accesses: &[n64emu_core::Access]) -> Vec<u32> {
    let unknown =
        |byte: u32| (0x0400_0000..0x0400_0040).contains(&byte) || byte & 0xFFFF_F000 == 0x0400_1000;
    let mut written = std::collections::HashSet::new();
    let mut words = Vec::new();
    for access in accesses {
        for byte in (access.address..).take(usize::from(access.bytes)).filter(|&byte| unknown(byte))
        {
            if access.write {
                written.insert(byte);
            } else if !written.contains(&byte) && !words.contains(&(byte & !3)) {
                words.push(byte & !3);
            }
        }
    }
    words
}

/// IS-Viewer's text, by whole lines. What is left of a line waits for the rest.
fn print_isviewer(text: &[u8], line: &mut String) {
    for &byte in text {
        match byte {
            b'\n' => println!("isviewer {}", std::mem::take(line)),
            b'\r' => {}
            b' '..=b'~' => line.push(byte as char),
            _ => line.push('?'),
        }
    }
}

/// The exceptions that the processor took: only what its own registers say.
fn print_exceptions(exceptions: &[n64emu_core::Exception], statuses: &[(u64, u64, u64)]) {
    for (cycle, pc, status) in statuses {
        println!("status cycle {cycle} pc {pc:#018x} value {status:#010x}");
    }
    for e in exceptions {
        let code = e.code.map_or("none".into(), |code| code.to_string());
        let bad = e.bad_vaddr.map_or("none".into(), |address| format!("{address:#018x}"));
        println!(
            "exception cycle {} name {} code {code} vector {:#018x} epc {:#018x} badvaddr {bad} delay_slot {} pins {:#04x} ie {} exl {} erl {} bev {} ce {} cu {:#x}",
            e.cycle,
            e.name,
            e.vector,
            e.epc,
            e.delay_slot,
            e.pins,
            e.ie,
            e.exl,
            e.erl,
            e.bev,
            e.coprocessor,
            e.usable
        );
    }
}

fn main() -> ExitCode {
    // Output that nobody reads any more ends the program, as `head` does, and not with a panic
    std::panic::set_hook(Box::new(|info| {
        let broken = info
            .payload()
            .downcast_ref::<String>()
            .is_some_and(|text| text.contains("Broken pipe"));
        if !broken {
            eprintln!("{info}");
        }
    }));
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if matches!(arguments.first().map(String::as_str), Some("-h" | "--help" | "help")) {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let run = match parse(&arguments) {
        Ok(run) => run,
        Err(why) => {
            eprintln!("{why}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let game = match read_game(&run.game) {
        Ok(game) => game,
        Err(why) => {
            println!("result game {why}");
            return ExitCode::from(1);
        }
    };
    if run.registers {
        registers(&game, &run);
    }
    if let Some((place, value)) = run.compare {
        // The second waits as long as the first took, so that both are at the same time
        let Some((mut first, one)) = at_entry(&game, &run.options) else {
            return ExitCode::from(1);
        };
        let mut options = run.options.clone();
        options.settings[place] = value;
        options.own_start_wait = Some(run.options.own_start_wait.unwrap_or(one.cycle));
        let Some((mut second, other)) = at_entry(&game, &options) else { return ExitCode::from(1) };
        print_differences(&one, &other);
        if run.compare_frames > 0 {
            // Both go on from the same cycle, so that their frames end at the same times
            for console in [&mut first, &mut second] {
                for _ in 0..run.compare_frames {
                    if console.run_frame(NO_PADS, false).is_err() {
                        break;
                    }
                }
            }
            println!("after_frames {}", run.compare_frames);
            print_differences(&first.snapshot(), &second.snapshot());
        }
        return ExitCode::SUCCESS;
    }
    let Some(mut console) = start(&game, &run.options, false) else {
        return ExitCode::from(1);
    };
    if let Some(path) = &run.state {
        // The app's file has the state behind a header with the emulator and the game; the game's id is the name of its folder
        let game_id = std::path::Path::new(path)
            .parent()
            .and_then(|folder| folder.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let loaded = std::fs::read(path).map_err(|error| error.to_string()).and_then(|file| {
            let state = if file.starts_with(b"EMUFORG") {
                forge_state::unpack(&file, "n64emu", &game_id)?.to_vec()
            } else {
                file
            };
            console.load_state(&state).map(|_| ())
        });
        match loaded {
            Ok(()) => println!("state loaded {path}"),
            Err(why) => {
                println!("result state {why}");
                return ExitCode::from(1);
            }
        }
    }
    if let Some(path) = &run.shader_list
        && let Ok(list) = std::fs::read(path)
    {
        console.compile_ahead(&list);
    }
    console.time_rdp_passes(run.gpu_times);
    console.time_rdp_waits(run.rdp_waits || run.frame_times);
    let mut waits = RdpWaits::default();
    let mut frame_times = FrameTimes::default();
    if let Some(path) = &run.hot
        && let Ok(bytes) = std::fs::read(path)
    {
        if console.use_hot_code(&bytes) {
            println!("hot read {}", bytes.len());
        } else {
            println!("hot unreadable");
        }
    }
    if let Err(why) = console.set_render_scale(run.scale) {
        println!("result scale {why}");
        return ExitCode::from(1);
    }
    // The console goes on without it, so a run that was asked for it says so and stops
    if SETTINGS
        .iter()
        .position(|s| s.id == "rdp_hle")
        .is_some_and(|at| run.options.settings[at] == 1)
        && let Err(why) = console.set_rdp_hle(true)
    {
        println!("result rdp-hle {why}");
        return ExitCode::from(1);
    }
    if run.entry {
        to_entry(&mut console);
    }
    // The recompiler is on by default; lockstep puts in one that compares each block with the interpreter
    if run.rsp_jit == 2
        && let Err(why) = console.use_rsp_recompiler(true)
    {
        println!("result rsp-jit {why}");
        return ExitCode::from(1);
    }
    if run.cpu_hle_lockstep
        && let Err(why) = console.use_cpu_hle_lockstep()
    {
        println!("result cpu-hle {why}");
        return ExitCode::from(1);
    }
    if run.fast_hle_lockstep {
        console.use_fast_hle_lockstep();
    } else if run.fast_hle {
        console.use_fast_hle_cpu();
    }
    if run.cpo > 0 {
        console.set_count_per_op(run.cpo);
    }
    if run.rsp_hle_compare {
        console.use_rsp_hle_compare();
    }
    if let Some(path) = &run.gfx_probe {
        let used = std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|text| console.use_gfx_probe(&text));
        if let Err(why) = used {
            println!("result bad-probe {why}");
            return ExitCode::from(1);
        }
    }
    console.count_rsp(run.rsp_counts);
    console.count_calls(run.calls);
    console.stop_for_each_rsp_step(run.each_rsp_step);
    console.pass_waits(!run.exact_waits);
    if run.quantum > 0 {
        console.set_quantum(run.quantum);
    }
    console.lead_rsp(!run.no_lead);
    if let Some(window) = run.trace {
        console.trace(window);
    }
    if run.rsp_spins {
        console.count_rsp_spins(true);
    }
    // Until the boot ends, for the list of accesses and IMEM's
    let memory = run.accesses_memory;
    console.probe(Some(Probe { room: run.accesses.max(1 << 20), memory, ..Probe::default() }));
    if run.exceptions {
        console.watch_exceptions(true);
    }
    console.isviewer(run.isviewer);
    let mut line = String::new();
    let limit = Duration::from_secs(run.seconds);
    let began = Instant::now();
    let mut boot_ended = false;
    let mut result = "frames".to_string();
    let mut audio_out: Vec<u8> = Vec::new();
    let collect_audio = run.audio_pcm.is_some();
    let mut frames = 0;
    let mut rgba = Vec::new();
    let mut late: Option<String> = None;
    while frames < run.frames {
        if began.elapsed() >= limit {
            result = "seconds".into();
            break;
        }
        let mut pads = NO_PADS;
        for &(from, bit) in &run.presses {
            if (from..from + PRESS).contains(&(frames + 1)) {
                pads[0].buttons |= bit;
            }
        }
        for held in run.held.iter().filter(|held| held.holds(frames + 1)) {
            pads[0].buttons |= held.buttons;
            if let Some((x, y)) = held.stick {
                (pads[0].x, pads[0].y) = (x, y);
            }
        }
        for &(from, to, x, y) in &run.sticks {
            if (from..=to).contains(&(frames + 1)) {
                pads[0].x = x;
                pads[0].y = y;
            }
        }
        let frame_start = run.frame_times.then(Instant::now);
        if let Err(why) = console.run_frame(pads, true) {
            result = format!("error {why}");
            break;
        }
        if console.cpu_hle_lockstep_error().is_some() {
            frames += 1;
            result = "cpu-hle-differs".into();
            break;
        }
        if let Some(err) = console.fast_hle_lockstep_error() {
            println!("{err}");
            frames += 1;
            result = "fast-hle-differs".into();
            break;
        }
        let run_nanos = frame_start.map_or(0, |t| t.elapsed().as_nanos() as u64);
        frames += 1;
        print_isviewer(&console.isviewer_text(), &mut line);
        if !boot_ended && console.boot_ended() {
            boot_ended = true;
            println!("boot_ended frame {frames} cycle {}", console.cycle());
            if let Some(probe) = console.probe(None) {
                print_accesses(&probe, run.accesses);
                imem(&probe);
            }
            if run.accesses_after > 0 {
                console.probe(Some(Probe {
                    room: run.accesses_after,
                    memory: run.accesses_memory,
                    ..Probe::default()
                }));
            }
            if let Some(exceptions) = console.watch_exceptions(false) {
                print_exceptions(&exceptions, &console.status_changes());
                // And those after the boot, at the end
                console.watch_exceptions(true);
            }
            if run.chips {
                print_chips(&console);
            }
        }
        for (_, path) in run.save_states.iter().filter(|(frame, _)| *frame == frames) {
            match console
                .save_state()
                .and_then(|state| std::fs::write(path, state).map_err(|why| why.to_string()))
            {
                Ok(()) => println!("state saved frame {frames} {path}"),
                Err(why) => println!("state frame {frames} failed {why}"),
            }
        }
        for (_, path) in run.screenshots.iter().filter(|(frame, _)| *frame == frames) {
            let written =
                console.picture(&mut rgba).map_err(|why| why.to_string()).and_then(|made| {
                    std::fs::write(path, png(made.width, made.height, &rgba))
                        .map_err(|why| why.to_string())
                });
            match written {
                Ok(()) => println!("screenshot frame {frames} {path}"),
                Err(why) => println!("screenshot frame {frames} failed {why}"),
            }
        }
        let pic_start = run.frame_times.then(Instant::now);
        if run.pictures
            && !run.hashes
            && let Err(why) = picture(&mut console, &mut rgba, run.pictures_late)
        {
            result = format!("error {why}");
            break;
        }
        if run.scaled_pictures
            && let Err(why) = picture_scaled(&mut console, &mut rgba, run.pictures_late)
        {
            result = format!("error {why}");
            break;
        }
        let pic_nanos = pic_start.map_or(0, |t| t.elapsed().as_nanos() as u64);
        for (_, path) in run.scaled_screenshots.iter().filter(|(frame, _)| *frame == frames) {
            let written =
                console.picture_scaled(&mut rgba).map_err(|why| why.to_string()).and_then(|made| {
                    std::fs::write(path, png(made.width, made.height, &rgba))
                        .map_err(|why| why.to_string())
                });
            match written {
                Ok(()) => println!("screenshot_scaled frame {frames} {path}"),
                Err(why) => println!("screenshot_scaled frame {frames} failed {why}"),
            }
        }
        if let Some((hash, count, lines)) = console.take_trace() {
            for line in lines {
                println!("trace_line {line}");
            }
            println!(
                "trace frame {frames} count {count} hash {hash:016x} cycle {}",
                console.cycle()
            );
        }
        if collect_audio {
            for &sample in console.sound() {
                audio_out.extend_from_slice(&sample.to_le_bytes());
            }
        }
        if run.hashes {
            let sound = sound_hash(console.sound());
            let memory = hash(console.memory());
            let state = console.save_state().map(|state| hash(&state)).unwrap_or(0);
            let line = format!(
                "frame {frames} memory {memory:016x} sound {sound:016x} state {state:016x}"
            );
            let picture = picture_hash(&mut console, &mut rgba, run.pictures_late);
            // With `--pictures-late`, this frame's line waits for its picture.
            if let Some(line) = if run.pictures_late { late.replace(line) } else { Some(line) } {
                println!("{line} {picture}");
            }
        }
        if run.rdp_waits {
            waits.frame(&console);
        }
        if let Some(t) = frame_start {
            frame_times.frame(
                frames,
                t.elapsed().as_nanos() as u64,
                run_nanos,
                pic_nanos,
                &console,
            );
        }
        if run.pace > 0 {
            let due = Duration::from_secs_f64(frames as f64 / run.pace as f64);
            if let Some(early) = due.checked_sub(began.elapsed()) {
                std::thread::sleep(early);
            }
        }
    }
    if let Some(path) = &run.audio_pcm {
        match std::fs::write(path, &audio_out) {
            Ok(()) => println!("audio_pcm samples {} {path}", audio_out.len() / 2),
            Err(why) => println!("audio_pcm failed {why}"),
        }
    }
    if let Some(line) = late.take() {
        println!("{line} {}", picture_hash(&mut console, &mut rgba, true));
    }
    let seconds = began.elapsed().as_secs_f64();
    if !boot_ended {
        println!("boot_ended never");
        if let Some(probe) = console.probe(None) {
            print_accesses(&probe, run.accesses);
            imem(&probe);
        }
        if let Some(exceptions) = console.watch_exceptions(false) {
            print_exceptions(&exceptions, &console.status_changes());
        }
        if run.chips {
            print_chips(&console);
        }
    }
    if boot_ended
        && run.accesses_after > 0
        && let Some(probe) = console.probe(None)
    {
        let mut lines = String::new();
        print_accesses_to(&probe, run.accesses_after, &mut lines);
        for line in lines.lines() {
            println!("after_boot_{line}");
        }
    }
    if boot_ended && let Some(exceptions) = console.watch_exceptions(false) {
        println!("after_boot");
        print_exceptions(&exceptions, &console.status_changes());
    }
    for &(start, length) in &run.memory_hashes {
        let memory = console.memory();
        let part = memory.get(start..start.saturating_add(length).min(memory.len())).unwrap_or(&[]);
        println!("memory_hash start {start:#x} bytes {} hash {:016x}", part.len(), hash(part));
    }
    println!("frames {frames} seconds {seconds:.3} cycle {}", console.cycle());
    println!("processor_place {:#018x}", console.processor_place());
    if run.rcp_status {
        // Status bits of the hardware only, and never the game's data
        let snapshot = console.snapshot();
        for (name, value) in &snapshot.registers {
            if ["SP_STATUS", "SP_SEMAPHORE", "SP_DMA_BUSY", "DPC_STATUS", "MI_INTR", "MI_INTR_MASK"]
                .contains(&name.as_str())
            {
                println!("rcp_status {name} {value:#010x}");
            }
        }
    }
    for (name, ms, count) in console.rdp_pass_times() {
        println!("gpu_pass {name} {ms:.1} {count}");
    }
    if let Some(path) = &run.shader_list
        && let Err(why) = std::fs::write(path, console.shader_list())
    {
        println!("shader_list not written: {why}");
    }
    if let Some(path) = &run.hot {
        let bytes = console.hot_code();
        match std::fs::write(path, &bytes) {
            Ok(()) => println!("hot written {}", bytes.len()),
            Err(why) => println!("hot not_written {why}"),
        }
    }
    let [led, undone] = console.lead_counts();
    println!("rsp_leads {led} undone {undone}");
    for stop in console.stops().iter().filter(|stop| stop.count > 0) {
        let apart = stop.cycles / stop.count;
        println!(
            "stops {} count {} cycles_apart {apart} waiting {} parked {} went_on {}",
            stop.name.replace(' ', "_"),
            stop.count,
            stop.waiting,
            stop.parked,
            stop.went_on
        );
    }
    let n64emu_core::WaitCounts {
        branches_back,
        compared,
        rounds_run,
        cycles_run,
        rounds_passed,
        cycles_passed,
        followed,
        moving,
        cycles_moving,
        cycles_with_bus,
    } = console.wait_counts();
    println!(
        "waits branches_back {branches_back} compared {compared} rounds_run {rounds_run} cycles_run {cycles_run} rounds_passed {rounds_passed} cycles_passed {cycles_passed} followed {followed} moving {moving} cycles_moving {cycles_moving} cycles_with_bus {cycles_with_bus}"
    );
    let rdp = console.rdp_counts();
    println!(
        "rdp commands {} words {} pending_ranges {} most_pending_ranges {} pictures {} writes {} bytes {} ninth_writes {} rsp_register_reads {} sends {}",
        rdp.commands,
        rdp.words,
        rdp.pending_ranges,
        rdp.most_pending_ranges,
        rdp.pictures,
        rdp.writes,
        rdp.bytes,
        rdp.ninth_writes,
        rdp.rsp_register_reads,
        rdp.sends
    );
    println!(
        "rsp_register_reads each {:?} same_as_before {:?}",
        rdp.rsp_register_reads_each, rdp.rsp_register_reads_same
    );
    if run.rdp_waits {
        waits.print(frames);
        for (name, calls, nanos) in console.rdp_host_times() {
            println!(
                "rdp_host {name} calls {calls} ms {:.1} ms_per_frame {:.3}",
                nanos as f64 / 1e6,
                nanos as f64 / 1e6 / frames.max(1) as f64
            );
        }
    }
    if run.frame_times {
        frame_times.print();
    }
    let users = USERS;
    for (user, [read, write, all]) in users.iter().zip(rdp.finishes) {
        if read + write + all > 0 {
            println!("rdp_finish {user} read {read} write {write} all {all}");
        }
    }
    if let Some((cycles, spinning, with_dma)) = console.rsp_spins() {
        println!("rsp_spins cycles {cycles} spinning {spinning} with_dma {with_dma}");
    }
    if let Some(counts) = console.rsp_counts() {
        let n64emu_core::RspCounts { cycles, near_stops, far_stops, signal_stops, found } = counts;
        println!(
            "rsp cycles {cycles} near_stops {near_stops} far_stops {far_stops} signal_stops {signal_stops} found {found}"
        );
    }
    for counter in console.counters() {
        println!("counter {} {}", counter.name, counter.count);
    }
    for part in console.calls().unwrap_or_default() {
        print_calls(&part, frames);
    }
    for ended in console.calls_ended().unwrap_or_default() {
        println!(
            "calls_ended {} short {} long {} {}{}",
            ended.part,
            ended.short,
            ended.long,
            ended.reason,
            if ended.waits { " (it waits)" } else { "" }
        );
    }
    if let Some(report) = console.cpu_recompiler_report() {
        print!("{report}");
    }
    if console.cpu_hle_lockstep_error().is_some() {
        println!("result cpu-hle-differs");
        return ExitCode::from(1);
    }
    if let Some(why) = console.rdp_hle_stopped() {
        println!("rdp_hle stopped {why}");
    }
    if let Some(report) = console.rsp_hle_report() {
        print!("{report}");
    }
    if let Some(report) = console.rsp_hle_compare_report() {
        print!("{report}");
    }
    if let Some(report) = console.rsp_recompiler_report() {
        print!("{report}");
        if report.contains("FAILED lockstep") {
            println!("result rsp-jit-differs");
            return ExitCode::from(1);
        }
        if report.contains("FAILED") {
            println!("result rsp-jit-failed");
            return ExitCode::from(1);
        }
    }
    println!("result {result}");
    ExitCode::SUCCESS
}

/// The lines of `--calls` for one part, if it had calls.
fn print_calls(part: &n64emu_core::PartCalls, frames: u64) {
    let stats = &part.stats;
    if stats.calls == 0 {
        return;
    }
    println!(
        "calls {} clock {} calls {} per_frame {:.1} mean_cycles {:.1}",
        part.name,
        part.clock,
        stats.calls,
        stats.calls as f64 / frames.max(1) as f64,
        stats.mean()
    );
    let buckets: Vec<String> = stats
        .by_length
        .iter()
        .enumerate()
        .filter(|&(_, &count)| count > 0)
        .map(|(bucket, count)| {
            let low = if bucket == 0 { 0 } else { 1u64 << (bucket - 1) };
            format!("{low}:{count}")
        })
        .collect();
    println!("calls_by_length {} {}", part.name, buckets.join(" "));
}

/// The picture after the last frame, or with `late` the one after the frame before it.
fn picture(console: &mut Console, rgba: &mut Vec<u8>, late: bool) -> Result<Picture, String> {
    if late { console.previous_picture(rgba) } else { console.picture(rgba) }
}

/// The scaled picture after the last frame, or with `late` the one after the frame before it.
fn picture_scaled(
    console: &mut Console,
    rgba: &mut Vec<u8>,
    late: bool,
) -> Result<Picture, String> {
    if late { console.previous_picture_scaled(rgba) } else { console.picture_scaled(rgba) }
}

/// The same, as `picture HASH SIZE` for `--hashes`.
fn picture_hash(console: &mut Console, rgba: &mut Vec<u8>, late: bool) -> String {
    let (picture, size) = match picture(console, rgba, late) {
        Ok(made) => (hash(rgba), format!("{}x{}", made.width, made.height)),
        Err(_) => (0, "none".into()),
    };
    format!("picture {picture:016x} {size}")
}

/// The core's users of the memory, in [`n64emu_core::User`]'s order.
const USERS: [&str; 8] =
    ["processor", "rsp_dma", "pi_dma", "si_dma", "sound", "fetch", "picture", "state"];

/// For `--rdp-waits`: each reason to wait for the GPU, with what it was after the last frame, and, over all frames, how many had one, the
/// most in one frame, and the sums of count and host nanoseconds.
#[derive(Default)]
struct RdpWaits {
    rows: Vec<WaitRow>,
}

#[derive(Default)]
struct WaitRow {
    name: String,
    last: (u64, u64),
    frames: u64,
    most: u64,
    count: u64,
    nanos: u64,
}

impl RdpWaits {
    /// The reasons as they are now, added up since power-on: the core's `finish` by user and by read, write or all, and the RDP's own
    /// waits but `finish` (which are those of the core).
    fn now(console: &Console) -> Vec<(String, (u64, u64))> {
        let counts = console.rdp_counts();
        let mut rows = Vec::new();
        for (user, (count, nanos)) in
            USERS.iter().zip(counts.finishes.iter().zip(&counts.finish_nanos))
        {
            for (i, why) in ["read", "write", "all"].iter().enumerate() {
                rows.push((format!("finish_{user}_{why}"), (count[i], nanos[i])));
            }
        }
        for (name, count, nanos) in console.rdp_waits() {
            if name != "finish" {
                rows.push((format!("gpu_{name}"), (count, nanos)));
            }
        }
        rows
    }

    fn frame(&mut self, console: &Console) {
        let now = Self::now(console);
        if self.rows.is_empty() {
            self.rows = now
                .iter()
                .map(|(name, _)| WaitRow { name: name.clone(), ..WaitRow::default() })
                .collect();
        }
        for (row, (_, (count, nanos))) in self.rows.iter_mut().zip(now) {
            let (more, longer) = (count - row.last.0, nanos - row.last.1);
            row.last = (count, nanos);
            row.frames += u64::from(more > 0);
            row.most = row.most.max(more);
            row.count += more;
            row.nanos += longer;
        }
    }

    fn print(&self, frames: u64) {
        let (mut count, mut nanos) = (0, 0);
        for row in self.rows.iter().filter(|row| row.count > 0) {
            println!(
                "rdp_wait {} count {} per_frame {:.2} frames {} most_in_a_frame {} ms {:.1} ms_per_frame {:.3}",
                row.name,
                row.count,
                row.count as f64 / frames.max(1) as f64,
                row.frames,
                row.most,
                row.nanos as f64 / 1e6,
                row.nanos as f64 / 1e6 / frames.max(1) as f64
            );
            count += row.count;
            nanos += row.nanos;
        }
        println!("rdp_wait all count {count} ms {:.1}", nanos as f64 / 1e6);
    }
}

/// For `--frame-times`: wall time of each frame and its RDP host/wait breakdown, to spot stutters.
#[derive(Default)]
struct FrameTimes {
    samples: Vec<FrameSample>,
    last_record: u64,
    last_submit: u64,
    last_wait: u64,
    last_picture: u64,
}

struct FrameSample {
    frame: u64,
    total_ns: u64,
    run_ns: u64,
    pic_ns: u64,
    record_ns: u64,
    submit_ns: u64,
    wait_ns: u64,
    rdp_pic_ns: u64,
}

impl FrameTimes {
    fn frame(&mut self, frame: u64, total_ns: u64, run_ns: u64, pic_ns: u64, console: &Console) {
        let (mut record, mut submit, mut wait, mut rdp_pic) = (0, 0, 0, 0);
        for (name, _, nanos) in console.rdp_host_times() {
            match name {
                "record" => record = nanos,
                "submit" => submit = nanos,
                "wait" => wait = nanos,
                "picture" => rdp_pic = nanos,
                _ => {}
            }
        }
        let sample = FrameSample {
            frame,
            total_ns,
            run_ns,
            pic_ns,
            record_ns: record.saturating_sub(self.last_record),
            submit_ns: submit.saturating_sub(self.last_submit),
            wait_ns: wait.saturating_sub(self.last_wait),
            rdp_pic_ns: rdp_pic.saturating_sub(self.last_picture),
        };
        self.last_record = record;
        self.last_submit = submit;
        self.last_wait = wait;
        self.last_picture = rdp_pic;
        self.samples.push(sample);
    }

    fn print(&self) {
        if self.samples.is_empty() {
            return;
        }
        let mut totals: Vec<u64> = self.samples.iter().map(|s| s.total_ns).collect();
        totals.sort_unstable();
        let pct = |p: usize| totals[(totals.len() - 1) * p / 100] as f64 / 1e6;
        let over_16 = totals.iter().filter(|&&ns| ns >= 16_666_667).count();
        let over_33 = totals.iter().filter(|&&ns| ns >= 33_333_333).count();
        println!(
            "frame_times p50 {:.2} p95 {:.2} p99 {:.2} max {:.2} over_16ms {} over_33ms {}",
            pct(50),
            pct(95),
            pct(99),
            *totals.last().unwrap_or(&0) as f64 / 1e6,
            over_16,
            over_33
        );
        let mut slowest: Vec<&FrameSample> = self.samples.iter().collect();
        slowest.sort_by_key(|a| std::cmp::Reverse(a.total_ns));
        for s in slowest.into_iter().take(12) {
            println!(
                "slow_frame {} total_ms {:.2} run_ms {:.2} pic_ms {:.2} rdp_record_ms {:.2} rdp_submit_ms {:.2} rdp_wait_ms {:.2} rdp_pic_ms {:.2}",
                s.frame,
                s.total_ns as f64 / 1e6,
                s.run_ns as f64 / 1e6,
                s.pic_ns as f64 / 1e6,
                s.record_ns as f64 / 1e6,
                s.submit_ns as f64 / 1e6,
                s.wait_ns as f64 / 1e6,
                s.rdp_pic_ns as f64 / 1e6
            );
        }
    }
}

/// The longest that the boot code may take: the PIF's 5 seconds, and one more (93.75 million cycles each).
const ENTRY_CYCLES: u64 = 6 * 93_750_000;

/// Runs to where the boot code jumps to the game, and prints the `entry` line: never the address itself.
fn to_entry(console: &mut Console) -> bool {
    let reached = console.run_to_entry(ENTRY_CYCLES);
    let rules = console.entry_rules();
    let rules = if rules.is_empty() { "none".into() } else { rules.join(",") };
    let (segment, place) = console.pc_place();
    println!(
        "entry reached {reached} cycle {} rules {rules} segment {segment} place {place}",
        console.cycle()
    );
    reached
}

/// A console made with these options, at the game's entry, and what it has there.
fn at_entry(game: &[u8], options: &Options) -> Option<(Console, n64emu_core::Snapshot)> {
    let mut console = start(game, options, false)?;
    to_entry(&mut console);
    let snapshot = console.snapshot();
    Some((console, snapshot))
}

/// How finely memories are compared: blocks of 4 KiB, and in a block that differs, pieces of 16 bytes.
const BLOCK: usize = 0x1000;
const PIECE: usize = 16;
/// In ranges of up to so many bytes, the words that differ are named.
const WORDS: usize = 0x40;
/// At most so many ranges are printed for each memory.
const RANGES: usize = 64;

/// Prints where two snapshots differ.
fn print_differences(one: &n64emu_core::Snapshot, other: &n64emu_core::Snapshot) {
    for line in differences(one, other) {
        println!("{line}");
    }
}

/// Where two snapshots differ, as lines: only names, ranges, counts and hashes, and never a value.
fn differences(one: &n64emu_core::Snapshot, other: &n64emu_core::Snapshot) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!("cycles {} {}", one.cycle, other.cycle));
    for ((name, a), (_, b)) in one.registers.iter().zip(&other.registers) {
        if a != b {
            lines.push(format!("differs {name}"));
        }
    }
    for ((name, a), (_, b)) in one.memories.iter().zip(&other.memories) {
        let name = name.replace(' ', "_");
        if a.len() != b.len() {
            lines.push(format!("differs {name} length"));
            continue;
        }
        if a == b {
            continue;
        }
        // Runs of pieces that differ, inside blocks that differ
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut blocks = 0;
        for start in (0..a.len()).step_by(BLOCK) {
            let end = (start + BLOCK).min(a.len());
            if a[start..end] == b[start..end] {
                continue;
            }
            blocks += 1;
            for piece in (start..end).step_by(PIECE) {
                let piece_end = (piece + PIECE).min(end);
                if a[piece..piece_end] != b[piece..piece_end] {
                    match ranges.last_mut() {
                        Some(last) if last.1 == piece => last.1 = piece_end,
                        _ => ranges.push((piece, piece_end)),
                    }
                }
            }
        }
        let bytes: usize = ranges.iter().map(|(start, end)| end - start).sum();
        lines.push(format!(
            "differs {name} blocks {blocks} ranges {} bytes_in_them {bytes}",
            ranges.len()
        ));
        // In a short range, which words differ: only their addresses
        let words: Vec<String> = ranges
            .iter()
            .filter(|(start, end)| end - start <= WORDS)
            .flat_map(|&(start, end)| (start..end).step_by(4))
            .filter(|&at| a.get(at..at + 4) != b.get(at..at + 4))
            .map(|at| format!("{at:#x}"))
            .collect();
        if !words.is_empty() {
            lines.push(format!("differs {name} words {}", words.join(",")));
        }
        for &(start, end) in ranges.iter().take(RANGES) {
            lines.push(format!(
                "differs {name} {start:#x}+{:#x} hash {:016x} {:016x}",
                end - start,
                hash(&a[start..end]),
                hash(&b[start..end])
            ));
        }
    }
    lines
}

/// A PNG file of a picture with four bytes for each dot, without compression, so that it needs no library: its data is in stored blocks
/// of DEFLATE (RFC 1950, 1951 and the PNG specification).
fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(!0u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                if crc & 1 != 0 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 }
            })
        })
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend(kind);
        out.extend(data);
        let sum = crc(&out[start..]);
        out.extend(sum.to_be_bytes());
    }
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgba.chunks(row.max(1)).take(height as usize) {
        raw.push(0);
        raw.extend(line);
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(0xFFFF).collect();
    for (at, block) in blocks.iter().enumerate() {
        zlib.push(u8::from(at + 1 == blocks.len()));
        let length = block.len() as u16;
        zlib.extend(length.to_le_bytes());
        zlib.extend((!length).to_le_bytes());
        zlib.extend(*block);
    }
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65_521;
        (a, (b + a) % 65_521)
    });
    zlib.extend((b << 16 | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut header = Vec::new();
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// The model's state of each RDRAM chip.
fn print_chips(console: &Console) {
    for (at, chip) in console.rdram_chips().iter().enumerate() {
        println!(
            "rdram_chip {at} id {} on {} readable {} late_bytes {}",
            chip.place, chip.on, chip.readable, chip.delay_late
        );
    }
}

/// The accesses to devices and the PIF before the boot ended: never their values.
fn print_accesses(probe: &Probe, count: usize) {
    let mut lines = String::new();
    print_accesses_to(probe, count, &mut lines);
    print!("{lines}");
}

/// The lines of [`print_accesses`], written to `lines`.
fn print_accesses_to(probe: &Probe, count: usize, lines: &mut String) {
    use std::fmt::Write as _;
    for access in probe.accesses.iter().take(count) {
        let kind = if access.write { "write" } else { "read" };
        let chip = match access.chip {
            Chip::NotRdram => String::new(),
            Chip::Nobody => " chip none".into(),
            Chip::All => " chip all".into(),
            Chip::One(chip) => format!(" chip {chip}"),
        };
        let register = access.register.map(|name| format!(" register {name}")).unwrap_or_default();
        let modes: Vec<&str> = [(1, "repeat"), (2, "upper"), (4, "ebus")]
            .iter()
            .filter(|(bit, _)| access.modes & bit != 0)
            .map(|(_, name)| *name)
            .collect();
        let modes =
            if modes.is_empty() { String::new() } else { format!(" modes {}", modes.join("+")) };
        let _ = writeln!(
            lines,
            "access cycle {} address {:#010x} bytes {} {kind}{chip}{register}{modes}",
            access.at, access.address, access.bytes
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn a_held_range_presses_again_in_each_period_of_it() {
        let run = parse(&arguments("--hold 10-40/20:a+z --hold 5-6:-80,127 game")).unwrap();
        let [again, stick] = run.held[..] else { panic!("{:?}", run.held) };
        assert_eq!(again.buttons, button("a").unwrap() | button("z").unwrap());
        let held: Vec<u64> = (0..60).filter(|&frame| again.holds(frame)).collect();
        assert_eq!(held, [10, 11, 12, 13, 14, 30, 31, 32, 33, 34]);
        assert_eq!((stick.stick, stick.buttons), (Some((-80, 127)), 0));
        assert!(stick.holds(5) && stick.holds(6) && !stick.holds(7));
        for wrong in ["10:a", "10-20:nothing", "10-20:1,200", "10-20"] {
            assert!(Held::parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn words_for_the_unknown_memories_go_where_their_offsets_say_in_big_endian_order() {
        let run = parse(&arguments(
            "--unknown-imem 0=0x12345678 --unknown-imem 0xFFC=1 --unknown-dmem 0x3C=0xFFFFFFFF game",
        ))
        .unwrap();
        let unknown = &run.options.unknown;
        assert_eq!(unknown.imem[..4], [0x12, 0x34, 0x56, 0x78]);
        assert_eq!(unknown.imem[0xFFC..], [0, 0, 0, 1]);
        assert_eq!(unknown.dmem[0x3C..], [0xFF; 4]);
        assert!(unknown.imem[4..0xFFC].iter().all(|&byte| byte == 0));
        for wrong in [
            "--unknown-imem 2=1",
            "--unknown-imem 0x1000=1",
            "--unknown-dmem 0x40=1",
            "--unknown-imem 0=0x100000000",
        ] {
            assert!(parse(&arguments(&format!("{wrong} game"))).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_comparison_names_what_differs_and_never_shows_a_value() {
        let snapshot = |register: u64, byte: u8| n64emu_core::Snapshot {
            cycle: 7,
            registers: vec![("t0".into(), register), ("t1".into(), 5)],
            memories: vec![
                ("rdram".into(), {
                    let mut memory = vec![0; 0x3000];
                    memory[0x1234] = byte;
                    memory[0x2F00] = byte;
                    memory
                }),
                ("imem".into(), vec![1; 16]),
            ],
        };
        let lines = differences(&snapshot(0x1234_5678, 0xAB), &snapshot(0x0BAD_F00D, 0xCD));
        assert_eq!(
            lines[..3],
            ["cycles 7 7", "differs t0", "differs rdram blocks 2 ranges 2 bytes_in_them 32"]
        );
        assert_eq!(lines[3], "differs rdram words 0x1234,0x2f00");
        assert!(lines[4].starts_with("differs rdram 0x1230+0x10 hash "));
        assert!(lines[5].starts_with("differs rdram 0x2f00+0x10 hash "));
        assert_eq!(lines.len(), 6);
        for value in ["12345678", "305419896", "badf00d", "195948557", "ab", "cd", "171", "205"] {
            assert!(
                lines
                    .iter()
                    .all(|line| !line.split([' ', ',', '+']).any(|word| word.ends_with(value))),
                "{value}"
            );
        }
        assert!(differences(&snapshot(1, 2), &snapshot(1, 2)) == ["cycles 7 7"]);
    }

    #[test]
    fn memory_hashes_are_asked_for_by_start_and_length() {
        let run =
            parse(&arguments("--memory-hash 0x300000+0x100000 --memory-hash 0+64 game")).unwrap();
        assert_eq!(run.memory_hashes, [(0x30_0000, 0x10_0000), (0, 64)]);
        assert!(parse(&arguments("--memory-hash 0x300000 game")).is_err());
    }

    #[test]
    fn only_reads_of_unknown_words_before_any_write_to_them_are_listed() {
        let access = |address, bytes, write| n64emu_core::Access {
            at: 0,
            address,
            bytes,
            write,
            hash: 0,
            chip: Chip::NotRdram,
            register: None,
            modes: 0,
        };
        let accesses = [
            access(0x0400_0040, 4, false), // the boot code itself: known
            access(0x0400_1004, 4, true),
            access(0x0400_1004, 4, false), // written first
            access(0x0400_1000, 4, false),
            access(0x0400_1000, 4, false), // listed once
            access(0x0400_1006, 2, true),
            access(0x0400_1004, 8, false), // 1008 to 100B were not written
            access(0x0400_003C, 1, false),
            access(0x0400_2000, 4, false), // neither memory
        ];
        assert_eq!(unwritten_reads(&accesses), [0x0400_1000, 0x0400_1008, 0x0400_003C]);
    }
}
