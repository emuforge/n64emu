# Nintendo 64 games

n64emu plays Nintendo 64 games and homebrew from `.z64`, `.n64`, and `.v64` ROM files (any byte
order), directly or inside `.zip` archives. It supports NTSC, PAL, and MPAL consoles, the 8 MB
Expansion Pak, EEPROM, SRAM, FlashRAM, joybus real-time clock, Controller Paks, and Rumble Paks,
with Vulkan-accelerated RDP rendering at `1x`, `2x`, or `4x` scale.

It is early. Builds are published for Linux (x86-64 and arm64, glibc and musl), macOS (Apple
silicon with bundled MoltenVK), iOS (arm64 with bundled MoltenVK), Windows (x86-64), Android
(arm64), and WebAssembly (`wasm32`, zero host imports, with WebGPU / WebGL2 `"N64R"` acceleration
and `"N64F"` async GPU-to-RDRAM framebuffer writeback), both as standalone apps and as
dual-exported libretro / `forge-c` core libraries.
[Status](status.md) says what is implemented and where the known gaps are.

## Where it comes from

n64emu is our own implementation written from scratch in Rust (MPL-2.0) from public documentation,
the NEC VR4300 user manual, and our own console measurements, with four ported crates:

- **The RDP and VI filters (`crates/n64-rdp`)**: a Rust port of
  [paraLLEl-RDP](https://github.com/Themaister/parallel-rdp-standalone) by Hans-Kristian Arntzen
  (Themaister), under the MIT license.
- **The renderer of `RDP mode` `Fast (HLE)` (`crates/n64-rdp-raster`)**: a Rust port of
  [RT64](https://github.com/rt64/rt64)'s renderer, by the RT64 contributors, under the MIT license.
- **The RSP (`crates/n64-rsp`)**: a Rust port of [ares](https://github.com/ares-emulator/ares)'s
  RSP (ISC license), crediting Near, Giovanni Bajo, invertego, and its other contributors.
- **The CIC-6105 challenge algorithm (`crates/n64-cic-6105`)**: a port of X-Scale's BSD-2-Clause
  algorithm derived from challenge/response pairs recorded by Azimer and Tooie.

Everything else (VR4300 CPU and FPU, optional fast HLE CPU dynarec and RSP HLE, RDRAM
and bus timing, MI/PI/SI/AI/VI/DPC, cartridge saves, PIF, controllers, and boot setup) is ours.
We also thank the contributors to [n64brew.dev](https://n64brew.dev), NEC, Giovanni Bajo and
thekovic (libdragon's Unlicense IPL3 documentation), the SummerCart64 makers, and Aaron Wilcott
and Elitendo for public save-type research. Full credits are in [Attribution](../ATTRIBUTION.md).

## What we added

- **Real-console measurements.** Custom measurement programs run on hardware via SummerCart64
  confirmed VR4300 FPU corner cases, RDRAM read/DMA timing, bus byte lanes, RDRAM ninth bits, and
  what CIC-6105 boot leaves in memory ([How it was made](how-it-was-made.md#measurements-on-a-console)).
- **Vulkan RDP with side-by-side upscaling and low-stutter shaders.** `n64-rdp` runs on Vulkan
  1.1 (including MoltenVK on Apple silicon and iOS), supports `1x`/`2x`/`4x` upscaling beside the
  exact 1x buffer so games see hardware-accurate RDRAM readbacks, exports zero-copy OpenGL
  textures where supported, and uses a precompiled general rasterizer while specialized shaders
  compile asynchronously ([The RDP](hw/rdp.md)).
- **Accurate core by default, with live optional Fast (HLE) modes.** Stock execution on desktop
  runs the cycle-modeled VR4300 interpreter with wait-loop skipping and the LLE RSP with Cranelift
  JIT lookahead. Players can also toggle live `CPU mode` (`n64-vr4300-jit` direct-RDRAM dynarec on
  x86-64 Unix or the portable direct-RDRAM fast HLE interpreter in `n64-vr4300` on WebAssembly),
  `RSP mode` (`n64-rsp-hle` audio/graphics microcode HLE with automatic LLE fallback), and
  `RDP mode` (`n64-rdp-raster` on native Vulkan, or clean-room `n64-rdp-packet` `"N64R"` for
  WebGPU / WebGL2 on WebAssembly) independently ([Performance](performance.md)). Mobile,
  WebAssembly, and low-powered systems default all three modes to `Fast (HLE)`. The microcode HLE
  computes in the RSP's own integer arithmetic, and is compared with the exact RSP task by task
  ([The RSP](hw/rsp.md#high-level-emulation-n64-rsp-hle)). Native `RDP mode` `Fast (HLE)`
  (`n64-rdp-raster`) draws the picture with the GPU's triangle hardware, while the exact RDP keeps
  memory and states ([The RDP](hw/rdp.md#rdp-mode-fast-hle)).
- **Shared emuforge app, ecosystem front ends, and default-built extras.** Standalone app on
  `forge-app` with the shared mini-frontend pause menu (16 languages with OS locale detection,
  DPI-aware landscape/portrait layouts, ten savestate slot cards with thumbnails, and
  mouse/keyboard/gamepad/touch navigation), per-port Controller/Rumble Paks, customizable analog
  deadzone and range, fast forward, dual-exported libretro + `forge-c` core with N64 controller
  assets, zero-import WebAssembly core (`n64emu-wasm`) published to
  [wasmemu](https://emuforge.org/web/), multi-system [emuforge](https://emuforge.org/frontend/)
  frontend and [emuserver](https://emuforge.org/server/) streaming support, and default-built
  extras (off by default): VI deblur/unfiltered modes, Weave/Bob deinterlacing, FXAA, 16:9
  widescreen framing, overscan crop, Counter Factor (`CountPerOp`), and HD texture pack loading
  ([Features](features.md)). Live per-game test results are published in the
  [compatibility database](https://emuforge.org/emulators/n64emu/compatibility/).
