# Status

What works today, and what does not. `ROADMAP.md` says what comes next.

All parts are joined, and the app has the base from forge. Some of the console was measured on one console, and much is still a named
guess. **What games do is in [the compatibility database](https://emuforge.org/emulators/n64emu/compatibility/),** which has no results yet.

## Starting games

- **Games with the 6105 chip begin with [our own start](hw/controllers-and-pif.md#our-own-start),** as their boot code needs the console's own
  program in the RSP's memory. **What it leaves was measured on a console** ([what a 6105's boot leaves](hw/controllers-and-pif.md#what-a-6105s-boot-leaves)),
  and taken from each game's own ROM. Not set yet: the RSP's semaphore and PC, HI and LO, and seven registers that hold what is left of the boot
  code's checksum. **Open:** a game with the 6105 stops for good in its opening scenes, right after it read one word of its boot code (ROM
  A5Ch) from the cartridge 13 times; what it compares that word with is not known yet.
- **What commercial games save to comes from a public list** ([the list](hw/cartridges.md#the-list)), by game code.
- **The 6105's challenge is answered** by `n64-cic-6105`, a port of X-Scale's algorithm, as an owner decided (2026-12-03). Two parts of it are
  guesses, as no document gives them: the bytes go to the chip from 30h on, and each byte's high nibble before its low one.
  One game that checks the answer goes on with this order, and with neither the other order nor none ([the PIF](hw/controllers-and-pif.md#the-security-chip)). That the answer is there at once is a guess too.
- Values that no source gives, and with which games start, are named guesses: the stack pointer and t3 at the start of the boot code, and what
  a 32-bit write in the MI's normal mode puts on the other half of the bus ([memory and the bus](hw/memory-and-bus.md),
  [the PIF](hw/controllers-and-pif.md#what-the-boot-code-finds)).

## The parts

- **The processor's interpreter,** from NEC's manual: tested over every row of the manual's opcode tables, with its own programs, and with
  random programs cut into pieces in many ways, with the same result. Some of its guesses were measured on a console. What the manual does not say is a
  [named guess](hw/cpu.md#what-is-a-guess), and the multiplication bug of early consoles is missing. **An optional fast HLE dynarec (`n64-vr4300-jit`)**
  is available on x86-64 Unix hosts via the live `CPU mode` setting (`Accurate` by default; `Fast (HLE)` trades cycle-exact cache-tag timing for
  direct RDRAM access and coarse synchronization, [the processor](hw/cpu.md#fast-hle-dynarec-n64-vr4300-jit)). An earlier cycle-exact Cranelift
  recompiler was removed because it was never faster than the interpreter ([the processor](hw/cpu.md#a-recompiler-that-was-tried)).
- **Floating point arithmetic:** agrees with exact calculations. Nine rules that the manual leaves open were measured on a console, and
  n64emu gives the same. Two are still [guesses](hw/fpu.md#what-is-a-guess).
- **The RSP,** a port: its interpreter agreed with ares wherever the two were compared. **Its recompiler (`n64-rsp-jit`, on Cranelift) is on
  in every build,** and the interpreter runs each step that uses the rest of the console. It gave the same hashes of memory, sound, state and
  picture as the interpreter in every one of 900 frames of the games it was checked on ([the RSP](hw/rsp.md)). **What was measured**
  (Super Mario 64 (USA), 900 frames, `n64emu-dev`, the computer's user cycles by `perf`, build `3bfbfb3`, with other work on the machine):
  in a second run, with its hot code compiled at the start, the RSP's own work in play took about 12.5 G cycles against the interpreter's
  21.9 G (sums of a profile's parts). The whole run took 41.7 G against 39.4 G, as compiling at the start took 2.25 s. So the run as a whole
  was not faster yet then, and later builds were not timed. **An optional clean-room RSP HLE (`n64-rsp-hle`)** is available via the live `RSP mode`
  setting (`Accurate` by default): it intercepts standard Audio ABI 1 and Fast3D/F3DEX/F3DEX2 graphics tasks, emits authentic 64-bit commands
  to `n64-rdp`, and falls back transparently to LLE for unrecognized or Audio ABI 2 microcodes ([the RSP](hw/rsp.md#high-level-emulation-n64-rsp-hle)).
  In 600 frames of Super Mario 64 (USA) in Peach's Castle at 4x render scale on an Arc A750 (`n64emu-dev`), wall time drops from 3.70 s
  (`Accurate`) to 2.03 s (`CPU mode = Fast`), 1.65 s (`RSP mode = Fast`), and 0.74 s (both `Fast`, ~5.0x speedup).
- **The RDP and the VI's filters,** a port, on Vulkan: the same bytes as the original in our own 63 lists of commands, but where the original
  has no defined result or its noise is not used, and the same on two drivers (an Intel Arc A750 and llvmpipe). 6,000 random and broken lists
  passed. Registers of the VI that change in the middle of a field are not ported ([the RDP](hw/rdp.md)).
- **Memory and its timing:** a model with named guesses. A read's time, the PI's address time and the ninth bits are fitted to our own
  measurements on a console ([memory and the bus](hw/memory-and-bus.md)).
- **Cartridges and the PIF:** file formats, saves, controllers, paks, the clock, the reset button and the state in which a game starts. SRAM of
  more than 32 KB cannot be saved in full, and Controller Paks have one bank ([cartridges](hw/cartridges.md),
  [the PIF](hw/controllers-and-pif.md)).
- **The 64DD** is not there. It comes after cartridges, with a survey of its own.

## The app

`apps/n64emu` is forge's standalone app (`forge-app`, at a pinned commit) with a thin layer of ours. **It builds for Linux on x86-64, macOS on Apple silicon (arm64) and Android on AArch64,**
and was tried on Linux and macOS (Apple M2 through MoltenVK, bundled in `n64emu.app`): on Android, only that it starts was seen ([development](development.md)).

- **The controller:** the stick is the gamepad's left stick and W A S D. A key pushes it 80 of the 127 of each way, which is a guess. The C buttons
  are the right stick and I J K L, and the D-pad is the gamepad's and the arrows. All can be changed in Controls.
- **The menu** has the GPU, the render scale, `CPU mode`, `RSP mode`, the Pak and Rumble, with forge's own settings. **The GPU** is Automatic (a discrete GPU, or else
  an integrated one, or else the CPU), "CPU (slow)", or a device by its name. **Render scale** (1x, 2x, 4x), **CPU mode** (`Accurate` / `Fast (HLE)`), and **RSP mode** (`Accurate` / `Fast (HLE)`) all change while a game runs.
- **What is plugged in:** a Rumble Pak in each controller by default. **Pak** puts a Controller Pak in each instead, which turns Rumble off,
  and the other way round. Controllers are plugged in as forge has them: the first always, and the others while they have a gamepad.
- **The region, the memory, the save chip and the security chip are found from the game,** and are not in the menu. The memory has the
  Expansion Pak. `n64emu-dev` can set each of them for developers.
- **Rumble:** a Rumble Pak's motor makes the player's gamepad rumble, all of the way or not at all.
- **The reset button** is F9 and the menu's Reset game. It is held for one frame.
- **Saves:** the game's own is in `saves/`. **Controller Paks are the player's own,** one for each port (`cards/port1.sav` to `port4.sav`), whatever
  game is played. **A save of an earlier build of the app** has the paks in it: such a pak becomes the player's own for its port when that port has
  none. When the port has one that differs, the game does not start, and says so. Both files are left as they are, so that the player chooses.
- **Each game's hot code and its list of the RDP's shaders** are kept in the data folder, and compiled before the first frame, so that a game
  that ran before compiles nothing while it is played.
- **The picture is shown one frame late,** so the console does not wait for the GPU. When the RDP is on the GPU that the window's OpenGL draws
  with, the picture is not copied. Otherwise (including on macOS, where the window draws with Metal) it is read back once.
- **When the GPU fails,** forge says why, runs no more frames and writes no state, until a state is loaded or the game is reset.

**The libretro core** (`apps/n64emu-libretro`) is the same core with forge's adapter ([using it](overview.md#in-a-libretro-front-end)). forge's
checker played it without a window, with its frames, a state and loading it again. In RetroArch 1.20.0, on a hidden screen with the keyboard,
a game started, took Start and A, and went back to a savestate. It builds for Android. **Not tried yet:** sticks, rumble and sound through a
front end, and the core on Android. Its picture always goes through memory, as libretro gets plain pixels, and the GPU option waits for
a reset there too. `--core` and `--control` are forge's: `--core` said who it is and loaded and unloaded a game, and `--control` was not tried.

What is still open in it:

| | |
|---|---|
| A `controls.txt` of an earlier build | it had the stick as four buttons with other names. Those names are now the stick's directions, so such a file makes the stick the D-pad. Choose the defaults in Controls, or delete the file |
| A Controller Pak that a state takes out | the core then gives the pak that the port had when the game started, or none, so forge keeps that, and copies the one from before the state beside it |
| A copy of the save at every state that is loaded | the save has the joybus clock, whose time moves, so each state that is loaded differs from the save and forge copies the save beside itself (`saves/*.before-state-*.sav`), also for games without a clock. Seen with forge's libretro checker and in RetroArch |
| The stick's edge on the keyboard | 80 is a guess, to be measured on a console |
| Pictures with no copy | used in the app on an Intel Arc A750, and checked there with a second Vulkan device in OpenGL's place. Where OpenGL is on another GPU or cannot share, the picture goes through memory |

`apps/n64emu-lab` is forge's lab of stepped consoles (`forge-sweep`). **Its list of games is empty,** so a sweep runs nothing until the list is made.
It was tried on our own test program only. Its directions push the stick and the D-pad together, and its RDP runs on a device of the
CPU type.

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 1, 2 | emuforge's interface and the C API in the library, and mapping buttons from a front end. libretro is a second library beside the program (`apps/n64emu-libretro`), and not the same file, and draws on its own Vulkan device. No WebAssembly core (`apps/n64emu-wasm`): the RDP requires Vulkan (`n64-rdp`) and the CPU/RSP recompilers use Cranelift's native backend |
| 5 | rewind, and of what the base has for a console that draws in 3D, antialiasing (FXAA) and anisotropic filtering. The render scale is there |
| 6 | savestates have versions, and each crate has tests of its state |
| 8 | the standard for its speed, and its measurement in use, in each mode, from the core to the screen |
| 9 | the lab's list of games, and so a public record of what games do. Test programs are not run by `tools/check.sh` or CI yet. The published binary is not tested in every mode |
