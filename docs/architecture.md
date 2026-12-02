# Architecture

How n64emu is put together, and how its parts run and talk to each other. [The hardware](hw/README.md) has a page for each part, with
where its facts are from.

**Where it is:** the processor, the RSP, cartridges, the PIF and all of the core are joined. The RDP is not yet: in its place is a
part that gives its commands their time and draws nothing (`NoRdp`), so there is no picture.

## The parts

| Crate | What it is | What it needs from outside |
|---|---|---|
| `crates/n64-fpu` | the arithmetic of the processor's floating point unit | nothing. It has no state and no time |
| `crates/n64-vr4300` | the processor, with its caches, TLB and timer | a bus for what leaves the caches |
| `crates/n64-rsp` | the RSP with its memories, registers and DMA. **Its inside is a port** | RDRAM, the RDP's registers and its interrupt |
| `crates/n64-rdp` | the RDP and the VI's filters, on Vulkan. **Its inside is a port** | commands, RDRAM and the VI's registers |
| `crates/n64-cart` | cartridges: file formats, and ROM, SRAM and FlashRAM on the parallel bus | the game's file |
| `crates/n64-pif` | the PIF: the joybus with controllers, paks, EEPROM and the clock, the CIC, and the state in which a game starts | the buttons, and the player's time |
| `crates/n64emu-core` | the console: time, the bus, RDRAM and its timing, MI, PI, SI, AI, VI, RI, the RDP's command interface, frames, states and saves, and all that joins the parts | a game and the buttons |
| `apps/n64emu-dev` | runs the core for developers, without a picture, and prints numbers: how a game starts, what the RCP does, stops, and hashes of each frame | a game's file |

No other crate knows of the core. **The core meets each part through a trait of its own** (`parts.rs`), and `joined.rs` puts the real ones
behind them. Tests use simple parts in their place, so that what is between them can be seen.

```
                       the processor (n64-vr4300) leads
                                  │ SysAD: bus.rs
   ┌─────────────┬──────────────┬─┴────────────┬─────────────┬─────────────┐
 RDRAM and       the RSP        MI, VI, AI     PI ── the     SI ── the PIF
 its chips       (n64-rsp),     and the RDP's  cartridge     (n64-pif): joybus,
 (memory.rs,     which runs     command        (n64-cart)    controllers, paks,
 rdram.rs)       late           interface                    EEPROM, clock
   │                               │
   └── shared with the RDP (n64-rdp, on the GPU), which gets its commands
       when the emulated one starts them
```

## Time

**All of the console counts one time:** ticks of 187.5 MHz since power-on, which a reset does not set back. A cycle of the processor is
2 of them, and one of the RCP 3. The VI's clock, from which the sound's comes, is a fraction of whole numbers of ticks with its remainder
kept, so no time is lost however it is counted (`time.rs`).

### The processor leads

The processor runs until `Bus::stop_at`: the first tick at which something else has to happen, in the processor's cycles. **It uses the bus
only at cycles before that,** and what it has to do later waits in it. Then everything that is due at that time happens, in a fixed order,
and it runs again. **The rest of the console runs only up to the stop, and never up to the processor's own time,** which can be later:
writes that waited in its buffer can still come, with their own earlier times.

**What happens by itself is in one list,** with one time to compare with: the RSP's next signal, a full sync of the RDP, a block of the PI's
DMA, the end of what the SI does, the PIF, the next sound buffer, a line of the picture, and the limit of a frame. **A time can be too early,
which only costs a stop, and never too late.** At the same time, they happen in this order, and an access of the processor comes after them.

### What runs late

**Most of the console does nothing until something could tell,** and then catches up in one go, in time order. What it does then is
the same as if it had run all the time. Tests compare both, from random states.

| Part | It catches up |
|---|---|
| **The RSP** | before every access of the processor, every event and every state. **The processor only stops for it where it could raise its interrupt or write to the RDP's registers** (its `next_signal`). While it catches up, the core's time is the time of each of its calls, so that what else runs late sees them in their order |
| The RDP's command interface | before every use of RDRAM or its channel, and before its registers are used. Only a full sync is an event, found ahead from what is in its buffer |
| The AI | before RDRAM that it still has to read is changed, before each of the RDP's commands, before its registers are used, and at the end of a frame. Only the start of the next buffer is an event |
| The VI's reads of RDRAM | before every other use of the memory's channel |

## The memory and the GPU

The processor, the RSP's and PI's and SI's DMA, the AI and the RDP's fetches all use RDRAM through one place (`memory.rs`), with a model of
how long each takes and who waits for whom ([Memory and the bus](hw/memory-and-bus.md)).

The RDP's crate does its work on the GPU whenever it can, and **how long that takes is never seen.** The core gives it each command when the
emulated RDP starts it, and from then on, what it does can be seen (a guess). **Before anything reads what the commands since the last
`finish` could write, or writes what they could use, the core calls `finish`.** A test runs the same programs with a GPU that does each command at
once and with one that does nothing until `finish`, and both end in the same state.

## Frames

**A frame is one field of the picture, and it ends where the picture ends,** so that the game's work after that is in the next frame, with
newer buttons. A frame always ends: while the VI is off, after the region's usual time, and never after more than 50 ms of the console's time
([VI and DPC](hw/vi-and-dpc.md#frames-and-pictures)). At its end, all that runs late catches up. **The picture and the sound are made only when they
are asked for,** and neither changes the console, so a frame that nobody looks at leaves the same state.

## How a game starts

1. `n64-cart` opens the file, and the saves are read. **If they cannot be, the console is not made** (`StartError::Save`), so that nobody writes
   over that file.
2. **The security chip (CIC) is found out,** unless a setting or the save says it. Each candidate runs the game's own boot code on a console of
   its own, which has nothing of the player's, until the game ends its boot ([`trial.rs`](#the-trials)).
3. `n64-pif` gives the state in which the boot code begins. What no source gives is in one place, `Unknown`, which a developer can change.
4. The parts are made and joined, and the boot code runs as the game's own program.

A reset leaves the RCP as it is (n64brew, PIF-NUS). The processor starts the boot code again, as after a soft reset, which is a guess.

### The trials

A trial passes when the game ends its boot. It gives up early only when it is certain that the processor can never go on: nothing is active
that the loop could see, no interrupt can be taken, and the processor goes around a loop twice in exactly the same way, with its program and
data out of the cache, so that each word that it reads is seen. Otherwise, it waits for the 5 seconds that the PIF gives a game. Nothing in
it knows how any boot code works. **Which candidate passes first is the order of `n64-pif`.**

## States and saves

**A state is everything that a game can see,** from all parts, each in sections of its own with versions. It is taken after everything has
caught up and the GPU has finished. **When one is loaded, all of it is read into copies and checked first,** together with whether its parts fit each other
in time. Only then do they take the place of what was there. So a state that cannot be used changes nothing.

What batteries keep is part of a state, as games work with that memory. So **`load_state` gives back the saves that it replaced** (`Loaded`),
which the app keeps first. A Controller Pak's data stays in the core while another pak is in its port, and `Console::pak` still gives it. The core writes
no files: the app writes what it gets when the numbers of changes say so, and at its end. **If the app ends without that, a Controller Pak that
was taken out loses what it was given after the last time the app wrote it,** as anything else that the app had not written.

## Speed

There is no work on speed yet. The developer program prints how often the processor stops, and for what. With our own program that keeps the
RSP busy all the time, it stops about 200,000 times in a frame for the RSP, 7 cycles apart. Before the RSP ran late, it was 508,000, 2 cycles
apart. These are counts with one program, and they say nothing of games.
