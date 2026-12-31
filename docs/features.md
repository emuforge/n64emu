# Features

n64emu implements the
[emuforge base](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-base)
and emulates Nintendo 64 hardware. **State** is *done*, *started*, *planned*, *to be surveyed*, or
*not for this console* with the reason.

## The base

| Feature | State |
|---|---|
| Standard wrapping: standalone, `--core`, `--control`, `forge-c` C API, libretro, and WebAssembly | done: standalone, `--core`, and `--control` in `apps/n64emu`; dual-exported libretro + `forge-c` in `apps/n64emu-libretro` ([Using n64emu](using.md#in-a-libretro-front-end)); zero-import WebAssembly core with WebGPU / WebGL2 `"N64R"` GPU acceleration and `wasmemu` publishing in `apps/n64emu-wasm` |
| Game loading from command line, file picker, and ZIP archives | done (via `forge-app`) |
| Menu overlay: pause, savestates, controls, settings, reset, and quit | done (shared `forge-app` 16-language mini-frontend pause menu with thumbnails and landscape/portrait layouts) |
| Window and fullscreen, aspect ratio, integer scaling, VSync, FPS counter, screenshots | done (via `forge-app`) |
| Sound and volume | done (via `forge-app`) |
| Gamepads on every port, hotplug, and keyboard | done (up to four controllers with analog stick, C buttons, deadzone, and range controls) |
| Standard button mapping with full remapping | done (via `forge-app`, plus embedded N64 controller SVG/layout assets in `forge-c`) |
| Console saves and Controller Paks | done: EEPROM (4/16 Kbit), 32 KB SRAM, FlashRAM, joybus RTC, and per-port shared Controller Paks |
| Ten savestate slots with thumbnails and `--state` boot | done: 16-section versioned `forge-state` format ([Savestates](savestates.md)) |
| Persistent settings applied live or on reset | done (see [Settings](using.md#settings)) |
| Fast forward and rewind | started: fast forward (`Tab`) works in standalone; interactive rewind buffer in `forge-app` is planned |
| Render scale (3D console) | done: `1x`, `2x`, and `4x` side-by-side upscaling in `n64-rdp` ([The RDP](hw/rdp.md)) and live `1x`, `2x`, `4x` WebGPU / WebGL2 upscaling in `apps/n64emu-wasm` |
| Anti-aliasing and anisotropic filtering | started: post-process FXAA done (`forge-extra-aa`, plus WebGPU / WebGL2 FXAA in `n64emu-gpu.mjs`); anisotropic filtering is not directly applicable to accurate RDP texel fetch |
| Rumble | done: Rumble Pak with `forge-app` rumble setting (pauses while menu is open) |
| CPU and RSP execution mode selection | done: independent live `CPU mode` (`Accurate` / `Fast (HLE)` via `n64-vr4300-jit` on x86-64 Unix or portable direct-RDRAM fast HLE interpreter in `n64-vr4300` on WebAssembly) and `RSP mode` (`Accurate` / `Fast (HLE)` via `n64-rsp-hle` with automatic LLE fallback) |
| RDP mode selection | done: `Accurate` (`n64-rdp`) and `Fast (HLE)` (`n64-rdp-raster` on native Vulkan; clean-room `n64-rdp-packet` `"N64R"` backend on WebAssembly), which changes while a game runs |
| Host performance profile | started: mobile (Android, iOS), WebAssembly, and low-powered systems (no discrete Vulkan GPU or <= 4 hardware threads) default `CPU mode`, `RSP mode`, and `RDP mode` to `Fast (HLE)` |
| Streaming from a server | done: `n64-rdp` hands a streaming host (`emuserver-session`) each frame as a Linux dmabuf (`forge-c` 0.4 `show_dmabuf`), at any render scale, which it encodes without reading pixels back |

## The console's hardware

| Hardware | State |
|---|---|
| ROM byte orders (`.z64`, `.v64`, `.n64`), auto-detected, and `.zip` | done ([Cartridges](hw/cartridges.md#files)) |
| NTSC, PAL, and MPAL consoles | done (auto-detected from header or overridden in settings) |
| CIC security chips: 6101, 6102/7101, 6103/7103, 6106/7106 | done (auto-detected on first boot and cached in save) |
| CIC-6105 and 7105 | started: built-in startup path and X-Scale challenge algorithm (`n64-cic-6105`); remaining boot handoff edge cases noted in [Status](status.md) |
| 8 MB Expansion Pak and 4 MB stock RAM | done (8 MB default; selectable in settings) |
| 4 Kbit and 16 Kbit EEPROM, joybus RTC | done ([Controllers and the PIF](hw/controllers-and-pif.md#the-cartridges-channel)) |
| 32 KB SRAM and FlashRAM | done ([Cartridges](hw/cartridges.md)) |
| Banked 768 Kbit and 1 Mbit SRAM | planned |
| Standard N64 controllers (up to 4 ports) | done |
| Controller Pak (1 bank) and Rumble Pak | done (per-port selection on Controls page; multi-bank Controller Paks planned) |
| Console hardware Reset button (`F9`) | done |
| Transfer Pak, N64 Mouse, VRU, keyboard, Bio Sensor | to be surveyed |
| 64DD | to be surveyed |
| Early VR4300 multiplication bug | to be surveyed (no usable public specification) |

## Extras

Optional crates and features plugged into `apps/n64emu` while leaving `crates/n64emu-core` pure.
All extras are compiled in by default and **default to off / authentic**:

| Extra | Crate / Feature | What it does |
|---|---|---|
| VI display filters and deinterlacing | `vi_filters` | VI filter override (`Authentic`, `Deblur`, `Unfiltered`) and `Weave` / `Bob` deinterlacing |
| FXAA anti-aliasing | `forge-extra-aa` (`aa`) | Pure-Rust post-process FXAA pass over the presented framebuffer |
| 16:9 widescreen framing | `widescreen` | Wide aspect presentation framing |
| Overscan crop | `forge-extra-overscan` (`overscan`) | Live vertical, horizontal, or combined border cropping |
| Counter Factor (`CountPerOp`) | `forge-extra-speed` (`speed`) | VR4300 Count-per-instruction factor (`Auto`, `1`, `2`, `3`, `4`) |
| HD texture packs | `extras/hd-textures` (`hd_textures`) | Loads Rice / GlideN64-style companion PNG texture packs |
