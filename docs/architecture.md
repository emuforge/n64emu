# Architecture

How n64emu is put together, and how its parts run and talk to each other. **Only the interfaces are there,** so
this page says what is decided, and what is not yet. The code of each part comes with its page in [the hardware](hw/README.md).

## The parts

| Crate | What it is | What it needs from outside |
|---|---|---|
| `crates/n64-fpu` | the arithmetic of the processor's floating point unit | nothing. It has no state and no time |
| `crates/n64-vr4300` | the processor, with its caches, TLB and timer | a bus for what leaves the caches |
| `crates/n64-rsp` | the RSP with its memories, registers and DMA. **Its inside is a port** | RDRAM, the RDP's registers and its interrupt |
| `crates/n64-rdp` | the RDP and the VI's filters, on Vulkan. **Its inside is a port** | commands, RDRAM and the VI's registers |
| `crates/n64-cart` | cartridges: file formats, and ROM, SRAM and FlashRAM on the parallel bus | the game's file |
| `crates/n64-pif` | the PIF: the joybus with controllers, paks, EEPROM and the clock, the CIC, and the state in which a game starts | the buttons, and the player's time |
| `crates/n64emu-core` | the console: time, the bus, RDRAM's timing, MI, PI, SI, AI, VI, RI, the RDP's command interface, and all that joins the parts | a game and the buttons |

No other crate knows of the core.

## Time

- **The base time counts 187.5 million ticks a second** since power-on. A cycle of the processor (93.75 MHz) is 2 of them, and one of the RCP (62.5 MHz) is 3.
  Each crate counts its own cycles. Only the core turns one into another. The picture and sound clocks are ratios of whole numbers, with their remainder kept.
- **The processor leads,** and runs up to the next time at which anything else has to happen (`Bus::stop_at`). Events are in one place, as one time to compare with.
  What it does not touch can be left alone. Before it or a DMA reads or changes what another part can see, that part catches up to that time.
- **Times can be too early, and never too late.** Each part that gives one has a test with random states that are stepped exactly.
- **Emulated time never comes from how long the GPU takes.** A model says how long commands take. It is a named guess until there are measurements.

## The GPU and memory

The processor and the GPU share RDRAM. The core gives commands to the RDP when the emulated RDP takes them. Before the emulated time at
which their results are there, the console may not see what they change. So **the core waits for the GPU (`Rdp::finish`) before anything else reads what
they could have written, or writes what they could read or write,** in emulated order. `Rdp::pending` says where that could be. Where commands are still running in emulated
time, what an access sees is a named guess, and the same on each machine. **This has to be tested on two drivers.** If that cannot be kept,
n64emu is not a stepped core, and says so.

## State

Each crate saves its own state with `forge-state`, in sections with versions, from its first version on. What is found ahead or kept for speed is not in it, and
loading a state forgets it. The RDP's part is taken after `Rdp::finish`.
