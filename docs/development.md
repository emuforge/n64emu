# Development

You need the Rust toolchain pinned in `rust-toolchain.toml`. **n64emu builds for Linux (x86-64 and
arm64, glibc and musl), macOS (Apple silicon `arm64`), iOS (`arm64`), Windows (`x86_64`),
Android (`arm64`), and WebAssembly (`wasm32-unknown-unknown`).** The recompilers' code heap
(`n64-jit`) uses `forge-jit-memory` (Linux/Android x86-64 and AArch64, macOS AArch64); on hosts
without JIT memory support, the interpreters run alone. `CPU mode = Fast (HLE)` uses
`n64-vr4300-jit` on x86-64 Unix hosts and the portable direct-RDRAM `fast_hle` interpreter on
WebAssembly.

```
cargo build --release
cargo test --workspace
tools/check.sh          # everything CI runs; before every push
tools/check.sh clippy   # only one of its parts: format, clippy, tests, bins, licenses or markdown
```

`tools/check.sh` also needs two tools:

```
cargo install --locked cargo-deny
cargo install --locked --git https://github.com/emuforge/forge forge-docs
```

## The RDP needs Vulkan

The console's RDP runs on Vulkan 1.1. **The core, without a name, takes a device that runs on the CPU** (Mesa's llvmpipe, `mesa-vulkan-drivers` on
Debian), and never the first one that it finds. **The app's GPU setting is Automatic by default:** a discrete GPU, or else an integrated one, or
else the CPU's device. The core reads no environment variable. These are for whoever runs it:

- **Tests:** the core's own tests use a stand-in for the RDP and need no GPU. Those of the real RDP (`real_rdp`) and of the app's layer need a device
  of the CPU type, and print a note and pass without one. To cover the RDP, have llvmpipe there, and keep its tests on it and Mesa's shader cache apart:

  ```
  export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json   # only llvmpipe is seen
  export MESA_SHADER_CACHE_DIR=$PWD/target/shader-cache          # not your own cache
  cargo test --workspace
  ```

- **A real GPU** is chosen by its name, or a part of it that only one device has: `GPU` in the app's menu, `gpu =` in its `settings.txt`, or
  `--gpu NAME` in the developer program. The name that is wrong says which devices there are.
- **On macOS (Apple silicon),** the RDP runs through MoltenVK (Vulkan on Metal). The packaged `n64emu.app` carries `libMoltenVK.dylib` in
  `Contents/Frameworks`, which `n64-rdp` loads before any system Vulkan loader. When running binaries directly from `target/`, install Homebrew's
  `molten-vk` (and optionally `vulkan-loader`).
- **Pictures with no copy** need the RDP and the window's OpenGL on the same device and driver, with `VK_KHR_external_memory_fd` and
  `VK_KHR_external_semaphore_fd` there and `GL_EXT_memory_object_fd` and `GL_EXT_semaphore_fd` in OpenGL ([the RDP](hw/rdp.md)). llvmpipe
  cannot share, and macOS's window draws with Metal, so there and under Xvfb the picture is read back once.

### Vulkan's validation layers

They need the package `vulkan-validationlayers` (Debian's name). These lines go in a file `vk_layer_settings.txt`; without the last one, a missing barrier between
shaders is not reported:

```
khronos_validation.validate_sync = true
khronos_validation.syncval_submit_time_validation = true
khronos_validation.syncval_shader_accesses_heuristic = true
```

```
export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
export VK_LAYER_SETTINGS_PATH=/path/to/vk_layer_settings.txt
MESA_SHADER_CACHE_DIR=$PWD/target/shader-cache cargo test --release -p n64-rdp -- --nocapture
n64emu-dev --gpu NAME --frames 90 --scale 4 --scaled-pictures GAME
```

Look for `VUID-` and `SYNC-` in the output, as the tests pass even when there are messages.

The tests of `n64-rdp-raster` need a GPU that they are told by its Vulkan name, and fail when it is not there. Without the name, those that need a GPU
skip themselves and count as passed:

```sh
N64_RASTER_TEST_DEVICE="Intel(R) Graphics (ADL-N)" cargo test -p n64-rdp-raster -- --nocapture
```

## The app

```
cargo build --release -p n64emu
target/release/n64emu GAME.z64
```

A game is a `.z64`, `.n64` or `.v64` file, or a `.zip` with one. `--help` has the keys and the options, which are forge's for every app. Saves,
states, screenshots, `settings.txt` and `controls.txt` are in `~/.local/share/n64emu`, or in `--data-dir`. Controller Paks are the player's own, in
`cards/`, one for each port. **The first start of a game can take some seconds** while its security chip is found out. It is then kept in the game's save.
Each game's hot code for the RSP's recompiler (`hot/`) and its list of the RDP's shaders (`shaders/`) are kept there too. They are compiled
before the first frame.

The app and the lab take forge from its repository, at the commit that the workspace manifests pin.

To run it without a screen, for a test: `xvfb-run -a target/release/n64emu GAME --frames 120 --screenshot-at 100`, with `WAYLAND_DISPLAY` unset so
that its window opens there.

## The libretro core

```
cargo build --release -p n64emu -p n64emu-libretro
target/release/n64emu --install-libretro ~/.config/retroarch/cores
```

`apps/n64emu-libretro` makes the libretro core, `target/release/libn64emu_libretro.so` on Linux, from forge's adapter and the app's core.
`--install-libretro DIR` copies it, unchanged, as `n64emu_libretro.so`, with its `.info`, into a front end's folder of cores. forge's
`forge-libretro-check LIBRARY GAME --frames N --picture FILE.png` plays it without a window, and checks its frames, a state, and loading it again.
For Android: `cargo ndk -t arm64-v8a -P 30 build --release -p n64emu-libretro`.

**The RDP makes its own Vulkan device there too,** as the core option `n64emu_gpu` says (Automatic by default), and each picture is read back once
and given to the front end as plain pixels. libretro's interface for drawing on the front end's GPU is not used. What reading the pictures
back costs was measured with `n64emu-dev --gpu Arc --frames 900` on one game, without pictures and with `--pictures --pictures-late`, in two
rounds each, on an Intel Arc A750 while the computer was busy with other work: 0.1 and 2.1 ms more of the CPU in a frame. That is within the
noise of that computer, so it says only that the cost is small.

## The WebAssembly compare lab

`apps/n64emu-wasm-compare` (built on `forge-wasm-compare`) compares the WebAssembly `"N64R"`
command-packet + WGSL shader path (`apps/n64emu-wasm/n64emu-gpu.mjs`) directly against exact
desktop Vulkan `n64-rdp` without launching a browser, computing per-frame PSNR, MAE, and 3-panel
diff PNGs:

```
cargo build --release -p n64emu-wasm-compare
target/release/n64emu-wasm-compare --gpu "RTX 3060" --frames 750 --sample-every 75 ROM_DIR/*.zip
```

Useful flags:

- `--full-wasm`: runs `PacketConsole` (`fast_hle` CPU + `n64-rsp-hle` + `PacketRdp`) alongside
  desktop `Console`, feeding 1x linear GPU-to-RDRAM `"N64F"` framebuffer writebacks into RDRAM
  (disable with `--no-writeback` for A/B testing CPU-readback effects such as Mario Kart 64's
  Luigi Raceway jumbotron or Perfect Dark's blurred lobby menus). Combine with
  `--play-inputs FILE` to drive scripted button and stick sequences past menus into gameplay.
- `--sweep-health [--threads N] [--frames N] DIR...`: multi-threaded headless `PacketConsole`
  health sweep across a retail ROM directory (automatically skipping non-retail dumps such as
  betas, prototypes, demos, kiosks, unlicensed, and aftermarket releases and deduplicating
  regions), flagging titles with stalled frames, missing audio, or zero RDP draw ops.
- `--savestate PATH`: loads a desktop `EMUFORG` `.state` file or raw core savestate into both
  consoles (`--clear-fb` zeroes RDRAM color targets on first sighting to simulate a cold WASM
  boot; `--roundtrip-state` additionally saves from `PacketConsole` and reloads into desktop
  `Console` to verify bidirectional savestate portability).
- `--scale 1..4`: compares upscaled rendering and 1x `"N64F"` downsampled writeback.
- `--record-traces DIR [--threads N] [--play-inputs FILE]`: multi-threaded CPU-only harvester
  that records replayable `.rdpt` RDP command + sparse RDRAM texture page traces across a ROM
  library (`--play-inputs tools/play-inputs.txt` drives games into 3D gameplay).
- `--mem-compare [--bisect] [--bisect-min N] [--save-all-diffs] TRACES...`: replays `.rdpt` traces
  through exact `n64-rdp` and `PacketRdp` + literal `WGSL_RDP` at 1x, comparing GPU color and depth
  attachments directly against RDRAM bytes with a 3x3 interior-pixel filter and automatic `log2(N)`
  draw-command bisection.
- `--audit-states TRACES...`: harvests every unique 1/2-cycle `(SetOtherModes, SetCombineMode)`
  tuple across `.rdpt` traces and validates each against exact `n64-rdp` on a 16x16 probe.

## The developer program

```
cargo build --release -p n64emu-dev
target/release/n64emu-dev --frames 600 --hashes GAME.z64
target/release/n64emu-dev program:rsp-rounds --cic 6102 --frames 3
```

It has no window and prints only numbers: how the game started, what the RCP did, the processor's stops, and with `--hashes` the hashes of the
memory, the sound, the state and the picture after each frame. **It never prints a value that a game read or wrote.** The table at the top of
`apps/n64emu-dev/src/main.rs` has all of its options, and an option that it does not know prints a short list of them. `program:NAME` runs one of
the core's own test programs, and `-` reads the game from standard input. The options that are used the most:

| Options | What they are for |
|---|---|
| `--frames N`, `--seconds S`, `--gpu NAME` | how long it runs, and the RDP's device (without one, llvmpipe) |
| `--hashes`, `--screenshot FRAME:PATH` | comparing two builds frame by frame, and a picture for a person to look at |
| `--region`, `--memory`, `--save`, `--cic`, `--own_start` | the core's settings for developers, by the ids of their values |
| `--no-rsp-jit`, `--rsp-jit-lockstep` | the RSP's interpreter alone, or each block of its recompiler compared with the interpreter. Only the speed may differ |
| `--cpu-hle`, `--rsp-hle`, `--hle`, `--cpu-hle-lockstep`, `--fast-hle`, `--fast-hle-lockstep`, `--cpo N` | optional fast HLE CPU dynarec (`n64-vr4300-jit`), portable direct-RDRAM fast HLE interpreter (`fast_hle`), Counter Factor override (`--cpo`), and RSP microcode HLE (`n64-rsp-hle`), plus lockstep verification against the LLE VR4300 interpreter ([verifying HLE](#verifying-hle-against-lle)) |
| `--rdp-hle` | the pictures of `--scale`, `--scaled-pictures` and `--screenshot-scaled` come from the raster renderer. The hashes of `--hashes` stay the same, which shows that nothing exact depends on it |
| `--gfx-probe FILE` | gives a game's own graphics microcode display lists of ours, and prints the RDP commands that the exact RSP makes of them beside those of the HLE. The format is in `crates/n64-rsp-hle/src/probe.rs`. The file holds only values that its writer chose, so nothing of the game is shown |
| `--exact-waits`, `--each-rsp-step`, `--no-lead` | the exact way, without passing the processor's waits, without the RSP's lead, or with a stop at each of the RSP's steps. Only the speed may differ, and a check compares them |
| `--quantum N` | **inexact:** longer pieces for the RSP, to measure what they could give |
| `--calls`, `--rsp-counts`, `--rsp-spins`, `--rdp-waits`, `--gpu-times`, `--frame-times` | counters and per-frame timings for speed work ([the scheduler](hw/scheduler.md)). They change nothing that comes out |
| `--hot PATH`, `--shader-list PATH`, `--pace HZ`, `--pictures`, `--pictures-late` | running as the app does: hot code and shaders compiled ahead, the app's frame rate, and its pictures |
| `--scale 1\|2\|4`, `--scaled-pictures`, `--screenshot-scaled FRAME:PATH` | the render scale (`--scaled-pictures` also follows `--pictures-late`) |
| `--trace FROM-TO` | hashes of each part's calls, to find where two runs part |
| `--registers`, `--accesses N`, `--exceptions`, `--chips`, `--unknown-*`, and the options for RDRAM's guesses | finding what a boot code needs, by addresses, times and hashes only |
| `--compare`, `--compare-frames`, `--own-start-wait`, `--own-start-try` | [comparing two starts](#comparing-two-starts) |
| `--isviewer` | IS-Viewer 64, for our test programs only, never for games |
| `--press FRAME:BUTTON`, `--hold FROM-TO[/EVERY]:BUTTONS\|X,Y`, `--inputs FILE` | controller 1's buttons and stick by frames, on the command line or from a file |
| `--state FILE`, `--save-state FRAME:PATH` | start from a savestate (an app slot's `.state` file, or one that `--save-state` wrote), and write the core's state after a frame: to get to a hang in seconds |
| `--rcp-status` | at the end, the status bits of the RSP, the RDP and the MI, which show whether a task is stuck; never game data |

### Comparing two starts

`--compare own_start=always` runs a game to its entry twice, with its own boot code and with
[our own start](hw/controllers-and-pif.md#our-own-start), which then waits as long as the first run took, and prints only where they differ:

```
n64emu-dev --own_start off --compare own_start=always GAME.z64
n64emu-dev --own_start off --compare own_start=always --compare-frames 600 GAME.z64
n64emu-dev --own_start off --compare own_start=always --own-start-try ri_error=5 GAME.z64
```

A line names a register (`differs RI_REFRESH`), or a range of a memory with the hashes of both (`differs rdram 0x300+0x20 hash … …`), and in a
range of up to 64 bytes the addresses of the words that differ. **It never prints a value** of a register, of RDRAM, the ROM, IMEM, DMEM or the
PIF, or an instruction, and neither may any other tool or log for this work: a value is found by trying a guess with `--own-start-try`
(`n64_pif::boot::OwnStart::try_value` names the parts), and seeing whether the difference goes away. `--compare-frames N` compares both runs
again after N frames. `--own-start-wait CYCLES` sets how long our start waits, so that `--hashes` of the two can be compared frame by frame.

`--screenshot FRAME:PATH` writes the picture after a frame as a PNG file, for a person to look at.

### Verifying HLE against LLE

Because `n64emu-dev` contains both the LLE VR4300 interpreter / LLE RSP and the optional HLE modes (`--cpu-hle`, `--rsp-hle`, `--hle`) in the same binary, HLE changes are verified in two complementary layers:

1. **Block-level CPU lockstep (`--cpu-hle-lockstep`, alias `--cpu-jit-lockstep`) and portable fast HLE lockstep (`--fast-hle`, `--fast-hle-lockstep`, `--cpo N`):** disables inter-block chaining in `FastmemJit`, snapshots CPU state and shadow RDRAM before each compiled block, replays the exact same instructions in the LLE VR4300 interpreter (draining the LLE write buffer and D-cache), and stops immediately with `result cpu-hle-differs` on the first differing GPR, HI/LO, FPR, `FCR31.C`, PC, CP0 exception register, MMIO bus access, or dirty 4 KiB RDRAM page. For the portable direct-RDRAM `fast_hle` interpreter used on WebAssembly, `--fast-hle` runs it directly in `n64emu-dev` (with optional `--cpo N` cycles-per-instruction) and `--fast-hle-lockstep` verifies it instruction by instruction against LLE (`result fast-hle-differs`). Because the replay starts from the same pre-block state, HLE cycle-timing drift does not cause false positives, and mismatches report only PCs, opcode/funct pairs, addresses, and XOR `diff_bits` (never raw game values).

   Run lockstep in two phases: from frame 0 to verify boot/IPL3 and early OS init, and from an `Accurate`-mode savestate (`--save-state` + `--state`) around frame 240 to exercise live 3D loops, FPU rounding modes, KUSEG TLB mappings, and exception handlers:

   ```sh
   # Cold boot lockstep
   n64emu-dev --gpu Arc --frames 90 --seconds 15 --cpu-hle-lockstep GAME.z64

   # Post-boot lockstep from an Accurate savestate
   n64emu-dev --gpu Arc --frames 240 --save-state 240:mid.state GAME.z64
   n64emu-dev --gpu Arc --state mid.state --frames 15 --seconds 10 --cpu-hle-lockstep GAME.z64
   ```

   Lockstep applies four targeted architectural tolerances where fastmem intentionally differs from a cycle-exact cache/FPU pipeline: `FCR31` IEEE sticky flags (`0x0003_F07C`) when a block executes `CFC1 $31` (inline SSE2 does not update sticky flags), `CACHE 0x0D` (`Create_Dirty_Exclusive_D`, which allocates an uninitialized dirty D-cache line), cached write-allocate refills past RDRAM end (`>= rdram_size`), and 4 KiB pages written asynchronously mid-block by RCP/DMA (for example, RSP `lead()` DMA triggered inside an MMIO read). When a game passes `--cpu-hle-lockstep` cleanly yet hangs in `--cpu-hle`, use `--compare cpu_hle=on --compare-frames N` to inspect whether it relies on D-cache coherency or cycle-exact timing.

2. **Many games in each mode:** HLE changes the CPU's and the RSP's timing on purpose, so the hashes of the memory differ even in games that
   run well. [`tools/hle-compare.py`](#comparing-modes-and-builds) compares what they do instead.

3. **Investigating a gameplay savestate (`--state`, LLE vs HLE):** fixed-frame intro sweeps cannot reach mid-game effects (camera/HUD readbacks, boss shaders, late microcode switches). When a player reports a gameplay bug and provides a `.state` file (never modify or copy the player's ROM or savestate files), isolate the subsystem in four short runs from the same `--state`:

   ```sh
   n64emu-dev --gpu Arc --state slot0.state --frames 30 --screenshot 30:acc.png --audio-pcm acc.pcm GAME.z64
   n64emu-dev --gpu Arc --state slot0.state --frames 30 --screenshot 30:cpu.png --cpu-hle GAME.z64
   n64emu-dev --gpu Arc --state slot0.state --frames 30 --screenshot 30:rsp.png --audio-pcm rsp.pcm --rsp-hle GAME.z64
   n64emu-dev --gpu Arc --state slot0.state --frames 30 --screenshot 30:hle.png --hle GAME.z64
   n64emu-dev --gpu Arc --state slot0.state --frames 20 --seconds 20 --cpu-hle-lockstep GAME.z64
   ```

   Compare `cpu.png` and `rsp.png` against `acc.png` (amplified pixel diff heatmaps, bounding box of differing pixels, `rdp_commands` counts, and `rsp_hle` / `rsp_hle_ucode` lines), and compare `rsp.pcm` against `acc.pcm` (signed 16-bit LE stereo PCM: RMS amplitude ratio and FFT cross-correlation lag) to verify audio HLE accuracy quantitatively. If `cpu.png` differs while `--cpu-hle-lockstep` reports `error none`, the divergence is a timing, D-cache coherency, or CPU-to-RDP framebuffer synchronization issue rather than a CPU instruction bug; if only `rsp.png` differs, inspect the `rsp_hle` unknown-opcode / RDP command delta and zoomed region crops against `acc.png`.

4. **Task by task (`--rsp-hle-compare`):** the LLE RSP runs the game, and every graphics and audio task also goes through HLE from the same memory, so
   timing makes no difference. Triangles are paired in their order: `same` have the same bits, `close` differ by at most 2 colour levels, a quarter of a
   texel and 8 depth units, `off` by more, and `wrong` adds those that only one side drew. The `rsp_hle_compare_worst` lines give the tasks to look at first.

   ```
   n64emu-dev --gpu Arc --frames 600 --rsp-hle-compare GAME.z64
   n64emu-dev --gpu Arc --state mid.state --frames 60 --rsp-hle-compare GAME.z64
   ```

### Comparing modes and builds

`tools/hle-compare.py` runs a list of games in several modes of `n64emu-dev`, or in several builds of it, and says where they differ. It needs
Python with NumPy and Pillow, and `perf` for the costs. It only reads the games. **Its results have pictures of the games, so `--out` is outside
the repository.**

```sh
tools/hle-compare.py titles GAMES > games.txt                                        # the newest USA release of each title
tools/hle-compare.py run --out OUT --games GAMES --list games.txt --build target/release/n64emu-dev
tools/hle-compare.py run --out OUT --games GAMES --list games.txt --build old=PATH --build new=PATH --modes rsp,hle
tools/hle-compare.py report --out OUT                                                # short lists, and OUT/runs.tsv with each run
tools/hle-compare.py sheet --out OUT --to sheet.png GAME...                          # where the pictures are the furthest apart
tools/hle-compare.py sheet --out OUT --last rsp --to last.png GAME...                # the last pictures, and their difference
```

**While working on a part, `quick` runs one of the short sets** in `tools/compare-sets.txt`, in a minute or two with two runs at once: `cpu-hle-stops`,
`cpu-hle-speed`, `gfx-f3d`, `gfx-other`, `audio` or `accurate`. Each has the games in which a comparison over the USA titles found something. With
`--against` it compares the same modes of two builds, else the set's modes with Accurate:

```sh
tools/hle-compare.py quick gfx-f3d --out OUT --games GAMES --build target/release/n64emu-dev
tools/hle-compare.py quick gfx-f3d --out OUT2 --games GAMES --build target/release/n64emu-dev --against PATH
```

`run` starts no new run after `--budget` seconds (55), exits with 3 when something is left, and goes on from there the next time. The modes are
`acc` (Accurate), `cpu`, `rsp` and `hle` (both). The first variant is what the others are compared with, or the one that `--base` names. With two
builds, `report --by-mode` compares each mode of the second with the same mode of the first. That finds what changed for a player; whether
Accurate is still the same in every frame is for `--hashes` to say.

A result is kept until the build, the frames or the options change; then that run is made again. Each game is started once more at first to
learn its security chip, which every run is then given with `--cic`. Without that, trying out the chips before the first frame is a part of what
is measured, and for a 6106 game it is several times the cost of the run itself.

What the lists say, and what they do not:

- **What stops or draws less** goes by the result, the RDP's full syncs, the pictures that show something, and when the picture last moved.
  Fewer syncs can also be a game that loads for longer. The same list the other way round shows where the base is the one that stops.
- **Costs** are user instructions and cycles. On a busy computer only the instructions can be trusted.
- **Pictures** are taken every 10 frames, and each is compared with the nearest one of the base within `--window` frames (100), at 160x120, so a
  shift in time counts little. A moving scene is still a little apart, so look at the sheet before calling it a fault.
- **Sound** is compared by its level, by its loudness over time, and by its spectrum. No recording is kept.
- **Microcodes that fall back** to the RSP are listed by the hashes that `n64-rsp-hle` prints and the games that had them.

Intros show little of a game. `tools/play-inputs.txt` has buttons and frames that take some games into play, and `states` plays them with
Accurate and keeps a savestate of each there. `run` then compares the modes from those, with the inputs that follow:

```sh
tools/hle-compare.py states --out STATES --games GAMES --build target/release/n64emu-dev
tools/hle-compare.py run --out OUT --games GAMES --states STATES --shots-from 10 --frames 300 --build target/release/n64emu-dev
```

An input is `FROM-TO[/EVERY]:WHAT`, as `--hold` of `n64emu-dev` takes it: `10-900/40:start` presses Start every 40 frames, and `1-200:0,80` holds
the stick forward. **A state is only right with the file that `games.tsv` beside the states names for it:** `n64emu-dev` does not notice another revision of the game,
which then crashes or stops. The inputs go by frames, so a change to Accurate's timing can make one miss: look at the pictures beside the savestates.

## The audio lab

`audio_lab` learns what an audio microcode's commands do, from inputs and outputs alone. It runs a game to a frame, finds the audio tasks in
RDRAM, and gives lists of commands to an RSP of its own, which runs the game's microcode. After each command it compares DMEM and RDRAM with
`n64-rsp-hle`'s.

```sh
cargo build --release -p n64emu-dev --example audio_lab
target/release/examples/audio_lab tasks GAME 500,600   # the tasks, and how many there are of each command
target/release/examples/audio_lab eachv GAME 500,600   # each command of the game's own lists
target/release/examples/audio_lab madev GAME 500       # 4,000 random commands with random data
```

`eachv` is what counts for a game. `madev` finds what no list in these frames has, and also reports commands that a microcode does not have.
Tasks are taken from RDRAM as it is at the end of a frame, so some of the sound data can have changed since they ran; `--rsp-hle-compare`
compares each task when it runs.

## The lab

```
cargo build --release -p n64emu-lab
target/release/n64emu-lab identify GAME|FOLDER...
target/release/n64emu-lab sweep GAME|FOLDER... --jobs N --out DIR
```

It is forge's lab of stepped consoles, and `help` lists what it does. It runs only the releases in `apps/n64emu-lab/games.tsv`, each in a process of
its own. `identify` gives the line's first field: the SHA-1 of the game's data in the console's byte order. **The list is made from a folder of No-Intro's files** by
`tools/choose-games.py`, from what `identify` prints: it keeps retail releases and leaves out what the harness's rules leave out, by the tags in
the files' names. **Its RDP runs on the machine's GPU** (a discrete one,
else an integrated one), and on a device of the CPU type only when there is none, as a sweep there takes many times as long. Set
`MESA_SHADER_CACHE_DIR` as for the tests. With one GPU, 8 jobs keep it busy without crowding it.

## The macOS app

`n64emu.app` targets Apple silicon (`arm64`) on macOS 12 and later. It bundles Homebrew's `libMoltenVK.dylib` in `Contents/Frameworks` (with its
Apache-2.0 license in `Contents/Resources/licenses/MoltenVK-LICENSE`) and `libn64emu_libretro.dylib` beside the binary in `Contents/MacOS`. The
window draws with Metal (`forge-app`). To build the archive locally on an Apple silicon Mac with Homebrew's `molten-vk` installed:

```sh
ARCHS=arm64 MOLTENVK=brew ../forge/release/build-macos.sh .
```

The archive is written to `target/release-macos/dist/n64emu-<commit>-local-arm64-macos.zip`, signed ad hoc. A release signed with a Developer ID
and the hardened runtime needs `packaging/macos/n64emu.entitlements` (`com.apple.security.cs.allow-jit` for the RSP recompiler).

## The Android app

The app is a library (`apps/n64emu/src/lib.rs`), which forge's activity runs on Android, and which a front end with several cores links (`CORE`, without the `activity` feature). Every pre-release has the APK (`n64emu-<commit>-arm64-android.apk`), signed with emuforge's key for apps installed by hand. To build it, with the Android SDK, its NDK, the `aarch64-linux-android` target and `cargo-ndk`:

```sh
../forge/tools/android-apk.sh n64emu org.emuforge.n64emu n64emu target/android/n64emu.apk
adb install -r target/android/n64emu.apk
```

Started from its icon, it asks for a game with the system's file picker, and reads only that file. `adb shell am start -n org.emuforge.n64emu/org.emuforge.app.ForgeActivity --esa args '<game>,--log,debug'` starts it with a game in its own folder on the phone (`/sdcard/Android/data/org.emuforge.n64emu/files`, where `log.txt` is too). The icon is `packaging/android`, which `../forge/tools/android-icon.sh assets/logo/n64emu-icon.svg` makes from the logo.

## This documentation

All documentation lives in `docs/` as plain Markdown and is checked by `forge-docs check .`.
Follow [the documentation guide](https://github.com/emuforge/harness/blob/main/guides/documentation.md),
and keep `docs/` (including [Performance](performance.md) and [Releases](releases.md)) in sync with
code and release changes. To browse Rustdoc locally, run `cargo doc --workspace --no-deps --open`.

## Test programs

Other people's test programs run on `n64emu-dev` as closed boxes: their source is not where any rule of n64emu
comes from. A program may run only when its license and everything that it bundles allow it, and when it boots
with libdragon's own IPL3 (Unlicense): any other boot program could be the console maker's.
[`tools/tests/ipl3.py`](../tools/tests/ipl3.py) checks that by hashes, and never shows a byte of a ROM.

```
export N64_TESTS=/path/to/tests       # outside the repository; nothing in it is committed
tools/tests/fetch.sh                  # downloads or builds them at the commits below
tools/tests/run.sh                    # runs them; --details also prints what they printed
```

`run.sh` gives each test one verdict: `missing`, `refused` (not libdragon's IPL3), `could_not_start`, `failed`,
`passed`, `record` (our measurement programs) or `no_verdict`, and ends with `run: finished`. It exits 1 when a
test failed and 3 when none failed but one could not start. Logs are in `$N64_TESTS/logs/`.

| Program | Commit | License | What it bundles | Results from a console | May |
|---|---|---|---|---|---|
| [nemu64-test](https://github.com/thelemmy/nemu64-test) | `9a8b9f7d94ee` | MIT | libdragon's IPL3 r7 through nust64 0.4.1 (MIT; its three IPL3 files are the same git blobs as libdragon's r6 and r7). Rust crates. `src/tests/arithmetic/nemu_port.rs` ("Port Nemu's arithmetic tests over", code-generated from another test framework) and `src/tests/rsp/op_vmov_vrcp.rs` (said to use tables ported from ares, ISC) | not stated; its `Cargo.toml` names tests that are unstable on hardware | run, here and in CI. Those two files are never opened, and their tests' expected values are no source |
| [snapper64](https://github.com/HailToDodongo/snapper64) | release v1.0.0, `b39ee7e2657d` | MIT | libdragon preview with its IPL3 r10. 7,094 reference pictures | yes: its README says that they are dumped on a console | run, here and in CI |
| [N64-CPU-Tests](https://github.com/Thar0/N64-CPU-Tests) | `fca9f40600f3` | CC BY-SA 4.0 | data only: code, a first and a final memory state for each case. The source that made them is not published | yes, the final states, by its README | use as data, with credit; it needs a loader of ours |
| [rsp_inval_instrs](https://github.com/sauraen/rsp_inval_instrs) | `25b99a467149` | Unlicense | libdragon. Its README: "does not contain or depend on any Nintendo code" | its findings, by its README | run when built here |
| [SaveTest-N64](https://github.com/meeq/SaveTest-N64) | `74235925e30d` | Unlicense | libdragon. Its prebuilt `savetest.z64` is from 2022, before libdragon had its own IPL3 | run on flashcarts, by its README | run only when built again here; the prebuilt ROM is never used |
| [RDP-Timing-Tests](https://github.com/Thar0/RDP-Timing-Tests) | `a81ced93b28d` | MIT | libdragon | `sample_results.txt`, from the author's console | run when built here. It measures, and sends its numbers over a flashcart's USB |
| libdragon's `tests/` | preview `f26e1c16145e` | Unlicense | libdragon and the third-party code in it, whose licenses were not all checked | no | run when built here; CI after those licenses are checked |
| [n64-systemtest](https://github.com/lemmy-64/n64-systemtest) | `196f54211732` | MIT | as nemu64-test | as nemu64-test | not needed: its README says that nemu64-test replaces it |
| [n64_pi_dma_test](https://github.com/rasky/n64_pi_dma_test) | `fea460b063f6` | none found | | yes, by its README | **not used:** no license |

Five other collections of tests have boot code files of unknown origin, some of them named like the maker's
(PeterLemon/N64, Dillonb/n64-tests, bigbass1997/n64-tests, N64-Cache-Emulation-Tests, n64-asm-timing): they are
not used, and nothing of them is built or run. Repositories with an emulator's code in them are not used either.

**Building.** nemu64-test's own CI builds of that commit (GitHub run 34256763312) can be downloaded until
2026-12-07, and `fetch.sh` keeps them. After that it builds nemu64-test with its pinned Rust
(`nightly-2026-07-16` with `rust-src`) and `nust64` 0.4.1. snapper64 is its release. The programs made with
libdragon need libdragon's toolchain and libdragon (preview `f26e1c16145e`) in `$N64_INST`. `fetch.sh` says what
is missing, and installs nothing.

**How they report.** nemu64-test shows its results on the screen and writes the same text to IS-Viewer 64 (a
512-byte buffer at PI `13FF0020h`, and a length register at `13FF0014h` that prints it, by its README), to
SummerCart64's USB, or to an emulator interface called emux, whichever it finds first. It ends with a line like
`Done! Tests: 262. Failed: 0`. snapper64 waits for a button press, and shows its results in its menu.
rsp_inval_instrs and SaveTest-N64 show theirs on the screen, and RDP-Timing-Tests sends numbers over USB.

### What n64emu-dev needs

A proposal. The first item is built: `n64emu-dev --isviewer` (2026-12-01), as described here, for DMA and for the processor's own accesses.
It is in no state. The others are not built yet.

1. **`--isviewer`:** IS-Viewer 64 as a device in the cartridge's space: 512 bytes at `13FF0020h` that read back
   what was written (nemu64-test looks for the device before it uses it; that it reads the buffer back is a
   guess), and a write to `13FF0014h` that prints that many bytes of the buffer as lines that start with
   `isviewer `. `run.sh` reads its verdicts from those lines. Off by default: it prints what a program wrote, which
   `n64emu-dev` otherwise never does, so it is only for test programs and never for games in a sweep.
2. **emux,** later: an interface for emulators that lets a test print, ask for full speed, and end the run with
   its own result. Its description is a page of n64brew that has not been saved yet.
3. **Buttons by frame,** so that snapper64 can start: `--press FRAME:a` is built.
4. **SummerCart64's registers** (optional): the unlock sequence, its identifier, its 8 KiB buffer and its USB
   command, printed like IS-Viewer text, so that a measurement program takes the same path as on the console.
   Without them, our programs fall back to IS-Viewer.
5. **N64-CPU-Tests** need no ROM: a test of `n64-vr4300` that reads `$N64_TESTS/n64-cpu-tests`, loads each case's
   code and first state, runs it until it returns to an address of ours, and compares the final state.

## Measurement programs on the console

Small programs of ours measure what no document says, on a console with a SummerCart64 flashcart. They are in
[`tools/console/`](../tools/console/). **They never read, save, print or show the PIF's ROM, PIF RAM, IMEM, or
anything else of the console maker's.** Each source file says so, and names the addresses that it touches. A
result is that console's, and nothing is a measurement before it was run there.

**Building** needs no N64 toolchain: clang and ld.lld 19 (MIPS III, big-endian) and python3.

```
tools/tests/fetch.sh libdragon-ipl3   # libdragon's prebuilt IPL3 files, into $N64_TESTS
tools/console/build.sh m1             # target/console/m1.z64
```

The ROM is libdragon's prebuilt production IPL3 (release r10; its md5 sum is the one in libdragon's
`boot/README.md`), then our ELF file at a 256-byte boundary. libdragon's README says that its prebuilt IPL3
files are signed for CIC 6102, that the IPL3 loads the ELF's segments and jumps to it, and that it leaves boot
flags in the first 16 bytes of DMEM (the amount of memory, and the ROM, TV, reset and console types). The IPL3 is
not in this repository. The build refuses any other IPL3, and a program that uses the FPU by itself (clang 19
did that for 64-bit integers in C).

**Starting it on the console.** SummerCart64's documentation (commit `a1e7996d2cbe`): `sc64deployer upload
ROM` puts a ROM into the cart, and its bootloader starts it, with the CIC seed found from the ROM's IPL3. Its
state reset sets the CIC to 6102/7101, which fits libdragon's IPL3, and its README says that it switches the
region by itself. So **no boot program of the flashcart's own is needed** beyond that bootloader, which is the
cart's default. `--direct` skips it, so that the console's own boot checks the IPL3: that is for later measurements
of what an IPL3 sees at its start. Not known: whether a PAL console (7101) takes libdragon's IPL3 as it is, as the
documents that were read speak of 6102 only.

**Results come back over USB first.** The program unlocks SummerCart64's registers, puts its text in the cart's
8 KiB buffer and gives the USB write command. It sends the same text every two seconds, and shows it on the
screen. On the computer, `sc64deployer debug` prints it, or:

```
tools/console/receive.py --device /dev/ttyUSB0 --out m1-console.txt   # stops when a complete record comes twice in a row
tools/console/decode.py m1-console.txt                                # names and values
```

`receive.py` needs only Python's standard library, and reads the cart's packets as its `03_usb_interface.md`
describes them. It cannot run while `sc64deployer` has the device open. Without a SummerCart64, the programs
write the text to IS-Viewer 64 instead, for emulators.

**The record** is a list of 32-bit words. Its first word starts with `4E36h`, followed by a byte for the program and one for the format (`4E360101h` is program 1, format 1). Each
line has a number, three words and a CRC-8 of them (polynomial 07h), and the last line, `FF`, has the number of
words and a CRC-32 of all of them:

```
00 4E360101 WWWWWWWW WWWWWWWW CC
01 WWWWWWWW WWWWWWWW WWWWWWWW CC
...
FF 00000022 RRRRRRRR 00000000 CC
```

**Without USB, a photo of the screen works too:** the screen shows only these lines, in a font of our own whose
0, 8, B and D look different, inside the part of the picture that a TV shows. Type the lines into a file, and
`decode.py` says which line has a wrong checksum, so that only that line is read again.

**Program 1 (`m1`):** PRId, FCR0, MI_VERSION and libdragon's boot flags, which name the console and its TV type.
Then the time of one load, in Count ticks, at three phases (0, 1 or 2 NOPs after Count is read): from the data
cache, after the line is put out of the cache, and uncached. Each case runs 64 times, with interrupts off, and
the least, the most and the sum are kept. A hit's time is the baseline to subtract. It ran on a console with a SummerCart64
on 2026-12-01: the record came over USB, and every copy and checksum agreed. Its record is [`tools/console/records/m1-2026-12-01.txt`](../tools/console/records/m1-2026-12-01.txt), and program 2's is
[`m2-2026-12-01.txt`](../tools/console/records/m2-2026-12-01.txt) beside it.

**Program 2 (`m2`)** measures what we most wanted to know first, in groups. Its record is sent again after each
group, so a group that never ends still leaves the ones before it, and `decode.py` says where a record stops. The
groups that cannot hang run first, with the VI off so that it does not compete for RDRAM, and every wait in them has
a time limit:

| Group | What |
|---|---|
| 0 | PRId, FCR0, MI_VERSION, libdragon's boot flags, Status, and a check of our exception handler with one SYSCALL |
| 1 | CACHE Index_Write_Back_Invalidate, Hit_Write_Back_Invalidate, Hit_Write_Back and Hit_Invalidate on clean and dirty lines, after memory was changed uncached: is the line written back? |
| 3 | SB, SH, LB and LH at each offset of VI_ORIGIN, with the VI off. Its bits 23-0 read back what was written, and with VI_CTRL's type 0 nothing uses it |
| 5 | SP DMA of 8, 128 and 4096 bytes into DMEM, and PI DMA of 128 and 512 bytes from the cartridge, until each one's busy bits clear, with the PI's settings that the boot left |
| 6 | The AI playing silence at DACRATE 1103 and 599, each with two lengths. `decode.py` works out whether a sample lasts DACRATE + 1 or DACRATE clocks of the VI from the ratio of the times, without either clock's rate |
| 7 | Count read 0 to 7 NOPs after a write of 0, and Cause's IP7 when Count is written equal to Compare, one below it and one above it, after a write of 0 to Cause, and after Compare is written again |

**The groups that could hang the console come last,** after the screen is on:

| Group | What | Why it could hang |
|---|---|---|
| 2 | 17 floating point cases: infinities and signalling NaNs converted between S and D, 0/0 and sqrt(-1) (the default NaN), quiet NaNs in ABS and NEG, C.EQ.S with a signalling NaN, a denormal number divided by 0, -2^53 to L, a denormal result with FS, and 1/0 as a control. Each case has its result's bits, FCR31, and the exceptions that it took | the unimplemented operation exception cannot be turned off, so our own handler at 80000180h counts each exception and goes on after the instruction |
| 4 | The ninth bits, read in MI's EBus mode: one byte with bit 7 set at each of 8 offsets (which bit is which byte's), then bytes 7Fh and 80h written as 8, 16, 32 and 64 bits and as a cache line, and by a PI DMA and an SP DMA | the mode changes every access of the processor to RDRAM. The reading sequence is put into the instruction cache first, and waits until MI_MODE shows that the mode is off again |
| 8 | One SD and one LD on VI_X_SCALE and VI_Y_SCALE | 64-bit accesses to RCP registers are not described |

The screen shows the record 16 lines at a time, and the next 16 every four seconds.

**Program 3 (`m3`)** measures how long loops of cache misses and writes take, and how long the RDP takes. **It has not run on a console yet.** It
needs no input and no Expansion Pak, measures for about a second, and then sends and shows its record as program 2 does:

```
tools/console/build.sh m3
tools/console/receive.py --device /dev/ttyUSB0 --out m3-console.txt
tools/console/decode.py m3-console.txt | grep derived
target/release/n64emu-dev target/console/m3.z64 --isviewer --frames 900 | sed -n 's/^isviewer //p' | tools/console/decode.py   # the same from n64emu
```

The VI is off and the RSP halted. Each time is the least of 16. `decode.py` fits a line to each kind and says how far the worst time is from it, so a wrong
form of the model shows as well as a wrong value. In n64emu the refresh alone moves a time by up to about 20 cycles.

| Group | What |
|---|---|
| 0 | PRId, MI_VERSION and libdragon's boot flags |
| 1 | Loops of 32, 128, 256 and 512 loads, stores, 64-bit writes without the cache, and write-backs: in one row and in another row each time, with a data cache that is empty, or full of changed lines of the same bank or of another |
| 2 | 256 writes without the cache, with 0 to 48 NOPs after each |
| 3 | The RDP from the write of DPC_END to the full sync's interrupt: 0 to 1024 commands that draw nothing, rectangles of six sizes in seven modes, and 1 to 128 small ones |
| 4 | Loops of 512 loads and writes while the RDP draws, and how long the RDP takes meanwhile |

**What each result would mean,** in cycles of the RCP. The first column of numbers is what n64emu gives for its own values, and it gives back other values when those are
changed (`WRITE_REQUEST` and `WRITE_REST`, `COMMAND_LINE`, `FILLED_DOTS` and `RDP_WAIT` were tried).

| `derived` | n64emu | Another result would mean |
|---|---|---|
| `load_miss` | 24.4 each | a control, as `READ_ANSWER` is fitted to single loads: something else counts when they follow each other |
| `sd_uncached`, `write_back` | 12.2, 14.2 each | the sum of `WRITE_REQUEST` and `WRITE_REST` is another. **Their split cannot be seen:** 6 and 3, and 3 and 6, give the same. If only one of the two differs, a line's four words take another time than here |
| `sd_N_nops` | the same up to 12 NOPs, then the NOPs' time | when each NOP adds its time from the first one on, the write buffer does not let the processor go on as it does here |
| `sd_uncached_other_rows` | 8.0 more than in one row | `MISS_DIRTY`, or that a row stays open, is wrong for this console |
| `load_miss_other_rows` | 6.0 more than in one row | the same for `MISS_CLEAN` |
| `load_miss_puts_out_...` | 48.6 for the same bank, 34.6 for another | the line goes out in another order, or without waiting for the read's end, when the two are the same |
| `fill_16`, `fill_32` | 0.25 a dot, both | `FILLED_DOTS` is another, or, when `fill_32` takes twice `fill_16`, it is a number of bytes and not of dots |
| each mode's time a line | 3.8 to 4.0 | `COMMAND_LINE` is another. When the modes differ, one number is not enough |
| each mode's `worst` | under 7 | well above that, the time does not grow with the dots and the lines alone |
| `one_cycle_reads`, `one_cycle_depth` | 1.0 a dot, as `one_cycle` | when they take longer, the memory limits the RDP, which the model does not have |
| `commands` | 1.2 each, 99 once | `COMMAND_WORD`, and `SYNC_FULL` with the way to the interrupt |
| `loads while ...`, `sds while ...` | 8.1 more each | `RDP_WAIT` is another. When it depends on the mode, it follows from how much memory the RDP uses |
| `the RDP takes ... times as long` | 1.000 | above that, the processor's accesses delay the RDP's drawing, which the model does not have |

A value is changed only to what makes n64emu give the console's result here, and not to what a game needs. A result that the model's form cannot give is written down as that,
and no value is bent to it.

### The reset dump and the entry dump

Two programs of ours measured what a 6105's boot leaves, on the owner's NTSC console with the Expansion Pak, on 2026-12-04. What they found
is in [`hw/controllers-and-pif.md`](hw/controllers-and-pif.md#what-a-6105s-boot-leaves), and it is what our start does for 6105 games. Both
copy RDRAM to the SummerCart64's SDRAM with the PI's DMA, so the processor never reads RDRAM, and **neither reads IMEM, the PIF's ROM or PIF
RAM**: IMEM holds the maker's IPL2 during a boot. They write only the PIF RAM command byte that ends the boot. **Their results hold the game's
RAM and boot code: they stay on the owner's machine, and are never committed.**

**Working the SummerCart64.** Everything goes through `sc64deployer` (v2.20.2) over USB; only the console's power and reset buttons need a
person. What was learnt:

- `sc64deployer upload --direct FILE` puts a file at the start of the cart's SDRAM and boots it with the console's own boot, which checks the
  boot code (`--direct` skips the cart's bootloader). **It writes only the file's length,** so a 4 KiB file changes only the boot code and
  leaves a game behind it as it was (checked with `sc64deployer dump` against the game's file). It also sets the save type (`-t`).
- **The chip's seed:** without `--cic-seed`, the deployer compares the boot code with the chips' known checksums and sets the seed of the one
  that fits; a boot code that fits none gets the 6102's. So it also tells whether a signature is right: our signed reset dump got 91h, the
  6105's, which our program read back from s6. `sc64deployer info` shows `CIC seed: Auto` in both cases: that line is the bootloader's
  setting, and `--direct` does not use it.
- **After a reset, the console keeps the seed of the power-on.** A boot code signed for another chip is refused then: the cart shows the last
  PI read at `10000FFCh` and its CIC in "Command wait".
- Our programs unlock the cart's registers (KEY at `1FFF0010h`: 0, `5F554E4Ch`, `4F434B5Fh`), turn on writes to its ROM space with
  CONFIG_SET (`'C'`, config 1), and copy to PI `10000000h` and on, which is SDRAM 0 and on (its docs 01, 02 and 04). `sc64deployer dump ADDRESS
  LENGTH FILE` reads SDRAM back, 16 MiB in under a second. `sc64deployer reset` puts the cart's settings back as after power-up, so that it
  boots the SD card's menu again.

**The reset dump** ([`tools/console/reset-dump/`](../tools/console/reset-dump/)) is a boot code of our own, run after a reset, so it sees
what the game and the reset left. **It is a debugging tool for any game:** play to the moment that matters, press reset, and the
computer gets all of RAM and the registers as the game left them, with nothing on the console changed or wired. Only the boot code
of a game's own chip is started after a reset, so a game with another chip needs a signature for it (the 6102 is most games). `dump.S` saves the registers, ends the boot and copies RDRAM twice, before and after the data cache is
written back, to SDRAM 02000000h and 02800000h, with its saved words at 03000100h and a marker at 03000000h (`STRT`, `DMP1`, `DONE`).

**Signing it by brute force.** A boot code runs only if its checksum is the one that the chip expects: for the 6105, seed 91h and checksum
8618A45BC2D3 (n64brew's PIF-NUS table). `build.sh` leaves the boot code's last two words, FF8h and FFCh, free.
[ipl3hasher-new](https://github.com/Polprzewodnikowy/ipl3hasher-new) (commit `c3e90848`) tried values for those two words on a GPU until
the checksum matched, and wrote them in: 4 h 33 min on one Intel Arc, about 2·10¹⁰ tries a second. **It has no license, so it is run from
outside this repository and is never part of it.** Signing changes only those 8 bytes; nothing of the maker's is in the ROM, and none of the
maker's code was read or run to make it. n64emu cannot check a signature, as it does not calculate the checksum (no allowed source says how);
the deployer and the console did.

**The signature is kept,** so this is done once for each version of `dump.S`: `build.sh` writes the two words that were found into
`target/console/reset-dump-6105.z64` and its first 4 KiB, `reset-dump-6105-4k.z64`, when the unsigned ROM is the one that was signed, and
says so when it is not. Those are the files that ran on the console. **A change to `dump.S` needs a new signature,** for the 6105 or for the
chip of the game that is dumped, and then its words go into `build.sh`:

```
tools/console/reset-dump/build.sh                    # target/console/reset-dump-unsigned.z64, and signed for the 6105 if it is unchanged
ipl3hasher-new -c 6105 -s COPY_OF_THE_ROM            # only after a change: signs it in place (hours on a GPU)
head -c 4096 SIGNED.z64 > SIGNED-4k.z64              # only the boot code, for step 2
```

1. Console off: `sc64deployer upload --direct -t SAVE GAME.z64`, with the game's own save type.
2. Power on. While the game runs: `sc64deployer upload --direct -t SAVE reset-dump-6105-4k.z64`.
3. Press reset. Our boot code starts with the game's seed (s5 is 1, s6 91h).
4. `sc64deployer dump 0x03000000 0x200 FILE`, then `0x02000000 0x800000` and `0x02800000 0x800000`; then `sc64deployer reset`.

It ran on 2026-12-04 with Donkey Kong 64 (USA) as the game: s5 was 1 and s6 91h, and the pair of words at 2FE1C0h, which the game checks
right after its boot, held its boot code's ROM 750h to 757h, with untouched RAM around it. The entry dump below then found all of it
([the story](how-it-was-made.md#what-a-6105s-boot-leaves-2026-12-04)).

**The entry dump** ([`tools/console/entry-dump/`](../tools/console/entry-dump/)) is a game of our own, behind a real game's header and
boot code, so the console runs its whole real boot, the maker's IPL2 and the game's boot code with its RSP program, and then jumps to us.
`entry.S` saves the processor's registers (also COP0, the FPU and the TLB) and the RCP's, ends the boot, and copies RDRAM twice and DMEM (by
the RSP's DMA). After a power-on (s5 is 0), it then fills RDRAM, all but its own megabyte, with `C0000000h` + each word's address, and waits
for the reset; after the reset it dumps again, elsewhere. **What no longer has the pattern was written by the boot.** No signing is needed, as
the boot code is the game's own; but the header's check code at 10h has to fit our megabyte, or the boot code stops.

**The check code.** n64brew's ROM_Header page says that the boot code checks a 64-bit check code of ROM 1000h to 100FFFh, and points to
rasky's chksum64 for the algorithm, which knows only the 6101 and 6102. Its README points to `n64crc` (Parasyte, GPL-2.0 or later), from
n64dev.org's `n64crc.html`, which knows the 6105. It reads the image, and writes the 8 bytes at 10h. **Like the signer, it is run from outside
this repository and is never part of it,** and it was read in full before it was run. It was right: the console started our program.

```
tools/console/entry-dump/build.sh GAME.z64           # target/console/entry-dump-nocheck.z64, private
cp target/console/entry-dump-nocheck.z64 IMAGE.z64
n64crc IMAGE.z64                                     # 6105, "Bad, fixed" twice
```

1. `sc64deployer upload --direct IMAGE.z64`. The deployer finds the 6105's seed from the game's boot code.
2. Power on. When the marker at SDRAM 03000000h is `FILL`, press reset.
3. `sc64deployer dump` of 03000000h (power-on: words at +100h, DMEM at +2000h) and 03010000h (reset: the same), and of RDRAM at 02000000h and
   02800000h (power-on) and 01000000h and 01800000h (reset). Then power off, and `sc64deployer reset`.

### What the owner installs

Nothing is installed without the owner's word. Each step says what it allows and how it is undone.

1. **sc64deployer** (GPL-3.0), from SummerCart64's release v2.20.2: unpack
   `sc64-deployer-linux-v2.20.2.tar.gz` into a folder of its own. It is not installed anywhere. Its
   documentation says that it refuses firmware that it does not support: `./sc64deployer list` shows whether it
   finds the cart. Undo: delete the folder.
2. **Access to the cart's serial device.** SummerCart64's build guide says that on Linux it is `/dev/ttyUSBx`,
   with the `ftdi_sio` and `usbserial` modules. Either `sudo usermod -aG dialout USER` and a new login, which
   allows every serial device (undo: `sudo gpasswd -d USER dialout`), or a udev rule for this device only, with
   the vendor and product that `lsusb` shows for it (undo: delete the rule and run `sudo udevadm control
   --reload`).
3. **Optional, for the tests made with libdragon:** libdragon's toolchain, as its wiki's "Installing libdragon"
   says: `sudo dpkg -i gcc-toolchain-mips64-x86_64.deb` from its `toolchain-continuous-prerelease` release (it
   installs into `/opt/libdragon` and sets `N64_INST` in `/etc/profile.d`), then libdragon at preview
   `f26e1c16145e` with its `./build.sh`. Undo: `sudo dpkg -r` with the package's name (`dpkg-deb -f FILE
   Package`), and remove `/opt/libdragon`.
4. **Optional, to build nemu64-test after 2026-12-07:**
   `rustup toolchain install nightly-2026-07-16 --profile minimal --component rust-src --component rustfmt` and
   `cargo +stable install nust64 --version 0.4.1 --locked`. Undo: `rustup toolchain uninstall
   nightly-2026-07-16` and `cargo uninstall nust64`.
