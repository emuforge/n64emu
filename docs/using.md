# Using n64emu

How to run games, configure controls and settings, select a Vulkan GPU, manage savestates and
Controller Paks, and use n64emu across supported platforms and front ends.

## Starting a game

n64emu opens Nintendo 64 ROM images in `.z64` (big-endian), `.v64` (byte-swapped), or `.n64`
(little-endian) format, directly or inside `.zip` archives. Byte order is detected automatically
from the header. Your ROM file is only read.

**First start note:** when a game's security chip (CIC) is auto-detected, the very first boot can
take a few seconds while the core identifies it; the result is cached in the game's save file for
subsequent runs. Compiled RSP hot code (`hot/`) and used RDP shader lists (`shaders/`) are also
cached per game so subsequent runs avoid shader compile pauses.

- **Graphical picker:** start `n64emu` with no arguments (from your desktop menu, Finder/Dock on
  macOS, or the app icon on Android/iOS) to open the system file picker.
- **Command line:**

```sh
n64emu path/to/game.z64 [options]
```

On Linux, make a downloaded AppImage executable first:

```sh
chmod +x n64emu-*.AppImage
./n64emu-*.AppImage path/to/game.zip
```

Common command-line options (shared across `forge-app` emulators):

| Option | Effect |
|---|---|
| `--data-dir DIR` | Override the data folder (saves, Controller Paks, caches, states, settings) |
| `--fullscreen` | Start in fullscreen and save the setting |
| `--volume N` | Set output volume (`0` to `100`) for this run |
| `--state N\|FILE` | Start directly from savestate slot `0`..`9` or a `.state` file |
| `--log LEVEL` | Log verbosity: `off`, `error`, `warn`, `info` (default), `debug`, `trace` |
| `--frames N` | Exit after `N` frames (for automated runs) |
| `--screenshot-at N` | Save a screenshot at frame `N` |
| `--screenshot-dir DIR` | Directory for screenshots (default: `screenshots/` in the data folder) |
| `--control[=PATH]` | Open a local Unix control socket alongside the window |
| `--core` | Run headless-menu mode driven by JSON over stdin/stdout for a front end |
| `--install-desktop` | Install the Linux desktop entry and icon in `~/.local/share` |
| `--install-libretro DIR` | Copy the companion libretro core library and `.info` file into `DIR` |
| `--version`, `--help` | Print build version/commit or command-line help |

## Controls

Up to four Nintendo 64 controllers are supported (port 1 is always connected; ports 2 to 4 connect
when USB/Bluetooth gamepads are attached via `gilrs`). Every binding can be customized from the
menu's **Controls** page and is saved to `controls.txt`.

### Emulator hotkeys

| Key / Input | Action |
|---|---|
| `F1`, `Escape`, or gamepad Guide button | Open or close the menu (pauses the game) |
| `F2` / `F4` | Save / load state in the current slot |
| `F6` / `F7` | Previous / next savestate slot (`0` to `9`) |
| `F9` | Console hardware Reset button (held for one frame) |
| `Tab` (hold) | Fast forward |
| `F11`, `Alt+Enter`, or double-click | Toggle fullscreen |
| `F12` | Save a JPEG screenshot |

### Default Nintendo 64 controller mapping

| Gamepad (by position) | Keyboard | N64 controller |
|---|---|---|
| Left stick | `W A S D` | Analog stick |
| D-pad | Arrow keys | D-pad |
| Right stick | `I J K L` | C-Up / C-Left / C-Down / C-Right |
| South / West | `Z` / `C` | A / B |
| Left trigger (`L2`) | `Q` | Z |
| Left / Right shoulder (`L1` / `R1`) | `1` / `2` | L / R |
| Start | `Enter` | Start |

Keyboard stick keys push full deflection scaled by the **Stick range** setting (default `80` out
of `127`, matching a real N64 controller's octagonal gate).

## Settings

Press `F1`, `Escape`, or the gamepad Guide button in standalone mode to open the shared
`forge-app` mini-frontend pause menu. It supports gamepad, keyboard, mouse, and touch navigation
across 16 languages (matching the OS locale automatically), with DPI-aware landscape and portrait
layouts, ten savestate slot cards with thumbnails, and categorized display, audio, core, controls,
and touch settings.

The menu provides shared `forge-app` settings (Fullscreen, Aspect, VSync, Show FPS, Volume,
Rumble) plus the Nintendo 64 settings below (defined in `apps/n64emu/src/lib.rs` and
`crates/n64emu-core/src/settings.rs`).

| Setting | Values (default first unless noted) | Applies | Notes |
|---|---|---|---|
| GPU | `Automatic`, `CPU (slow)`, plus detected Vulkan devices | On reset | Automatic picks discrete GPU, then integrated, then CPU (`llvmpipe`) |
| Render scale | `1x`, `2x`, `4x` | Immediately | Upscaled alongside the exact 1x buffer so games see no difference |
| CPU mode | `Accurate`, `Fast (HLE)` | Immediately | `Fast (HLE)` enables the direct-RDRAM dynarec (`n64-vr4300-jit`) on x86-64 Unix or the portable direct-RDRAM fast HLE interpreter on WebAssembly. Defaults to `Fast (HLE)` on mobile, WebAssembly, and low-powered systems |
| RSP mode | `Accurate`, `Fast (HLE)` | Immediately | `Fast (HLE)` runs our own audio/graphics microcode HLE with automatic LLE fallback. Defaults to `Fast (HLE)` on mobile, WebAssembly, and low-powered systems |
| RDP mode | `Accurate`, `Fast (HLE)` | Immediately | `Fast (HLE)` draws the picture with the GPU's triangle hardware at any render scale ([the RDP](hw/rdp.md#rdp-mode-fast-hle)), or emits `"N64R"` packets for WebGPU / WebGL2 on WebAssembly. Defaults to `Fast (HLE)` on mobile, WebAssembly, and low-powered systems; where the GPU lacks something that it needs, the log says so and the accurate picture stays |
| Memory | `8 MB (Expansion Pak)`, `4 MB` | On reset | Console RDRAM size |
| Region | `As the game says`, `NTSC`, `PAL`, `MPAL` | On reset | TV timing and clock rate |
| VI filter | `Authentic`, `Deblur (No VI AA/Bilinear)`, `Unfiltered` | Immediately | Controls VI post-processing filter bits |
| Deinterlace | `Weave`, `Bob` | Immediately | Interlaced field presentation mode |
| Anti-aliasing | `Off`, `FXAA` | Immediately | Post-process FXAA via `forge-extra-aa` |
| Widescreen (16:9) | `Off`, `On` | Immediately | 16:9 aspect framing |
| Overscan crop | `Off`, `Vertical`, `Horizontal`, `Both` | Immediately | Border cropping via `forge-extra-overscan` |
| Counter factor | `Auto (Stock)`, `1`, `2`, `3`, `4` | Immediately | VR4300 Count-per-instruction factor (`forge-extra-speed`) |
| HD textures | `Off`, `On` | Immediately | Loads Rice/GlideN64-style companion PNG texture packs (`extras/hd-textures`) |
| Stick deadzone | `0%` to `35%` in `5%` steps (default `15%`) | Immediately | Analog stick inner deadzone |
| Stick range | `60` to `127` in steps of `5` (default `80`) | Immediately | Analog stick outer range cap |
| Port 1..4 Pak | `None`, `Controller Pak`, `Rumble Pak` (on Controls page) | Immediately | Per-port accessory; Controller Paks persist across games in `cards/` |
| Cartridge saves to | `As the game shows`, `Nothing`, `EEPROM, 4 Kbit`, `EEPROM, 16 Kbit`, `SRAM`, `FlashRAM` | On reset | Overrides auto-detected cartridge save chip |
| Security chip | `Find it out`, `6102 or 7101`, `6103 or 7103`, `6105 or 7105`, `6106 or 7106`, `6101`, `7102` | On reset | Overrides auto-detected CIC chip |
| Start the game | `Always with its own boot code`, `Our own start for 6105 games` (default), `Our own start always (for developers)` | On reset | Selects boot startup path |

## Data directory and savestates

Default location: `$XDG_DATA_HOME/n64emu` (or `~/.local/share/n64emu`) on Linux,
`~/Library/Application Support/n64emu` on macOS, standard app data storage on Windows, and
app-private storage on Android and iOS. Use `--data-dir DIR` to override.

| Path | Contents |
|---|---|
| `settings.txt`, `controls.txt` | Saved menu settings and controller bindings (`name = value`) |
| `saves/<game id>.sav` | Cartridge save data (EEPROM, SRAM, FlashRAM, joybus RTC) and cached CIC chip |
| `cards/port1.sav` .. `port4.sav` | Player-owned Controller Paks (shared across games, one per port) |
| `hot/` | Per-game cached RSP hot-code lists for pre-compilation |
| `shaders/` | Per-game cached RDP shader lists for pre-compilation |
| `states/<game id>/` | Ten savestate slots (`slotN.state`, `slotN.bmp`) |
| `screenshots/` | Screenshots captured with `F12` |

See [Savestates](savestates.md) for section details and how battery/Controller Pak backups are
handled when loading a state.

## When to use the RDP mode Fast (HLE)

- **When `Accurate` is too slow at `4x`.** On an Intel N97 and an Apple M2 it was faster in each of the three games measured, and on a Pixel 8 Pro in
  two of them, where it also took more processor time ([Performance](performance.md#measured-results)).
- **At `2x`, try both.** On the N97, `Accurate` was the faster one in the game measured.
- **At `1x`, stay on `Accurate`.** The exact RDP runs at 1x in both modes, so `Fast (HLE)` only adds work there.
- **The picture differs a little** ([the RDP](hw/rdp.md#rdp-mode-fast-hle)). Games, saves and savestates are the same in both modes, and the mode can
  change while a game runs.

## Platform notes and the emuforge ecosystem

- **Vulkan 1.1 required on native builds:** `n64-rdp` requires a Vulkan 1.1 driver on desktop and
  mobile (or a CPU Vulkan driver such as Mesa `llvmpipe` via `GPU = CPU (slow)`).
- **Linux (x86-64 and arm64, glibc and musl):** Published as `.AppImage` and `.tar.gz` standalone
  packages, plus libretro/`forge-c` zips and lab tarballs. When the RDP and OpenGL share the same
  GPU with external-memory/semaphore extensions, frames present with zero CPU copy. `CPU mode =
  Fast (HLE)` (`n64-vr4300-jit`) is available on x86-64 Unix hosts.
- **macOS (Apple silicon `arm64`, macOS 12+):** Unpack `n64emu.app` from `n64emu-arm64-macos.zip`.
  `libMoltenVK.dylib` is bundled inside `Contents/Frameworks`, so no separate Vulkan SDK is
  needed. Pre-releases are ad-hoc signed; allow once in Privacy & Security or run
  `xattr -dr com.apple.quarantine /Applications/n64emu.app`.
- **iOS (arm64):** Published as an unsigned/ad-hoc `.ipa` (bundling `MoltenVK.framework`) for
  sideloading, plus `n64emu_core.framework` (`forge-c`) for multi-system front ends.
- **Windows (x86-64):** Portable `.zip` with `n64emu.exe` (static MSVC CRT) and companion
  `n64emu_libretro.dll`. Requires a Vulkan 1.1 GPU driver.
- **Android (arm64):** Install the signed `.apk`. Games are selected via Android's document picker.
- **WebAssembly (`n64emu-wasm`) and [wasmemu](https://emuforge.org/web/):** Zero-import
  `n64emu.wasm` module with the `"N64R"` WebGPU/WebGL2 renderer (`n64emu-gpu.mjs`), async `"N64F"`
  GPU-to-RDRAM writeback, cross-platform savestates, and `forge`'s shared `emuforge-worker.mjs`
  runtime and `wasmemu-ui.wasm` in-game overlay. Published automatically to the `stable` and
  `nightly` channels at `wasmemu.emuforge.org` for embedding with `<emuforge-player>` or bundling
  with `wasmemu-pack`.
- **[emuforge frontend](https://emuforge.org/frontend/):** Multi-system desktop and mobile app
  that downloads n64emu's SHA-256-verified `forge-c` core on demand and shares cartridge saves,
  Controller Paks, and savestates with standalone builds.
- **[emuserver](https://emuforge.org/server/):** Self-hosted library server that plays your games
  in any browser via WebAssembly or Linux DMA-BUF zero-copy server streaming, pairs with the
  emuforge app for native playback, and syncs saves and savestates across devices.

## In a libretro front end

`apps/n64emu-libretro` builds a single dynamic library exporting both libretro (`retro_*`) and
emuforge C v0.2 (`emuforge_*`) interfaces, with embedded Nintendo 64 controller SVG/layout assets
and ROM header identification.

To install the companion libretro library and `.info` file from a desktop package into RetroArch:

```sh
n64emu --install-libretro ~/.config/retroarch/cores
```

Standalone libretro archives are also published on the
[releases page](https://github.com/emuforge/n64emu/releases) for Linux (x86-64 and arm64, glibc
and musl), macOS (arm64), Windows (x86-64), and Android (arm64), alongside the iOS
`n64emu_core.framework` (`forge-c`) archive.

In libretro mode:

- The front end owns the window, audio output, gamepads, savestates, and menu; n64emu's settings
  appear as core options (`n64emu_gpu`, render scale, CPU/RSP modes, paks, and extras).
- `n64-rdp` creates its own Vulkan device (chosen by the GPU core option) and reads back plain
  pixels to the front end; a Vulkan 1.1 driver is still required.
- Rumble Paks rumble through the front end's rumble interface.
- Saves, Controller Paks, RSP hot-code lists, and RDP shader lists live under `n64emu/` in the
  front end's save directory.
