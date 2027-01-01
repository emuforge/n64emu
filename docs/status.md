# Status

What n64emu implements today, what remains against the emuforge commandments, and where the known
gaps and guesses are. See [ROADMAP.md](../ROADMAP.md) for upcoming milestones. Live per-game test
results are published in the
[compatibility database](https://emuforge.org/emulators/n64emu/compatibility/), never in these
pages.

**n64emu is early software.** Core Nintendo 64 hardware, Vulkan RDP rendering, real-console timing
measurements, and optional Fast (HLE) CPU/RSP modes are implemented, while full library sweeps,
CIC-6105 edge cases, and additional peripherals remain in progress.

## The console

| Subsystem | Status |
|---|---|
| Main CPU (VR4300, `crates/n64-vr4300`, `n64-vr4300-jit`) | Full NEC VR4300 interpreter verified across opcode tables, custom test programs, and randomized splits, with wait-loop skipping. Optional live `CPU mode = Fast (HLE)` direct-RDRAM dynarec (`n64-vr4300-jit`) on x86-64 Unix hosts and portable direct-RDRAM fast HLE interpreter (`fast_hle` in `n64-vr4300`) on WebAssembly; defaults to `Fast (HLE)` on mobile, WebAssembly, and low-powered systems ([The processor](hw/cpu.md), [fast_hle](hw/cpu.md#portable-fast-hle-interpreter-fast_hle)). |
| Floating point unit (`crates/n64-fpu`) | Exact IEEE/VR4300 arithmetic with nine manual corner cases confirmed on a real console; two corner cases remain named guesses ([Floating point arithmetic](hw/fpu.md#what-is-a-guess)). |
| RSP (`crates/n64-rsp`, `n64-rsp-jit`, `n64-rsp-hle`) | Port of ares's LLE RSP with Cranelift JIT (`n64-rsp-jit`) and lookahead scheduling enabled by default, plus optional live `RSP mode = Fast (HLE)` audio (ABI 1, N-Audio, EAD) and Fast3D/F3DEX/F3DEX2/S2DEX microcode HLE, also of several studios' own versions, with automatic LLE fallback ([The RSP](hw/rsp.md)). |
| RDP and VI (`crates/n64-rdp`) | Rust port of paraLLEl-RDP on Vulkan 1.1 (Linux, macOS/iOS via MoltenVK, Windows, Android, and CPU `llvmpipe`), with `1x`/`2x`/`4x` side-by-side upscaling, zero-copy OpenGL sharing where supported, and async shader compilation behind a general rasterizer. Mid-field VI register changes are not ported ([The RDP](hw/rdp.md)). |
| `RDP mode` `Fast (HLE)` (`crates/n64-rdp-raster`, `crates/n64-rdp-packet`) | Rust port of RT64's renderer (`n64-rdp-raster`) on Vulkan 1.1 with descriptor indexing on native hosts (off by default on discrete desktop GPUs; defaults to `Fast (HLE)` on mobile and low-powered systems), making pictures at `1x`, `2x`, or `4x` beside the exact RDP at 1x, plus the clean-room `"N64R"` command-packet backend (`n64-rdp-packet`) with async `"N64F"` writeback for WebGPU/WebGL2 on WebAssembly. Native `n64-rdp-raster` has been run on NVIDIA, Intel N97 integrated GPU (also streamed by emuserver), Apple M2 (MoltenVK), Mali-G715, and llvmpipe; AMD and Adreno GPUs have not been checked ([The RDP](hw/rdp.md#rdp-mode-fast-hle), [WebAssembly packet RDP](hw/rdp.md#webassembly-packet-rdp-n64-rdp-packet), [its speed](performance.md#optional-fast-hle-modes)). |
| Memory, bus, and RCP (`crates/n64emu-core`) | RDRAM timing, PI/SI/AI/VI/MI/DPC, bus byte lanes, and RDRAM ninth bits fitted to real-console measurements, with remaining guesses documented in [Memory and the bus](hw/memory-and-bus.md). |
| Cartridges, saves, and PIF (`crates/n64-cart`, `n64-pif`, `n64-cic-6105`) | `.z64`/`.v64`/`.n64` auto byte-order detection, NTSC/PAL/MPAL, 4 MB / 8 MB Expansion Pak, 4/16 Kbit EEPROM, 32 KB SRAM, FlashRAM, joybus RTC, auto-detected CIC-6101/6102/6103/6106 (and 710x PAL), built-in 6105 startup and X-Scale CIC-6105 challenge algorithm, up to four controllers, 1-bank Controller Paks, Rumble Paks, and Reset button (`F9`). |
| Savestates | Full-machine 16-section versioned `forge-state` format with atomic validation before mutation ([Savestates](savestates.md)). |
| 64DD and specialty accessories | Not implemented yet (64DD, Transfer Pak, mouse, VRU, keyboard, Bio Sensor). |

## The app

| Target / Tool | Status |
|---|---|
| Standalone app (`apps/n64emu`) | Runs on Linux (x86-64/arm64, glibc and musl), macOS (Apple silicon `arm64` with bundled MoltenVK), iOS (`arm64` with bundled MoltenVK), Windows (`x86_64`), and Android (`arm64`) via `forge-app`. Supports Vulkan GPU selection, `1x`/`2x`/`4x` render scale, live CPU/RSP HLE toggles, per-port Controller/Rumble Paks, analog deadzone/range, ten savestate slots, fast forward, Reset (`F9`), cached RSP hot code and RDP shader lists, `--core`, `--control`, and default-built extras (VI filter, Weave/Bob deinterlace, FXAA, 16:9 widescreen, overscan crop, Counter Factor, HD texture packs). |
| Libretro + `forge-c` core (`apps/n64emu-libretro`) | Dual-exports libretro (`retro_*`) and `forge-c` (`emuforge_*`, ABI 0.5 including 3-slot DMA-BUF ring) with embedded N64 controller assets and ROM identification; creates its own Vulkan device and reads back pixels to libretro front ends; published for Linux, macOS, Windows, Android, and iOS (`n64emu_core.framework`). |
| WebAssembly core (`apps/n64emu-wasm`) | Zero-import `wasm32-unknown-unknown` core built on `forge-wasm` with the clean-room `n64-rdp-packet` `"N64R"` WebGPU/WebGL2 renderer (`n64emu-gpu.mjs`), async `"N64F"` GPU-to-RDRAM writeback, cross-platform savestates, and automatic `wasmemu` `stable`/`nightly` channel publishing. |
| WebAssembly compare lab (`apps/n64emu-wasm-compare`) | Headless native `wgpu` visual-diff, `.rdpt` trace recorder/oracle, state auditor, draw-command bisector, and multi-threaded `--sweep-health` WASM/HLE library sweep comparing the `"N64R"` WGSL path and `PacketConsole` against exact desktop Vulkan `n64-rdp`. |
| Developer tool (`apps/n64emu-dev`) | Headless diagnostics, hash verification, lockstep CPU/RSP JIT and HLE verification (`--cpu-hle-lockstep`, `--fast-hle`, `--fast-hle-lockstep`, `--rsp-jit-lockstep`, `--rsp-hle-compare`), boot comparison, and GPU/frame timing (`--frame-times`, `--gpu-times`, `--rdp-waits`). |
| Compatibility lab (`apps/n64emu-lab`) | Built on `forge-sweep` using Vulkan GPU execution; its list (`games.tsv`) has 896 retail releases of 480 titles, by the SHA-1 of their data. |

## Commandments not kept yet

Against [the ten commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md):

| Commandment | What remains |
|---|---|
| 1, 2 (Single binary packaging) | Standalone, `--core`, and `--control` are in one binary, and `apps/n64emu-libretro` dual-exports libretro and `forge-c` v0.2, but desktop packages still ship the dynamic library beside the executable rather than as a single file. |
| 5 (Rewind and 3D base extras) | Fast forward and FXAA are implemented; interactive rewind buffer in `forge-app` and anisotropic filtering (not applicable directly to software-accurate RDP texturing) remain open. |
| 8 (Standard speed benchmark) | Automated cross-emulator benchmark standard is not yet finalized in `forge`. |
| 9 (Automated test runs) | External libdragon test ROMs are not yet run in CI. |

## Known gaps and guesses

- **CIC-6105 boot handoff:** Built-in 6105 startup leaves RSP semaphore/PC, HI/LO, and seven
  checksum-remnant registers unset; at least one CIC-6105 title checks a boot-code word (`0xA5C`)
  against an as-yet-unidentified value. CIC-6105 challenge nibble order (`0x30` onward, high
  nibble first) and instant response timing are documented guesses.
- **RSP start program of CIC-6105 games:** it tests up to five of the RSP's registers, which our start sets. None of the five was measured on a
  console. Four are supported by what fits in several games, and scalar 5 is a guess within a range. Majora's Mask (USA, Europe) does not pass the test of
  vector 13 with it, without a known effect ([which and why](hw/controllers-and-pif.md#the-rsps-registers-after-a-6105s-boot)).
- **CPU, FPU, and bus guesses:** Power-on stack pointer / `t3` values, 32-bit normal-mode MI
  write behavior on the unused half-bus, two FPU edge cases (`hw/fpu.md#what-is-a-guess`), and the
  early-silicon VR4300 multiplication bug are open or named guesses.
- **Host platform limits for CPU HLE:** `CPU mode = Fast (HLE)` uses the native direct-RDRAM
  dynarec (`n64-vr4300-jit`) on x86-64 Unix hosts and the portable direct-RDRAM `fast_hle`
  interpreter (`n64-vr4300`) on WebAssembly; other native hosts currently run the exact VR4300
  interpreter.
- **Time in CPU HLE:** each kind of instruction takes a fixed number of cycles (scaled by
  Counter Factor), a guess from averages, and the caches are not modelled. A program that needs its
  real speed can fail with it unless Counter Factor is raised or `CPU mode` is switched to
  `Accurate` ([the processor](hw/cpu.md#fast-hle-dynarec-n64-vr4300-jit)).
- **RDP mode Fast (HLE):** edge antialiasing from coverage and the VI's filters other than gamma and its dither are missing. It needs descriptor
  indexing and dual-source blending, and there is no path for a GPU without them. On a phone's Mali-G715, one of the three games measured was no
  faster than with `Accurate` ([Performance](performance.md#measured-results)).
- **Saves and paks:** Banked 768 Kbit / 1 Mbit SRAM and multi-bank Controller Paks are not
  implemented yet. Because the joybus clock advances inside `PIF `, loading a savestate writes a
  backup copy (`saves/*.before-state-*.sav`) even on titles without an RTC.
- **Video and display:** Mid-field VI register changes are not ported in `n64-rdp`. Zero-copy
  Vulkan-to-OpenGL presentation requires matching GPU/driver external-memory extensions; macOS
  (Metal), Xvfb, llvmpipe, and libretro read back each frame once.
- **Unimplemented hardware:** 64DD, Transfer Pak, N64 Mouse, Voice Recognition Unit (VRU),
  Randnet keyboard, and Bio Sensor.
