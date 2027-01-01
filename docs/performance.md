# Performance

n64emu's optimization work falls into two categories: **exact optimizations** that run by default
and preserve bit-identical memory, audio, picture, and savestate output, and **optional Fast (HLE)
modes** (`CPU mode`, `RSP mode`, and `RDP mode`) that trade cycle-exact timing or exact software
rasterization for substantially lower CPU and GPU use.

## Exact optimizations (always on)

Every optimization below is enabled in the default `Accurate` mode and verified frame-by-frame
against exact execution:

| Optimization | Crate / Module | Why output stays identical |
|---|---|---|
| RDP dirty-page bitmaps | `n64-rdp` | Replaces sorted page lists with bitmaps; tracks the same RDRAM pages without changing RDP commands or pixels |
| VR4300 wait-loop skipping | `n64-vr4300/src/wait.rs` | At backward branches, compares full CPU/CP0/CP1/pipeline/TLB state and side-effect counter; skips whole iterations only when no bus/timer/interrupt change can occur, and always executes the final iteration normally (`--exact-waits` disables). Loops that mask interrupts at the MI are covered |
| VR4300 loops that count or wait for a time | `n64-vr4300/src/steps.rs` | Follows one iteration with the per-iteration step of each value, which bounds for how many iterations every branch, mask and address stays the same; skips only inside that bound ([Architecture](architecture.md#speed)) |
| VR4300 loops that calculate while they wait | `n64-vr4300/src/steps/made.rs`, `steps/floats.rs` | Values that decide nothing, such as random numbers, are computed for each skipped iteration without the rest of the loop. Floating-point time comparisons are bounded by a search over the iteration number, as every operation in them is monotone ([Architecture](architecture.md#speed)) |
| Parked CPU across RSP stops | `n64emu-core` (`Machine::parked`) | While the VR4300 is in a wait loop, skips waking it for RSP/RCP events that cannot affect its interrupt pins, NMI, or freeze line |
| RSP lookahead (`Bus::lead`) | `n64emu-core`, `n64-rsp` | Lets the RSP run ahead to its next bus/RDP interaction (and across steady DPC status reads), rewinding cleanly from a saved mark if the VR4300 touches RSP state earlier (`--no-lead` / `--each-rsp-step` disable) |
| Halted RSP skip | `n64emu-core` | Skips calling `rsp.run_to` while the RSP is halted and has no pending DMA or autonomous events |
| RSP Cranelift recompiler | `n64-rsp-jit` | Compiles RSP IMEM blocks to native machine code (with persisted `hot/` lists) and exits before any bus-visible step so the interpreter handles it; verifiable block-by-block with `--rsp-jit-lockstep` |
| Pictures shown from the GPU on Android and macOS | `n64-rdp`, `n64-rdp-raster`, `n64emu-core` | `Console::show_picture` copies the picture on the GPU into an image that the system shows. What it gains was not measured |
| Performance hints on Android | `forge-app` | The core's work of each frame is reported to the system, which chooses the cores and their speed. No thread is bound to a core. What it gains was not measured |
| One-frame-late presentation and zero-copy GL | `n64emu-core`, `n64-rdp` | Presents the previous frame's completed RDP image (`Console::previous_picture`) so the CPU does not stall waiting on GPU readback; uses `VK_KHR_external_memory_fd` / `GL_EXT_memory_object_fd` when OpenGL and Vulkan share the GPU |
| Precompiled general rasterizer and MoltenVK tuning | `n64-rdp` | Runs a precompiled general Vulkan rasterizer while specialized shaders compile asynchronously using cached `VkShaderModule`s and prioritized queues; produces identical bytes at `1x`, `2x`, and `4x` while eliminating shader-compile frame stalls ([The RDP](hw/rdp.md#the-same-bytes-each-time)) |

## Optional Fast (HLE) modes

Players can toggle three independent live settings in the menu (all default to `Accurate` on
discrete desktop GPUs, and default to `Fast (HLE)` on mobile, WebAssembly, and low-powered systems):

- **`CPU mode = Fast (HLE)` (`crates/n64-vr4300-jit` on x86-64 Unix; `fast_hle` in `crates/n64-vr4300`
  on WebAssembly):** direct-RDRAM fastmem dynarec (or portable `#![forbid(unsafe_code)]` direct-RDRAM
  fast HLE interpreter on `wasm32`) with coarse RCP synchronization (`quantum = 4096`) and Counter
  Factor (`CountPerOp`) support. Verified against the LLE VR4300 interpreter via
  `n64emu-dev --cpu-hle-lockstep` and `--fast-hle-lockstep`
  ([Verifying HLE against LLE](development.md#verifying-hle-against-lle)).
- **`RSP mode = Fast (HLE)` (`crates/n64-rsp-hle`):** our own high-level implementation of
  the common audio microcodes and of Fast3D / F3DEX / F3DEX2 / S2DEX graphics microcodes emitting authentic 64-bit
  commands to `n64-rdp` (or `n64-rdp-packet`), with transparent LLE fallback for unrecognized microcodes.
  Verified per `OSTask` against LLE using `n64emu-dev --rsp-hle-compare`.
- **`RDP mode = Fast (HLE)` (`crates/n64-rdp-raster` on native Vulkan; `crates/n64-rdp-packet` on
  WebAssembly):** on native Vulkan, the displayed picture comes from the GPU's triangle hardware
  while the exact RDP goes on at 1x for memory ([The RDP](hw/rdp.md#rdp-mode-fast-hle)). On
  WebAssembly, `PacketRdp` emits `"N64R"` command packets for WebGPU/WebGL2 with async `"N64F"` 1x
  GPU-to-RDRAM framebuffer writeback ([WebAssembly packet RDP](hw/rdp.md#webassembly-packet-rdp-n64-rdp-packet)).

## Measured results

All timings below are headless `n64emu-dev` measurements recorded in this repository's history and
hardware notes (naming the test workload, GPU/host, and options):

- **VR4300 wait-loop skipping (against `cb21743`, Intel Arc A750, `n64emu-dev --frames 600 --gpu Arc`):**
  reduced user time by 29% to 54% across three benchmark workloads (Super Mario 64: 6.7 s to 4.7 s;
  Star Fox 64: 4.9 s to 2.5 s; GoldenEye 007: 12.5 s to 6.4 s), with identical memory, sound,
  state, and picture hashes on every frame ([Architecture](architecture.md#speed)).
- **RSP lookahead and scheduler round (2026-12-02, `perf` user cycles, `n64emu-dev --frames 900`):**
  reduced user cycles by 22% to 45% across four workloads (Banjo-Kazooie: 73.6 G to 40.4 G;
  Super Mario 64: 55.0 G to 41.3 G; GoldenEye 007: 45.4 G to 35.4 G; Mario Kart 64: 34.2 G to
  26.2 G), verified frame-by-frame against the reference build ([How it was made](how-it-was-made.md#speed)).
- **VR4300 loops that mask interrupts, wait for a time, or calculate while they wait (against `8d2f74b`, `perf` user instructions, `n64emu-dev --gpu Arc --frames 900 --hashes`, which includes the time to hash):**
  Quake II 206 G to 95 G, Lode Runner 3-D 202 G to 97 G, All-Star Baseball 2000 167 G to 96 G,
  Resident Evil 2 150 G to 92 G, NBA Jam 2000 162 G to 105 G, WWF No Mercy 150 G to 115 G, with
  the memory, sound, state, and picture hashes of the exact way (`--exact-waits --no-lead --each-rsp-step --no-rsp-jit`) on every frame ([Architecture](architecture.md#speed)).
- **Apple M2 / MoltenVK RDP shader and unified-memory pass (2026-12-09, `n64emu-dev --scale 2 --scaled-pictures --pictures-late --frame-times`):**
  on 900 frames of Ocarina of Time (USA) without a saved shader list, `rdp_host record` dropped
  from 1,805.8 ms (641.8 ms worst compile pause, 10 frames over 33.3 ms) to 38.4 ms (0.10 ms worst
  record, 0 frames over 33.3 ms). At `2x` across three benchmark workloads, 0 frames exceeded
  16.67 ms (p50 3.71 to 4.21 ms, max 10.14 to 12.45 ms); at `4x` on 600 frames of Super Mario 64,
  0 frames exceeded 16.67 ms (p50 3.48 ms, max 15.22 ms) ([The RDP](hw/rdp.md)).
- **Optional Fast (HLE) modes (Intel Arc A750, `n64emu-dev`, 600 frames of Super Mario 64 at `4x`):**
  wall time dropped from 3.70 s (`Accurate`) to 2.03 s (`--cpu-hle`), 1.65 s (`--rsp-hle`), and
  0.74 s (`--hle`, roughly 5.0x speedup).

- **`CPU mode = Fast (HLE)` with mapped code, waits and system instructions compiled (against 0.1.2, Intel Arc A750,
  `n64emu-dev --gpu Arc --frames 600 --hle`, `perf` user instructions, on a machine that was busy):** GoldenEye 007 183 G to
  6.5 G, Conker's Bad Fur Day 153 G to 10.7 G, Indiana Jones and the Infernal Machine 113 G to 13.3 G, Quake II 38.5 G to
  5.8 G, WWF No Mercy 12.4 G to 8.6 G, Super Mario 64 8.6 G to 6.7 G. With `--cpu-hle` alone it executes fewer instructions than
  `Accurate` in each of 53 games: half of them in the median, and 0.79 of them at most (Cruis'n USA). From 20 savestates in play, for up to
  1,500 frames, it is 0.46 of them in the median, and 0.61 at most (Doom 64) ([Fast HLE dynarec](hw/cpu.md#fast-hle-dynarec-n64-vr4300-jit)).

- **`RDP mode = Fast (HLE)` at `4x`** (`n64emu-dev --hle --scale 4 --scaled-pictures --pictures-late`, without and with `--rdp-hle`, frames per
  second from the start of each game, two alternating rounds unless it says one):

  | GPU | Game | `Accurate` | `Fast (HLE)` |
  |---|---|---|---|
  | Apple M2, 1,200 frames | Super Mario 64 | 226, 220 | 286, 288 |
  | Apple M2, 1,200 frames | Mario Kart 64 | 171, 171 | 241, 248 |
  | Apple M2, 1,200 frames | Conker's Bad Fur Day | 145, 141 | 249, 247 |
  | Intel N97 (its integrated GPU), 900 frames | Super Mario 64 | 74, 74 | 127, 121 |
  | Intel N97 (its integrated GPU), 900 frames | Mario Kart 64 | 69, 61 | 120, 105 |
  | Intel N97 (its integrated GPU), 900 frames | Conker's Bad Fur Day | 61, 53 | 114, 113 |
  | Mali-G715 (Pixel 8 Pro), 700 frames, one round | Super Mario 64 | 74 | 94 |
  | Mali-G715 (Pixel 8 Pro), 900 frames | Mario Kart 64 | 57, 57 | 83, 77 |
  | Mali-G715 (Pixel 8 Pro), 900 frames | Conker's Bad Fur Day | 49, 51 | 47, 49 |

  On the phone the mode takes more processor time: 23.5 s for 19.7 s in Mario Kart 64, and 30.4 s for 22.4 s in Conker's Bad Fur Day.
  **At `2x` there is less to gain:** in one round of Conker's Bad Fur Day, the N97 went from 161 frames per second to 132 with the mode on, and the phone
  from 70 to 75.

## How to measure and verify

```sh
# Compare exact execution against default Accurate optimizations
n64emu-dev --gpu Arc --frames 600 --hashes GAME.z64 > fast.txt
n64emu-dev --gpu Arc --frames 600 --hashes --exact-waits --no-lead --no-rsp-jit GAME.z64 > exact.txt

# Per-frame wall times, GPU pass timestamps, and RDP wait counters
n64emu-dev --gpu Arc --scale 2 --scaled-pictures --pictures-late --frame-times --gpu-times --rdp-waits --frames 900 GAME.z64

# Lockstep verification of RSP JIT, CPU HLE, portable fast HLE, and RSP HLE
n64emu-dev --gpu Arc --frames 300 --rsp-jit-lockstep GAME.z64
n64emu-dev --gpu Arc --frames 90 --cpu-hle-lockstep GAME.z64
n64emu-dev --gpu Arc --frames 90 --fast-hle-lockstep GAME.z64
n64emu-dev --gpu Arc --frames 300 --rsp-hle-compare GAME.z64
```

## What these numbers do not show

- They measure short headless `n64emu-dev` windows on specific hosts (Intel Arc A750 and Apple
  M2) and do not represent full-app interactive frame pacing across all GPUs, drivers, or game
  scenes.
- `CPU mode = Fast (HLE)` and `RSP mode = Fast (HLE)` intentionally alter cycle timing compared
  to `Accurate` mode, so their outputs are validated via lockstep/per-task comparison rather than
  identical end-of-frame RDRAM hashes.
