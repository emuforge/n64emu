# Nintendo 64 games

n64emu plays Nintendo 64 games from `.z64`, `.n64` and `.v64` files, also in ZIPs.
**It is new.** [Status](status.md) says what works, and what does not.

## In a libretro front end

n64emu is also a libretro core, for RetroArch and other libretro front ends. It is the library beside the program
(`libn64emu_libretro.so` on Linux, `libn64emu_libretro.dylib` on macOS), and this puts it, with its `.info`, in the front end's folder of cores:

```
n64emu --install-libretro ~/.config/retroarch/cores
```

There, the front end has the window, sound, gamepads and menu. n64emu's settings are its core options: the GPU, the render scale and the
Pak. **The RDP draws on a Vulkan device of its own,** which the GPU option chooses, and each picture is read back and given to the front end
as plain pixels, so a computer without Vulkan cannot run it. On the RetroPad, which is named by position, the left stick is the stick, the
right stick is the C buttons, the bottom button (B) is A, the left one (Y) is B, L2 is Z, and L, R, Start and the D-pad are the console's.
A Rumble Pak rumbles through the front end. A game's own saves and Controller Paks are in the front end's save folder, in `n64emu/`, as the app
keeps them in its own folder, with each game's hot code and list of shaders. Savestates are the front end's.

## Where it comes from

n64emu is our own implementation, written from scratch from public documentation and tests, **with three parts that are
ported,** each in a crate of its own:

- **The RDP and the VI's filters,** which draw the picture on the GPU, are a port of
  [paraLLEl-RDP](https://github.com/Themaister/parallel-rdp-standalone), by **Hans-Kristian Arntzen (Themaister)**, under the MIT license.
- **The RSP,** the second processor, which most games use for geometry and sound, is a port of the RSP of
  [ares](https://github.com/ares-emulator/ares), under the ISC license. Its history names **Near,** who wrote the first version,
  **Giovanni Bajo,** who corrected most of the instructions' corner cases, the registers and the DMA, and **invertego,** who wrote its
  timing, with others.
- **The answer of the 6105 security chip to a challenge,** which some games ask for while they run, is a port of
  **X-Scale's** algorithm (2011), under a BSD license. X-Scale found it from recorded challenges and answers alone, which **Azimer and
  Tooie** had found in Jet Force Gemini and Banjo-Tooie.

Everything else is ours: the main processor and its floating point unit, the memory and its timing, the console's interfaces, cartridges
and their saves, the PIF, controllers and paks, and how a game starts. Our code is MPL-2.0. [How it was made](how-it-was-made.md) says
how, and [the credits](../ATTRIBUTION.md) name all that it rests on.

**These people and projects found out how this console works, and wrote it down for everybody.** They have no part in n64emu,
and it could not be there without them. Thank you:

- **Everybody who writes [n64brew.dev](https://n64brew.dev).** Its pages about the memory map, RDRAM and its interface, the MI, the PI,
  the SI, the AI, the VI, the RDP's command interface, the PIF, the security chips, the joybus, FlashRAM, the Controller Pak and the Rumble
  Pak are what nearly every part of the console that is ours rests on. The people who measured the memory's times on a console and
  published them there gave the first numbers that n64emu's model was fitted to.
- **NEC,** for the VR4300's public user's manual, which the processor and its floating point unit are written from, and for the data book
  of its RDRAM chips, which the memory's times come from.
- **Giovanni Bajo and thekovic,** for libdragon's own boot code, under the Unlicense. Its source and documentation told us what a
  game's boot code finds at its start.
- **Themaister,** for paraLLEl-RDP, and **Near, Giovanni Bajo, invertego** and the other authors of ares, for its RSP, and **X-Scale,** for the 6105's answer, as above.
- **The makers of SummerCart64,** whose flashcart and its documentation let our own measurement programs run on a console and send their
  results back. That is how what a 6105's boot leaves was measured.
- **Aaron Wilcott, and Elitendo,** for their public list of what each game saves to, which tells n64emu which chip a commercial game has.

If somebody is missing or something is wrong, please say so: that comes first.

## What we added

It has no base but for the three ported parts, so most of it is ours. Some of what it does:

- **Measurements on a console.** Two small programs of ours ran on a console, through a flashcart with USB. They confirmed the floating
  point unit's default NaN and seven of its rules and corrected one, and gave the time of RDRAM's reads, the time of DMAs, the byte lanes of
  the bus and the ninth bits of RDRAM. n64emu was changed to fit them, and the pages say where it still does not
  ([how](how-it-was-made.md#measurements-on-a-console)). Two more measured **what the 6105's boot leaves**, for the games with that chip:
  one of them is a boot code of ours, signed for the 6105 by brute force on a GPU in four and a half hours, that dumped RAM right after a
  reset of Donkey Kong 64 ([how](how-it-was-made.md#what-a-6105s-boot-leaves-2026-12-04)).
- **The security chip and the save chip are found from what the game does,** with no list of games
  ([the PIF](hw/controllers-and-pif.md#how-n64emu-finds-the-chip), [cartridges](hw/cartridges.md#what-a-game-saves-to)).
- **It does nothing until something could tell.** Parts catch up in one go, and loops that wait are passed with the same result. In three
  games, that took 29 to 54% off the core's time for 600 frames ([architecture](architecture.md#speed)). Then the RSP was made to run ahead of
  the processor up to its next use of the bus, and more of the same kind: that took 22 to 45% off the computer's cycles for 900 frames of four
  games, each step checked frame by frame. These numbers are the core's alone, on one computer. **How fast games run in the app now has not
  been measured** ([how it was made](how-it-was-made.md#speed)).
- **The RDP on a real GPU,** which the app chooses by itself, with a picture that the window's OpenGL takes from the GPU without a copy, and a
  **render scale** of 1x, 2x or 4x that is drawn beside the exact picture, so that the game sees no difference ([the RDP](hw/rdp.md)).
