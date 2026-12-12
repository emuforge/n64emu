# Features

n64emu has the
[base](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-base)
that every emuforge core has, and emulates the Nintendo 64's hardware. **State** is
*done*, *planned*, *to be surveyed*, or *not for this console* with the reason.
*Done* means that it is there and was tried. It does not mean that every case was tested.

## The base

| Feature | State |
|---|---|
| One binary with standard wrapping: standalone, `--core`, C API and libretro | started: `--core` and `--control`, from forge, and libretro, from forge, as a second library beside the program ([using it](overview.md#in-a-libretro-front-end)) |
| A game from its file on the command line, and the base's options | done, in the app, from forge: `--fullscreen`, `--volume`, `--state`, `--data-dir`, `--log`, `--frames`, `--screenshot-at`, `--screenshot-dir`, `--version` and `--help` |
| The menu overlay, from forge: pause, savestates, controls, settings, reset and quit | done, in the app |
| Window and fullscreen, aspect ratio, integer scaling, VSync, frame rate on screen, screenshots | done, in the app, from forge |
| Sound and volume | done, in the app |
| Gamepads on every port, plugged in at any time, and the keyboard | done, in the app: four controllers, the first always, and the others while they have a gamepad |
| Standard button mapping, with every control able to be mapped again | done, in the app, from forge, with the stick and the C buttons |
| The console's own saves | done: EEPROM, SRAM, FlashRAM, the clock, and the player's own Controller Paks |
| Ten savestate slots for each game, with pictures, and starting from a state | done, in the app, from forge |
| Settings kept between runs, and changed while a game runs | done, in the app. Render scale, CPU mode, RSP mode, and the paks change at once. The GPU waits for a reset, as the RDP is made on it |
| Rewind and fast forward, from forge | started: fast forward (Tab, held), in the app. Rewind is planned |
| Render scale (a console that draws in 3D) | done: 1x, 2x and 4x, drawn beside the exact picture, so that nothing that the game can see changes ([the RDP](hw/rdp.md)) |
| Antialiasing (FXAA) and anisotropic filtering (a console that draws in 3D) | planned |
| A widescreen setting of the console's own | not for this console: it has none. Games that have one set it themselves |
| Rumble, with a setting to turn it off | done: a Rumble Pak in each controller by default, and forge's Rumble setting. It stops while the menu is open |
| The drive's own speed, or fast loading | not for this console's cartridges. The 64DD comes later |
| A choice of ways to run the CPU and RSP | done: `CPU mode` (`Accurate` / `Fast (HLE)` via `n64-vr4300-jit` on x86-64 Unix) and `RSP mode` (`Accurate` / `Fast (HLE)` via `n64-rsp-hle`) toggle independently while a game runs. Both default to `Accurate`. `n64emu-dev` exposes `--cpu-hle`, `--rsp-hle`, `--hle` and `--no-rsp-jit` |
| Asking the host for its performance profile | to be surveyed |

## The console's hardware

| Hardware | State |
|---|---|
| Files in each byte order (`.z64`, `.n64`, `.v64`), found by their first bytes, and in a `.zip` | done ([cartridges](hw/cartridges.md#files)) |
| NTSC, PAL and MPAL | done, chosen by a letter of the header. Nothing was compared with a PAL or MPAL console |
| The security chips: 6101, 6102 and 7101, 7102, 6103 and 7103, 6106 and 7106 | done, found by trial with the game's own boot code ([the PIF](hw/controllers-and-pif.md#the-security-chip)) |
| The 6105 and 7105 | started: [our own start](hw/controllers-and-pif.md#our-own-start) in place of their boot code. Their answer to a challenge is done, ported from X-Scale's algorithm ([the PIF](hw/controllers-and-pif.md#the-security-chip)) |
| The Expansion Pak (8 MB) | done, and in every game by default. `n64emu-dev --memory 4mb` takes it out |
| EEPROM of 4 Kbit and 16 Kbit, and the clock on the joybus | done ([the PIF](hw/controllers-and-pif.md#the-cartridges-channel)) |
| SRAM of 32 KB, and FlashRAM | done ([cartridges](hw/cartridges.md)) |
| SRAM of 768 Kbit with banks, and of 1 Mbit | planned |
| The controller | done |
| The Controller Pak, with one bank | done. Paks with more banks are planned |
| The Rumble Pak | done. The address of its motor is a guess, as two pages disagree |
| The reset button | done |
| The Transfer Pak, the mouse, the VRU, the keyboard, the Bio Sensor and other controllers | to be surveyed |
| The 64DD | to be surveyed: it comes after cartridges, with a survey of its own |
| The multiplication bug of early processors | to be surveyed: no source that may be used gives its wrong result |

## Extras

Everything else is an
[extra](https://github.com/emuforge/harness/blob/main/guides/commandments.md#extras):
an optional crate that plugs in. The plug points that n64emu has are named here.
There are none yet. Playing back movies to test
the core is the lab's work.
