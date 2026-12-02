# Status

What works today, and what does not. `ROADMAP.md` says what comes next.

**Games start, and the first pictures are there,** and nobody has played one yet. All parts are joined. Nothing was compared with a console.

- **Starting games:** in a fixed random sample of 40 of a person's own games (seed 20261201), 38 ended their boot, with the CIC found by trial, and ran
  their RSP, DMAs, sound and RDP. **Games with the 6105 CIC do not start yet** (two in that sample): their boot code stops early, and why is not known.
  Super Mario 64 (USA) showed its title screen and Mario's face in the app, on a hidden screen, with the RDP on llvmpipe.
- Values that no source gives, and with which games start, are named guesses: the stack pointer at the start of the boot code, and what a 32-bit write
  in MI's normal mode puts on the other half of the bus ([memory and the bus](hw/memory-and-bus.md), [the PIF](hw/controllers-and-pif.md)).

The parts:

- **The processor's interpreter,** from NEC's manual: tested with its own programs, and cut into pieces in many ways with the same result. What the manual does not say is a
  [named guess](hw/cpu.md), and the multiplication bug of early consoles is missing.
- **Floating point arithmetic:** agrees with exact calculations. Nine choices are [guesses](hw/fpu.md#what-is-a-guess).
- **The RSP's interpreter,** a port: it agreed with ares wherever the two were compared. [The RSP](hw/rsp.md) says what was not compared and what is not known. It is not fast yet.
- **The RDP and the VI's filters,** a port, on Vulkan: the same bytes as the original in our own 63 lists of commands, except where the original has no defined result or its noise is not used,
  and the same on two drivers (Intel Arc and llvmpipe). **It is joined to the console,** on the Vulkan device that a setting names, and by default on one that runs on the CPU (llvmpipe). Our own programs
  draw from RDRAM and from DMEM, a full sync raises its interrupt, states are saved and loaded around commands that are not done, and the VI's picture of a field shows what was drawn, on llvmpipe only.
  Registers of the VI that change by line are not ported ([the RDP](hw/rdp.md)).
- **Cartridges and the PIF:** file formats, saves, controllers, the clock and the state in which a game starts. Each is tested by itself, and **no game was started with them.** Not everything about that state is known,
  the 6105 and 7105 challenge is not answered, SRAM of more than 32 KB cannot be saved in full, and Controller Paks have one bank
  ([cartridges](hw/cartridges.md), [the PIF](hw/controllers-and-pif.md)).

## The app

`apps/n64emu` is forge's standalone app (`forge-app`) with a thin layer of ours. It was started on our own test program only, under Xvfb: 120 frames, sound, a
screenshot, its save, and the security chip from the save on the next start. On a hidden screen with the RDP on llvmpipe, Super Mario 64 showed its title
screen and Mario's face with "Press Start" (600 frames in 16.5 s, no errors). **Nobody has played with it.** What forge-app
does not have yet is marked `GAP` in its code, and is this:

| Missing in forge-app | What the app does until then |
|---|---|
| Analog axes | **The stick is four buttons that push it all the way,** 80 of the -128 to 127 that n64brew gives (a guess) |
| The right stick, and stick directions, on gamepads | the C buttons are I J K L on the keyboard, and **on a gamepad only once they are chosen in Controls** |
| More than 16 buttons | **the D-pad is on T G F H of the keyboard only,** and cannot be changed in the menu |
| More than 16 rows in the menu | the paks of controllers 2 to 4 are not in the menu, and keep their defaults |
| Rumble | the Rumble Pak's motor is not felt |
| Frames, pictures and states that can fail | a failure of the GPU is logged, the picture is black and no frames run. **A state saved then is the last good one** (the last saved or loaded, or the one from the start). Loading a state goes on |
| Saves given before the console is made | the console is made when forge gives the save, or when it is first used |
| Saves of the player's own, apart from the game's | **Controller Paks are kept in the game's save** |
| Settings whose values are found when the app runs | the list of Vulkan devices is made once at the start |
| The console's own reset button | Reset game turns the console off and on |
| Which controllers are plugged in | only the first one is |

`apps/n64emu-lab` is forge's lab of stepped consoles (`forge-sweep`). **Its list of games is empty,** so a sweep runs nothing until the list is made
from the owner's files. It was tried on our own test program only. Its directions push the stick and the D-pad together, and its RDP runs on a device of the
CPU type.

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 1 to 9 | everything: nothing runs yet |
