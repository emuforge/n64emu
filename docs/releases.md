# Releases

Versioned release notes for n64emu. Live per-game test results are maintained separately in the
[compatibility database](https://emuforge.org/emulators/n64emu/compatibility/).

## 0.2.4

Stable release carrying all WebAssembly and Fast (HLE) CPU/RDP fixes, cartridge save additions,
compare-lab diagnostics, and expanded HLE/LLE documentation prepared for `0.2.3` (whose tag failed
non-x86-64-Unix CI builds on a missing `FastmemJit::set_count_per_op` fallback stub and did not
publish), plus cross-target compile checks in `tools/check.sh`.

- **Cross-target build fix and check guard (`n64-vr4300-jit`, `tools/check.sh`):**
  - Added the missing `FastmemJit::set_count_per_op` fallback stub for arm64 Linux, macOS, iOS,
    Android, and Windows builds, backed by a compile-time real-vs-stub API parity test.
  - Added a `targets` cross-target check step to `tools/check.sh` (`aarch64-unknown-linux-gnu`,
    `aarch64-apple-darwin`, `aarch64-linux-android`, `x86_64-pc-windows-msvc`, and
    `wasm32-unknown-unknown`) so non-host `#[cfg]` breakages fail commit and release checks locally
    and in CI.
- **WebAssembly `"N64F"` writeback and framebuffer coherency (`n64-rdp-packet`):**
  - Clamped each render target's estimated height to the vertical extent of its drawn geometry
    within `SetScissor` across `FillRect`, `TexRect`, and triangles so small low-RDRAM probes
    (such as 1-row depth/corona probes drawn under a full-screen scissor) are never inflated to
    full-screen framebuffers or selected for `"N64F"` GPU-to-RDRAM writeback.
  - Clamped `"N64F"` writebacks to the target's actual `drawn_height`, stopping before adjacent
    active framebuffers and the 4 MiB bank boundary so async readbacks never overwrite neighboring
    game memory.
  - Mirrored `FILL`-mode `FillRect` color clears into RDRAM (clipped to the active scissor) so
    CPU-readback paths see accurate cleared pixels without waiting for GPU feedback.
- **Portable Fast (HLE) CPU interpreter (`fast_hle` in `n64-vr4300`):**
  - Fixed TLB refill and invalid/modified exception handling (`XTLB` vs `TLB` vector selection and
    CP0 state), synchronized `MFC0 Random` with instruction progress, translated mapped `CACHE`
    addresses without suppressing TLB misses, and fixed 32-bit sign-extended address handling.
- **Native Fast (HLE) CPU dynarec (`n64-vr4300-jit`, `n64emu-core`):**
  - Fixed `FastmemJit` code and page invalidation across self-modifying writes and TLB updates,
    unpatched incoming direct links to invalidated blocks, added bus-wait accounting, and wired the
    Counter Factor (`CountPerOp`) setting into compiled cycle timing.
- **Cartridge save database (`n64-cart`):** added missing 16 Kbit EEPROM save-type entries for
  Doraemon 2, Doraemon 3, and Neon Genesis Evangelion.
- **Developer and compare lab tools (`n64emu-dev`, `n64emu-wasm-compare`):**
  - Added `--fast-hle`, `--fast-hle-lockstep`, and `--cpo N` to `n64emu-dev` for testing and
    instruction-level verification of the portable `fast_hle` interpreter against LLE.
  - Added multi-threaded `--sweep-health` retail library health sweeps, automatic non-retail dump
    filtering in directory sweeps, and `--play-inputs` scripted controller playback in
    `n64emu-wasm-compare` image-compare mode.
- **Documentation:** documented the HLE/LLE execution axes across native and WebAssembly
  ([Architecture](architecture.md#hle-and-lle-execution-modes)), added dedicated sections for the
  portable `fast_hle` CPU interpreter ([The processor](hw/cpu.md#portable-fast-hle-interpreter-fast_hle))
  and the clean-room `"N64R"`/`"N64F"` WebAssembly packet RDP
  ([The RDP](hw/rdp.md#webassembly-packet-rdp-n64-rdp-packet)), and aligned
  [Performance](performance.md), [Status](status.md), and [Development](development.md) with
  current defaults and tools.

## 0.2.3

Tagged on `52a7f72` but did not publish due to a missing `FastmemJit::set_count_per_op` fallback
stub on non-x86-64-Unix targets; superseded by `0.2.4`.

## 0.2.2

RT64-derived Fast (HLE) Vulkan raster RDP, zero-import WebAssembly core with WebGPU/WebGL2 rendering,
portable fast HLE CPU interpreter, mobile/low-power defaults, Android/macOS staged picture sharing,
and the shared `forge` `33bd5a5` 16-language mini-frontend pause menu.

- **`RDP mode` `Fast (HLE)` (`n64-rdp-raster`):** added an RT64-derived Vulkan 1.1 raster renderer
  alongside exact `paraLLEl-RDP`, drawing at `1x`, `2x`, or `4x` while keeping exact 1x RDRAM state,
  with VI square-root gamma and color/alpha noise, quarter-pixel edge and corner alignment, copy-mode
  alpha bit checks, full-size framebuffer-as-texture reads, and clamped non-repeating bilinear
  `TexRect` strips when upscaling.
- **Portable Fast (HLE) CPU and mobile/low-power defaults:** added a portable direct-RDRAM fast HLE
  VR4300 interpreter (`fast_hle` in `n64-vr4300`), fixed a zero-limit attend spin, and defaulted
  `CPU mode`, `RSP mode`, and `RDP mode` to `Fast (HLE)` on mobile, WebAssembly, and low-powered
  systems.
- **WebAssembly core (`n64emu-wasm`) and `wasmemu`:** added a zero-import `wasm32` core with the
  clean-room `n64-rdp-packet` `"N64R"` WebGPU/WebGL2 renderer (`n64emu-gpu.mjs`), async `"N64F"` 1x
  GPU-to-RDRAM framebuffer writeback, cross-platform savestates (`PRDP`/`RDP `), 2-cycle blender,
  coplanar Z decal, hardware fog, watertight co-shifted triangles, VI 8-dot margin, 8-tile `H_LOD`
  mipmapping, `TexRect` origin/seam fixes, TMEM eviction, GPU framebuffer-as-texture support, shared
  `emuforge-worker.mjs` runtime, `wasmemu-ui.wasm` overlay, and automatic `stable`/`nightly` channel
  publishing at `wasmemu.emuforge.org`.
- **WebAssembly compare lab (`n64emu-wasm-compare`):** added a headless native `wgpu` visual-diff
  and oracle tool (`forge-wasm-compare`) supporting `--full-wasm` / `"N64F"` / savestate roundtrip
  verification, `.rdpt` trace recording with gameplay input scripts, 1x memory/depth comparison,
  state auditing, and `log2(N)` draw-command bisection.
- **Picture presentation and Android performance:** adopted `forge`'s shared `forge-gpu-picture`
  ring, staged zero-extra-copy picture presentation on Android and macOS, and Android ADPF
  performance hints.
- **Shared `forge` `33bd5a5` mini-frontend and savestates:** standalone builds now use the shared
  `forge-app` mini-frontend pause menu with 16 languages and automatic OS locale detection, DPI-aware
  landscape and portrait layouts, ten savestate slot cards with thumbnails, and
  mouse/keyboard/gamepad/touch navigation, alongside cross-platform `EMUFORG` savestate handling.
- **Checks and documentation:** added `bins` binary verification to `tools/check.sh`, fixed `--help`
  exit codes in `n64emu-dev` and `n64emu-wasm-compare`, and updated documentation for the `emuforge`
  frontend, `emuserver`, and `wasmemu`.

## 0.2.1

Pipelined zero-copy streaming for emuserver, eliminating per-frame GPU/encoder stalls at high render scales.

- **Streaming from a server:** `n64-rdp` now exports frames across a 3-slot 1-frame-late DMA-BUF ring so Vulkan rendering overlaps CPU emulation and hardware video encoding on emuserver (smooth 4x streaming on integrated GPUs). Falls back cleanly to synchronous DMA-BUF on ABI 0.4 hosts.
- **For front ends:** core interface 0.5 (`Screen::accepts_dmabuf_ring`, `dmabuf_push`, and `dmabuf_wait`).
- **Docs:** added the full hardware probe record for the CIC-6105 RSP boot register state.

## 0.2.0

Fast (HLE) runs more games, draws them as `Accurate` does more often, and takes much less of the processor. `Accurate` is faster in games
that wait in loops.

- **RSP mode, Fast (HLE):** more graphics microcodes are drawn without the exact RSP, among them S2DEX, F3DEX.Rej and
  several that single studios made. Triangles, cuts at the edges, fog, sprites and backgrounds are set up in the RSP's own integer
  arithmetic, measured on the exact RSP. Sound is mixed in the same arithmetic, and in most games each task gives the same samples as the exact RSP.
- **CPU mode, Fast (HLE):** code at mapped addresses, system instructions and loops that wait are compiled, and each kind of instruction has
  its own time.
- **Accurate:** loops that wait while they mask interrupts, compare times or draw random numbers are passed, with the same result in every frame.
- **RSP and RDP:** the RSP's code is compiled on a thread of its own, and less work goes to the GPU for the same picture.
- **Fixed:** the RSP could read the RDP's registers as they were a little later, or miss a change of them, so that some frames came out differently.
- **Fixed:** games with the CIC-6105 chip could crash or stop at a random moment, in every mode.
- **Fixed:** a crash when the app closes while shaders are still being compiled.

## 0.1.2

The same emulation as 0.1.1. A game streamed from an emuforge server is encoded where the GPU drew it.

- **Streaming from a server:** where emuserver streams the game, each frame goes to the GPU's video encoder
  where it was drawn, at any render scale, as a Linux dmabuf, and is not read back. The app's own window is as before.
- **For front ends:** core interface 0.4 (`Screen::accepts_dmabuf` and `show_dmabuf`).

## 0.1.1

The same emulation as 0.1.0, with the newer shared app and core interface from `forge`.

- **Fixed:** a crash in the system's Vulkan loader when two threads opened it at once.
- **Smaller downloads:** the Linux programs, libraries and AppImages have no debug information. CI keeps
  it apart, for reading crash reports.
- **Every button has a default key,** also one that a gamepad does not have.
- **For front ends:** core interface 0.3. A page is told the exact shape of the picture, so a game in a
  browser looks as it does in the app.
- **The app** looks at gamepads less often while there is none, which uses less of the processor.

## 0.1.0 - Alpha baseline

First standardized 0.1.0 alpha baseline release of n64emu. n64emu is early software: core
Nintendo 64 hardware, Vulkan RDP rendering, real-console timing fits, and optional Fast (HLE)
CPU/RSP modes are implemented, while full library sweeps, CIC-6105 edge cases, and additional
peripherals remain in progress.

### Supported consoles and formats

- **Consoles:** Nintendo 64 (NTSC, PAL, and MPAL; 8 MB Expansion Pak default or 4 MB stock).
- **Game formats:** `.z64`, `.v64`, and `.n64` ROM images (auto byte-order detection), directly
  or inside `.zip` archives.
- **Saves and accessories:** 4 Kbit / 16 Kbit EEPROM, 32 KB SRAM, FlashRAM, joybus real-time
  clock, up to four controllers, player-owned Controller Paks (1 bank per port), and Rumble Paks.

### Published platforms and packaging

Built and attested by CI (see [Releasing](releasing.md) for exact filenames and verification):

- **Linux (`x86_64` and `aarch64`, glibc 2.28+ and Alpine musl):** standalone `.AppImage` and
  `.tar.gz`, `n64emu-lab` tarball, and libretro/`forge-c` core zip.
- **macOS (`arm64`, Apple silicon, macOS 12+):** `n64emu.app` zip with bundled `libMoltenVK.dylib`
  and arm64 libretro/`forge-c` core zip.
- **iOS (`arm64`):** unsigned/ad-hoc `.ipa` with bundled `MoltenVK.framework` for sideloading and
  `n64emu_core.framework` (`forge-c`) zip.
- **Windows (`x86_64`):** portable `.zip` with static MSVC CRT and standalone libretro/`forge-c`
  core zip.
- **Android (`arm64`):** signed `.apk` and libretro/`forge-c` core zip.
- WebAssembly is not published because `n64-rdp` requires Vulkan 1.1.

### Implemented hardware and features

- **VR4300 CPU and FPU (`crates/n64-vr4300`, `n64-fpu`):** cycle-modeled interpreter with
  wait-loop skipping and real-console-measured FPU/RDRAM/bus behavior, plus optional live
  `CPU mode = Fast (HLE)` (`n64-vr4300-jit`) direct-RDRAM dynarec on x86-64 Unix.
- **RSP (`crates/n64-rsp`, `n64-rsp-jit`, `n64-rsp-hle`):** ares-derived LLE RSP with Cranelift
  JIT and lookahead scheduling by default, plus optional live `RSP mode = Fast (HLE)`
  Audio ABI 1 and Fast3D/F3DEX/F3DEX2 microcode HLE with automatic LLE fallback.
- **RDP and VI (`crates/n64-rdp`):** paraLLEl-RDP Rust port on Vulkan 1.1 (including MoltenVK on
  macOS/iOS) with `1x`/`2x`/`4x` side-by-side upscaling, zero-copy OpenGL sharing where supported,
  and precompiled general rasterizer with async specialized shader compilation.
- **RCP, cartridges, PIF, and security chips:** MI/PI/SI/AI/VI/DPC, auto-detected CIC-6101/6102/
  6103/6106 (and 710x PAL equivalents), built-in startup path and X-Scale CIC-6105 challenge
  support (`n64-cic-6105`).
- **App, front ends, and extras:** `forge-app` standalone menu with ten savestate slots, fast
  forward, console Reset (`F9`), analog deadzone/range controls, dual-exported libretro + `forge-c`
  v0.2 core with N64 controller assets, and default-built extras (off by default): VI filter
  (Authentic / Deblur / Unfiltered), Weave/Bob deinterlace, FXAA, 16:9 widescreen, overscan crop,
  Counter Factor (`CountPerOp`), and HD texture pack loading (`extras/hd-textures`).

### Known limitations

- Requires a Vulkan 1.1 driver (or CPU fallback `llvmpipe`).
- `CPU mode = Fast (HLE)` (`n64-vr4300-jit`) is currently implemented for x86-64 Unix hosts only.
- CIC-6105 boot handoff has remaining uninitialized register/checksum edge cases; banked 768 Kbit
  / 1 Mbit SRAM, multi-bank Controller Paks, mid-field VI register changes, 64DD, and additional
  accessories (Transfer Pak, mouse, VRU, keyboard, Bio Sensor) are not implemented yet.
- Standalone rewind buffer is not yet implemented in `forge-app`.
- Loading a savestate copies the previous battery save beside itself (`*.before-state-*.sav`) even
  on games without a clock due to joybus RTC timestamp updates.

### Links

- [Using n64emu](using.md) | [Status](status.md) | [Features](features.md) |
  [Architecture](architecture.md) | [Performance](performance.md) | [Savestates](savestates.md) |
  [Releasing](releasing.md) | [Attribution](../ATTRIBUTION.md)
- [Compatibility database](https://emuforge.org/emulators/n64emu/compatibility/)

## 0.0.1

Initial 0.0.1 release cut for frontend dynamic core ingestion and website testing, exporting the
`forge-c` v0.2 ABI alongside libretro (`retro_*` and `emuforge_*`), embedded Nintendo 64
controller SVG/layout assets, ROM header identification, and multi-platform packages across Linux
(x86-64/arm64 glibc and musl), macOS (arm64 with MoltenVK), Windows (x86-64), and Android (arm64).
