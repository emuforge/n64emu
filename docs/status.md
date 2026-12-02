# Status

What works today, and what does not. `ROADMAP.md` says what comes next.

**Games start, and the first pictures are there,** and nobody has played one yet. All parts are joined. Nothing was compared with a console.

- **Starting games:** in a fixed random sample of 40 of a person's own games (seed 20261201), 39 ended their boot and ran their RSP, DMAs, sound and
  RDP: 38 with their own boot code and the CIC found by trial, and Zelda: Ocarina of Time with our own start. The other one is a Virtual Console
  dump whose header's checksum does not fit its data, as its own boot code finds.
- **Games with the 6105 CIC begin with [our own start](hw/controllers-and-pif.md#our-own-start),** as their boot code needs the console's own
  program in IMEM: n64emu does what a boot code leaves, by what the 6102's leaves in n64emu, with three named guesses for the 6105. Of the owner's 43 files with the 6105's boot code, 39 end their boot, and 29 of them
  use the RSP and the RDP for 1,200 frames (Zelda: Ocarina of Time and Majora's Mask, Jet Force Gemini, Mickey's Speedway USA, Star Twins).
  Perfect Dark does not end its boot, Banjo-Tooie draws nothing, and Donkey Kong 64 and Conker's Bad Fur Day stop after their boot. The 6105's
  challenge is not answered. Nobody has looked at their pictures or played them yet.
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

`apps/n64emu` is forge's standalone app (`forge-app`) with a thin layer of ours. **It is built on forge's branch `n64-input` for now,** through a
path in `Cargo.toml` that is replaced by a pinned commit when forge is pushed. It was started on our own test program only, under Xvfb: 120 frames,
sound, a screenshot, and the security chip from the save on the next start. On a hidden screen with the RDP on llvmpipe, an earlier build of it showed
Super Mario 64's title screen and Mario's face with "Press Start" (600 frames in 16.5 s, no errors). **Nobody has played with it.**

- **The controller:** the stick is the gamepad's left stick and W A S D. A key pushes it 80 of the 127 of each way, which is a guess. The C buttons
  are the right stick and I J K L, and the D-pad is the gamepad's and the arrows. All can be changed in Controls.
- **Rumble:** a Rumble Pak's motor makes the player's gamepad rumble, all of the way or not at all.
- **The reset button** is F9 and the menu's Reset game. It is held for one frame.
- **Controllers** are plugged in as forge has them: the first always, and the others while they have a gamepad.
- **Saves:** the game's own is in `saves/`. **Controller Paks are the player's own,** one for each port (`cards/port1.sav` to `port4.sav`), whatever
  game is played. **A save of an earlier build of the app** has the paks in it: such a pak becomes the player's own for its port when that port has
  none. When the port has one that differs, the game does not start, and says so. Both files are left as they are, so that the player chooses which to move away.
- **When the GPU fails,** forge says why, runs no more frames and writes no state, until a state is loaded or the game is reset.
- **All of the core's settings are in the menu,** with the GPU, as the menu scrolls.

What is still open in it:

| | |
|---|---|
| A `controls.txt` of an earlier build | it had the stick as four buttons with other names. Those names are now the stick's directions, so such a file makes the stick the D-pad. Choose the defaults in Controls, or delete the file |
| A Controller Pak that a state takes out | the core then gives the pak that the port had when the game started, or none, so forge keeps that, and copies the one from before the state beside it |
| The stick's edge on the keyboard | 80 is a guess, to be measured on a console |

`apps/n64emu-lab` is forge's lab of stepped consoles (`forge-sweep`). **Its list of games is empty,** so a sweep runs nothing until the list is made
from the owner's files. It was tried on our own test program only. Its directions push the stick and the D-pad together, and its RDP runs on a device of the
CPU type.

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 1 to 9 | everything: nothing runs yet |
