# The RSP

The RSP is the second processor of the console, a part of the RCP. It runs small programs that games load into it. They prepare lists of
commands for the RDP, and most games make their sound with it too. It has a scalar unit, much like the main processor without
multiplication, and a vector unit, which works on eight numbers of 16 bits at once.

**`crates/n64-rsp` is a port of the RSP of [ares](https://github.com/ares-emulator/ares)** (ISC), by Near, Giovanni Bajo, invertego and the others
in its history. Thank you. The interface to the rest of the console, how it keeps time, and what it finds ahead are our own.
[Its attribution](../../crates/n64-rsp/ATTRIBUTION.md) says what came from where. The rest of n64emu's core is not from ares.
Facts about the memory map are from n64brew's page `Memory_map`.

## What it has

| Part | What it is |
|---|---|
| IMEM | 4 KB for the program. The RSP runs nothing else, and only the processor and DMA can write it |
| DMEM | 4 KB for data. Its loads and stores use only this. Each byte's address wraps around by itself, so nothing has to be aligned |
| The scalar unit | 32 registers of 32 bits. Nothing overflows, and there are no exceptions |
| The vector unit | 32 registers with eight lanes of 16 bits, an accumulator of 48 bits for each lane, and three registers of flags: VCO, VCC and VCE |
| DMA | between RDRAM and either memory, with one transfer that runs and one that can wait |
| Registers | eight, which both processors see. They have the DMA, the status with eight signals, and a semaphore |

**Both processors can see each other only here:** in the RSP's memories, its registers, its interrupt, and RDRAM. The RSP gets to RDRAM only with
DMA. Its COP0 registers 0 to 7 are its own, and 8 to 15 are the RDP's command interface, so a program can give the RDP its commands itself.

## What the processor sees

| Address | What is there |
|---|---|
| `04000000` to `0403FFFF` | DMEM and then IMEM, again and again |
| `04040000` to `0407FFFF` | the eight registers, again and again |
| `04080000` to `040BFFFF` | the program counter, and a register that always reads as 0 here |

- **A write is always of a whole word.** The RCP ignores the size of an access. After a store of one byte, all four bytes are
  what the processor had on the bus.
- **Reading the semaphore sets it.** Whoever reads 0 has it, until any write to it.
- **In SP_STATUS, each flag has a bit that clears it and one that sets it.** Both together do nothing.
- A program ends with `BREAK`, which halts the RSP and can set its interrupt. When it is started again, it goes on with the
  next instruction, also where the `BREAK` was in a delay slot. Writing the program counter forgets such a jump.

## How long instructions take

A step takes one cycle of the RCP (62.5 MHz), and has one instruction, or **a scalar and a vector instruction that run beside each other.** The second
one may not use a vector register or flags that the first one writes. A branch is always the last one of its step, and what is in its delay slot is
alone in a step. A step also waits:

- until a scalar register that was loaded, or a vector register that was written, can be read;
- before a store, when there was a load two steps before. Moves between the units and COP0 count as both;
- for one cycle after a delay slot, when the branch was taken. An instruction at an odd word is then alone in its step.

All that a step does happens at its start, also its accesses to registers. **A step takes five cycles at most.** ares's authors tested its timing
on a console with random programs. Their notes say that it does not cover everything ([below](#what-is-not-known)).

## A DMA, step by step

A program, or the processor, writes the address in DMEM or IMEM, the address in RDRAM, and then the length, which also has the number of rows and the gap between
them in RDRAM. The register that gets the length says which way it goes.

1. **If no transfer runs, this one starts.** Otherwise, it waits, and takes the place of one that already waited. The
   registers show the one that runs, and never the one that waits.
2. **A row starts.** The console says how long it takes ([`Bus::dma_time`](../../crates/n64-rsp/src/lib.rs)), and that does not change any more. When nothing
   else uses RDRAM, it is 8 bytes in each cycle. The time is at least one cycle.
3. **At the row's end, all of its bytes are copied at once,** and both addresses go on. An address in DMEM or IMEM wraps around
   within its memory. One in RDRAM has 24 bits, and wraps too.
4. **The next row starts at the same time.** After the last one, the length reads as `FF8`, and a transfer that waited starts. Here, there is
   no time between rows or transfers, as in ares.

For example, a transfer with two rows of 16 bytes that starts at cycle 100 ends its first row at 102, and its second one at 104. At 102, a read by
the processor sees the data of the first row, as the RSP and its DMA go first. At the same time, a row's end
comes before the RSP's own step.

Halting the RSP does not stop a DMA. A reset does, and nothing of the row that runs is copied, as in ares.

## How it runs beside the rest

- **The core runs the RSP up to a time, in any pieces.** The state is the same as with one cycle at a time, and tests compare that with
  random programs, accesses and loaded states. What happens at that time is included, so **at the same time, the RSP goes first.** What an access
  starts comes after it: a program that is started at cycle 100 has its first step at 101.
- **It says when it could next use anything outside.** That is never later than its first use of RDRAM, of the RDP's registers, or of its interrupt, and
  SP_STATUS and the DMA's registers do not change before it either. It is the end of a DMA's row or the next step, whichever is first. The
  time can be too early, and never too late. It is always later than the last time that the core ran the RSP up to. Tests check this from random states, one
  cycle at a time.
- **It also says when it could next set its interrupt or write to the RDP's registers.** These are the only two things that the rest of the
  console sees without an access of its own, so the core can let the RSP get behind until then, as long as it runs the RSP up to the
  time before anything else that the RSP could see or change, such as RDRAM. This bound is the shortest way through the program in IMEM
  to BREAK, to a write to SP_STATUS or to the RDP's registers, or to the start of a DMA, which could change IMEM. A DMA into IMEM ends it
  at the end of its row. It is found again when IMEM changes, which takes a few microseconds.
- **A loop that waits keeps this bound short.** Its distance to the next of those instructions stays the same each time around, however
  long the wait lasts. In made-up programs that wait for their own DMA, the processor stopped about every 4 to 30 cycles, and not every
  1.5. `run_to_counted` counts this, and another bound that is only there to be counted.
- **A loop that waits is passed** (`wait.rs`, our own). After a jump or branch back, the RSP is compared with what it was the last time
  at the same place: its scalar registers, the program counter, the pipeline, and SP_STATUS with the semaphore. If they are the same, and no
  instruction in between stored, changed the vector unit, wrote a register of COP0, read one of the RDP's, or was BREAK, the next time around does
  the same in as many cycles. Nothing else that an instruction sees can change before the DMA's row ends or the processor does something, and
  both make it forget the loop. So all rounds that end before the caller's time or the row's end are added at once, and **while it is known,
  `next_signal` and `next_event` are the end of the DMA's row, or never.** Tests compare random programs that wait in many ways (for the DMA, the
  semaphore, a signal, the RDP, a count, with stores and with the vector unit) with running each round, in any pieces, with accesses and
  loaded states, and step the exact one cycle by cycle to check both times. `Rsp::set_exact_waits` runs each round.
- **A change of DMEM, the semaphore or the program counter is not among these.** Others can only see those with an access, and before each access
  the RSP first runs up to its time.
- **The state is all that the RSP has,** also in the middle of a row. What it finds ahead from IMEM is not in it.

What an instruction does is kept apart from how it is found and timed, so that a recompiler can be added in a crate of its own: `n64-rsp-jit`, below.

## The recompiler (`n64-rsp-jit`)

**On by default.** `n64emu-dev --no-rsp-jit` runs the interpreter alone, and `--rsp-jit-lockstep` compares each block of compiled code with it. It is
the RSP's front end on `n64-jit`, n64emu's recompiler framework on Cranelift, and has no `unsafe` code of its own. The interpreter stays, runs every step
that uses the rest of the console, and is the reference. It is our own; what each instruction does in it is written again from the port of ares
([its attribution](../../crates/n64-rsp-jit/ATTRIBUTION.md)).

- **One unit per microcode,** entered by a key that has the program counter and the whole pipeline (`key.rs`), so that the time of each step is the
  interpreter's from where it starts. A microcode is a family of IMEM's contents that agree on every word that its units were made from, each compared in full:
  games change words of IMEM that are no code between tasks (Super Mario 64 (USA) changes the word at `0xEC0` in each task), so all of IMEM would be a new
  unit for each task. A unit's entries are the places where runs started or came back from the interpreter, and all that can be reached from them by branches
  and jumps whose targets are known; a place is made an entry the second time that it is asked about, and the unit is then made again.
- **Nodes:** the steps from a place up to a branch and its delay slot, timed and paired when compiling by the interpreter's own rules
  (`n64_rsp::recompile::plan_step`). A node runs only whole: if a step of it would start at or after the limit, the interpreter runs those steps. The scalar
  registers are Cranelift values within a node and are written back at its end; the vector unit is `i16x8` SIMD for its common calculations, and the
  interpreter's own functions for the others. A jump to an address in a register goes on through a table of the unit's nodes. DMEM is at a fixed
  place while a unit runs, and an access at any address that does not pass its end is one load or store. SP_STATUS, SP_DMA_FULL and SP_DMA_BUSY are
  read, and the DMA's two addresses written, in place.
- **A unit that leaves for a key of another unit is followed by that one at once** (`FrontEnd::EXIT_IS_KEY`), without going back to the dispatcher's
  loop: 99% of the leaves in Super Mario 64, Banjo-Kazooie and Star Wars: Rogue Squadron (USA). In lockstep each node comes back.
- **It never calls the console.** It leaves before each step that would (MFC0 from and MTC0 to the RDP's registers, MTC0 that can start a DMA, set the
  interrupt or halt, and BREAK), and `n64-rsp` runs that step with the console, so `run_to`, `run_to_call`, `run_to_signal`, `mark` and `rewind` keep
  the interpreter's protocol. After a branch back it does the interpreter's check for loops that wait; after a round that read the RDP's registers it leaves
  that check to the interpreter, which asks the console, so such loops are passed as without it, and **the scheduler calls the RSP exactly as often.**
- **Checked:** every node against the interpreter from the same state on random programs (lockstep), whole runs with accesses, leads that are taken back and
  runs to a signal against the interpreter in any pieces, and games (below).

**Counters, 900 frames** (`n64emu-dev --rsp-jit --calls`, build `78f3159`, 2026-12-02). The hashes of all 900 frames were the same as the interpreter's
(the reference build `23ec1b7`), and the scheduler's calls of the RSP the same in number and length as the interpreter's.

| | Super Mario 64 (USA) | Banjo-Kazooie (USA) |
|---|---|---|
| The RSP's own runs (`n64-rsp`'s `run_to` and the others, with a program) per frame, RCP cycles each | 4,923 × 90.6 | 14,876 × 47.4 |
| Runs of the recompiler that ran compiled code, per frame | 4,579 | 7,371 |
| Its cycles in compiled code | 96.7% | 42.9% (most of the rest are rounds of loops that poll the RDP, which the interpreter passes) |
| Units compiled during play (no list of hot code yet), and their time | 43, 14.8 s | 35, 7.9 s |
| Microcodes (families) | 9 | 6 |

**What the program accessed, per frame** (`rsp_accesses`, COP0's registers): Super Mario 64 reads SP_DMA_BUSY 4,835 times, SP_DMA_FULL 1,125, SP_STATUS
1,079, DPC_CURRENT and DPC_STATUS 622 each, and writes the DMA's addresses 1,127 each, SP_DMA_RDLEN 438, SP_DMA_WRLEN 689 and DPC_END 621; 1,130 rows of DMA
start and end. Banjo-Kazooie reads DPC_CURRENT and DPC_STATUS 10,700 times each, in loops that wait for the RDP. Between two calls of the console the RSP
runs a median of 16 to 32 cycles in Super Mario 64 and 8 to 16 in Banjo-Kazooie. **So runs end at the console, not in compiled code:** calls that end
sooner (reads of the RDP's registers, the ends of DMA rows) are the scheduler's to make cheaper (`Bus::may_call_ahead` lets a lead read the RDP's registers).

**Hot code and pieces** (`n64emu-dev --hot FILE`, `Console::use_hot_code`): a new key gets a piece of its own with only the code
that the unit's other pieces do not have. The RSP's list has each microcode's words and all keys that it was asked about, and is compiled before the
first frame (as whole units, by `n64-jit`'s `prepare`); a second run compiles nothing during play. The app keeps the list in a file for each game.
User cycles, 900 frames (`perf stat -e cycles:u`, build `3bfbfb3`, 2026-12-02, the core answering `may_call_ahead`, with other work on the machine at
the same time):

| | interpreter | first run | second run |
|---|---|---|---|
| Super Mario 64 (USA) | 39.4G | 50.8G (1,597 units in play, 1,590 of them pieces; 1.0 s compiling) | 41.7G (7 units at start, 2.25 s; none in play) |
| Banjo-Kazooie (USA) | 34.0G | 44.6G (982 in play; 0.5 s) | 35.7G (6 units at start, 1.18 s; none in play) |

**Where a second run's time goes** (`perf record`, by function, put into kinds; build `3bfbfb3`): the processor and the RDP take what they take with
the interpreter. Compiling at start is 24% of Super Mario 64's cycles and 14% of Banjo-Kazooie's. **The RSP's own work in play is about 12.5G cycles
in Super Mario 64 against the interpreter's 21.9G, and 9.8G in Banjo-Kazooie against 14.4G** (sums of the kinds below, not a measurement of their
own). Per piece of work in Super Mario 64, at 4.7 GHz:

| | cost |
|---|---|
| compiled code | 6.0 host cycles (1.3 ns) per RSP cycle, against 54.5 for the interpreter with all that is around it |
| calls from compiled code into Rust (mostly the vector unit's loads and stores, by the interpreter's own functions) | 10.9 host cycles per RSP cycle |
| the dispatcher (`Jit::run`, the directory, keys, places) | about 23 ns per event (5.8 million runs, 4.1 million entries, 6.4 million steps of the interpreter in runs) |
| a step of the interpreter inside a run | about 19 ns |
| a step or block that uses the console, run by `n64-rsp` | about 335 ns, 1.7 million in 900 frames |

So at a call of a few hundred RSP cycles that ends at an access of the console, the RSP would cost about 40% of the interpreter's time.

**Since build `3ac9524`, the vector unit's loads and stores at any address are compiled,** and so are VMOV, VRCPH, VABS, VCH, VCL, VCR, and MFC2 and
MTC2 of whole lanes; a key that is a place inside a node no longer gets a piece of its own; and the interpreter keeps what it found ahead for the last
16 contents of IMEM. In Super Mario 64 (USA), 1200 frames of `n64emu-dev --gpu Arc --pictures` (Ryzen 9 5950X), 228 units are compiled in play
against 1,762, and the whole run takes 103.6G instructions against 151.5G at build `079fc30` (about 8.9 s against
12.2 s), with the same hashes of memory, sound, state and picture in every frame, and in 900 frames each of F-Zero X, The Legend of Zelda: Ocarina
of Time and GoldenEye 007 (USA). Units leave about 17 million times in those frames, mostly at targets of JR that are not in the unit and at
branches into another piece.

**What the RSP takes, 600 frames from power-on** (`n64emu-dev --gpu Arc --frames 600`, instructions in user mode, sampled by function with `perf`, the mean of
three runs, 2026-12-22; runs differ by up to 0.23G in the RSP's side and 0.04G in the whole program). The RSP's side is compiled code, Cranelift and the functions of `n64-rsp`, `n64-rsp-jit` and `n64-jit`. The hashes of all 600
frames are the same in both builds, in these and in eight more games:

| | release 0.1.2 (`8d2f74b`): RSP's side, whole program | with units that follow each other, and shorter nodes |
|---|---|---|
| Super Mario 64 (USA) | 7.86G of 30.14G | 6.24G of 28.45G |
| Star Wars: Rogue Squadron (USA) | 6.75G of 30.78G | 5.02G of 29.13G |

**On a first run, compiling is the largest part after compiled code itself:** 1.4G and 2.1G of the 6.24G in Super Mario 64.

**Code loaded in two places can need a microcode of its own.** A program that loads its parts separately has IMEM in many combinations. One microcode
can know the part in the first place and have old code in the second, and another the reverse. Where a key's code is not what the chosen
microcode has there, the run goes on in the directory of one that fits, and that one is chosen first from then on; when two send runs to each
other, IMEM as it is now becomes a new one (`Front::family_for`, counted as `misfits`). Star Wars: Rogue Squadron (USA) (Rev 1), 900 frames in play from
a savestate, instructions of the whole program, two runs each: 142.8G and 140.1G when such keys were left to the interpreter, and 127.4G and 127.3G
now, with about 440 units compiled in place of 1,400. From power-on, 4,800 frames of the first revision compile 481 units in place of 1,316.

**Another thread makes the machine code during play** (`Jit::set_compile_in_background`, `n64-jit`'s `worker.rs`). The emulation thread makes a unit's IR,
and copies its code to the heap between runs when it is there; until then the interpreter runs its keys, and no other key of that microcode is
asked about. So what comes out is the same, and only when a unit is entered depends on the host. Lockstep and the hot list at the start wait
for each unit. 1,200 frames from power-on without a hot list, three runs of each in turn on a Ryzen 9 5950X with other work on it (2026-12-22):

| | the game waits for each unit | another thread compiles |
|---|---|---|
| The game's time in compiling, Super Mario 64 (USA) | 185 to 211 ms | 22 to 28 ms, 1.1 ms at most for one unit |
| The slowest frame | 45 to 55 ms | 28 to 38 ms |
| Conker's Bad Fur Day (USA) | 231 to 337 ms | 21 to 29 ms, 1.2 ms at most for one unit |
| The slowest frame | 101 to 158 ms | 33 to 44 ms |

Star Wars: Rogue Squadron (USA), 1,300 frames, six runs of each in turn: the slowest frame is 60 to 66 ms when the game waits, always one of the
same few, and 22 to 36 ms with the thread.

It takes 1.2% more instructions in all in the first two, as the interpreter runs more. The table before this one was measured without it.

## High-level emulation (`n64-rsp-hle`)

**Off by default** (`RSP mode = Accurate`). Selecting `RSP mode = Fast (HLE)` in settings (or `--rsp-hle` / `--hle` in `n64emu-dev`) enables
RSP task interception (`#![forbid(unsafe_code)]`), independent of `CPU mode`, and can be toggled live while a game runs.

- **Task interception and transparent fallback:** when the processor clears `SP_STATUS` halt with no SP DMA in flight, `KeptRsp` reads the
  64-byte `OSTask` header from `DMEM[0xFC0..0x1000]` and classifies the microcode by its `ucode_data` banner, full 4 KiB code hash, and
  2 KiB code prefix hash (which ignores trailing linker padding past the end of `aspMain` / `n_aspMain`). Standard F3DEX2 microcodes carry
  `"F3DEX"` banners with `"2.0x"` versions (`fifo 2.` / `xbus 2.`) and route to `GfxF3dex2`, or to a kind of their own for `.NoN`, `.Rej`,
  `F3DFLX` and `F3DEXBG`. `S2DEX` goes to `GfxS2dex`. Other microcodes (`ZSort`, `F3DAM`, and those not recognized) return `TaskOutcome::Fallback`
  and run bit-exactly on LLE `n64-rsp` / `n64-rsp-jit` without changing game behavior.
- **Graphics HLE (`Fast3D`, `F3DWRUS`, `F3DEX`, `F3DEX2`):** executes display lists natively in Rust (matrix stacks, `G_MV_MATRIX` /
  `G_MW_FORCEMTX`, `G_MODIFYVTX` `RGBA`/`ST`/`XYSCREEN`/`ZSCREEN`, directional lighting, spherical and linear `G_TEXTURE_GEN`, fog, frustum
  clipping with optional `.NoN` / `.Rej` near-plane bypass, and triangle setup) and buffers RDP commands atomically per task before emitting
  authentic 64-bit commands directly to `n64-rdp`, preserving full RDP accuracy and upscaling. Tasks encountering a `G_LOAD_UCODE` of an unknown microcode,
  `G_SPRITE2D_BASE` (`0x09`) outside Fast3D, `0xD5` in all but F3DEX 2.04H, or a self-branching CPU/RSP streaming `G_DL` sentinel (`0xDE -> cur_pc`) discard
  buffered commands and fall back cleanly to LLE `n64-rsp`.
- **Graphics arithmetic (`gfx_setup.rs`):** vertices and triangles are computed in the fixed point of the RSP, with its reciprocal and
  reciprocal square root tables. The formulas were found by running synthetic display lists on the LLE RSP with the microcode of a game as a
  closed box, and fitting the RDP commands that came out ([how to compare](../development.md#verifying-hle-against-lle)). Most triangles have
  the same bits as LLE gives. What depends on the version in the banner:

  | | Fast3D, F3DEX | F3DEX2 2.03 and 2.04 | 2.05 and 2.06 | 2.07 | 2.08 |
  |---|---|---|---|---|---|
  | limit of an edge's slope, in pixels per line | 461 | 461 | 461 | 257 | 257 |
  | bits of the reciprocal in a slope | 21 | 19 | 19 | 21 | 21 |
  | order of the clip planes | near, far, top, right, bottom, left | bottom, top, left, right, then depth | as 2.04 | as 2.04 | as 2.04 |
  | corner that the pieces of a clipped triangle share | first | first | last | last | last |
  | alpha of a clipped corner with fog | from its own depth | blend | blend | blend | blend |

  - The second triangle of `G_TRI2` and `G_QUAD` is drawn first, in F3DEX and F3DEX2.
  - `0xB5` draws a quadrangle only in F3DEX 0.9x and `F3DWRUS`. It is cut along the diagonal that spans fewer lines; of equal ones `F3DWRUS` takes the one from the first corner, and F3DEX the other.
  - `F3DWRUS` and the GBI 1 `.Rej` microcodes ignore `G_CULL_FRONT`.
  - `F3DLP.Rej` holds 80 vertices (Quake II uses more than 64).
  - GoldenEye's Fast3D gives the RDP the words of `0xB4` with those of the `0xB2` or `0xB3` after it as they are. The game draws its sky so.
  - Perfect Dark's Fast3D is GoldenEye's with vertices of 12 bytes: place, the offset of the colour or normal in a table, and texture coordinates. `0x07` loads the table, of up to 64 entries.
  - A corner on a clip plane counts as outside, so what only touches the edge of the screen from outside is not drawn. The `.Rej` microcodes draw it.
  - A task starts with the other modes `0xEF080CFF00000000`. A whole `0xEF` command changes what later partial changes build on in F3DEX2 and S2DEX, and not in Fast3D and F3DEX.
  - A Fast3D or F3DEX task starts with one light, a black one, and a red ambient light.
  - F3DEX2 never ends a list that has vertices with lighting and no lights, so HLE leaves such a task to LLE. F3DFLX.Rej has one light, whatever `G_MW_NUMLIGHT` says.
  - F3DEX2 multiplies the ambient light, and the alpha of a lit vertex, by `0x7FFF / 0x8000`: 255 becomes 254.
  - Linear texture generation is a cubic, `x * a + x^3 * b`: `a` is 0.340 and `b` 0.182 in Fast3D and F3DEX, 0.269 and 0.231 in F3DEX2. F3DEX2 up
    to 2.04 takes the first part as if `x` were 1, so its coordinates lie between 17,618 and 32,767. It also gives no light at all to a normal that
    is so long that its cosine passes 1.
  - `G_MODIFYVTX` takes a depth times 32. One that is too large goes to the limit, whole in F3DEX and without its fraction in F3DEX2, and runs over in the `.Rej` microcodes of F3DEX.
  - A task starts with matrices and a viewport of zeros: until a list has loaded both matrices, every vertex has a `w` of zero, and nothing is drawn unless `G_MODIFYVTX` places it.
  - With flat shading, F3DEX2 keeps the alpha smooth. Fast3D, F3DEX and F3DFLX.Rej take all four from the first corner.
  - Fast3D and F3DEX scale `s`, `t` and `w` of a triangle down together when `w` changes by more than its own range from pixel to pixel, which is so
    in slivers.
  - Without `gSPLookAt`, Fast3D and F3DEX take `s` from the normal's `y` and `t` from its `x` (Mario Kart 64's spinning Nintendo logo needs this),
    and F3DEX2 gives the middle of the texture. In Fast3D and F3DEX the red and green of the vertical look-at vector weigh it in `s` and `t`.
  - GoldenEye's Fast3D has no near plane.
  - Blast Corps has a second Fast3D that writes its RDP commands to memory and sends none. It is known by the hash of its code and runs on LLE.

  What the variants do, each found on the microcodes named:

  | | |
  |---|---|
  | whole lines: F3DLX 1.21 and 1.23, F3DLP.Rej 1.23, F3DLX.Rej 1.23, 2.05 and 2.08, F3DFLX.Rej | the height of a corner is rounded to the nearest line |
  | `.Rej` | a triangle with a corner outside the clip box is not drawn, and none is cut. In F3DEX2 the clip ratio (2) widens the box in depth too, on both sides; in F3DEX only the far plane counts |
  | `.Rej` | a vertex outside the box is marked when it is loaded: `0x7FFF` as its `y` in F3DEX2 and as its `x` in F3DEX, and `0x7FFF` as its depth. Only the mark drops a triangle, so a corner that `G_MODIFYVTX` places afterwards is drawn, at that depth |
  | `.Rej`, F3DEX2 | the first triangle of a pair is drawn first, and slopes have no limit |
  | F3DLX.Rej 2.08 and 1.23, F3DLP.Rej 1.23 | slopes are the width times 65536 / lines, without a fraction |
  | F3DLX.Rej and F3DLP.Rej 1.23 | shades are sent even without `G_SHADE` and have no change per line, all attributes start from whole numbers, and one over the area is taken straight from the RSP's table. F3DLX.Rej weighs texture coordinates as F3DEX2 does |
  | F3DLP.Rej 1.23 | textures have no perspective (`w` is `0x7FFF`), and `s` and `t` no change per line |
  | F3DFLX.Rej 2.03F (F-Zero X) | The command `0xD6` loads a table of 256 bytes to `0x8B0` in DMEM. Texture generation leaves `s` and `t` alone and takes the alpha of the corner from the table, at 128 plus the cosine between the normal and the vector at byte 8 of the vertical look-at slot (three halves of 16 bits, 256 is a length of 1, longer ones are shortened). Lights have finer directions |
  | F3DEXBG.NoN 2.08 and a second microcode with the banner of F3DEX.NoN 2.08, known by the hash of its code (both Conker's Bad Fur Day) | `0x10` to `0x1F` draw four triangles, with twelve numbers of 5 bits. Lights have positions, below |

  **Rare's microcodes for Diddy Kong Racing and Jet Force Gemini (`diddy.rs`; Mickey's Speedway USA has the second)** are Fast3D with other
  matrices, vertices and triangles, and no lights:

  | | |
  |---|---|
  | `0x01` | loads one of four matrices from model to clip space and chooses it: its number is in bits 22 and 23, in Jet Force Gemini in bits 16 and 17. There, bit 23 multiplies it with the first |
  | `0xBC`, index `0x0A` | chooses a matrix by its number times 64 |
  | `0x04` | vertices of 10 bytes: place and colour. The count less one is in bits 19 to 23, and bit 16 adds them after those before. In Jet Force Gemini the count is whole, and the first place is in bits 9 to 15 |
  | `0xBC`, index 2 | with 1, vertices stand around vertex 0 in clip space, for sprites |
  | `0x05` | up to 16 triangles of 16 bytes: a flag (`0x40` shows the back too), three vertices, and `s` and `t` of each corner. Bit 16 is for textures |
  | `0x07` | a display list of as many commands as bits 16 to 23 say |
  | `0xBF` | Jet Force Gemini: what the addresses of matrices and vertices count from |
  | `0x02` | Jet Force Gemini: reads 80 bytes. No value in them changed a triangle, so it is left out |

  **Conker's lights (`point_light.rs`)** take 48 bytes: the colour, a direction, a power at byte 12, and at byte 40 a position with four
  coordinates. The last light has a direction only, and there has to be an odd number: with an even one the microcode hangs. A corner's place among
  them is `(clip + offset) * scale`, with both from `G_MOVEWORD` `0x10`. A light gives `power * 2048 / distance^2` of its colour, at most all of it. The
  ambient light and the sum are multiplied by the vertex colour. The second microcode also has normals: `z` is the byte after the position, and `x` and
  `y` come from a table for 32 vertices that `G_MOVEMEM` loads under the number of `G_MV_MATRIX`. They count for the last light, and for the others when
  geometry mode `0x40_0000` is on. A vertex is not lit when the 16 bits after its position are negative. The microcode reads the scale, offset and lights in
  two copies, and HLE uses the second; that they are always the same is a guess from the lists seen.

  Known differences from LLE: the place of a corner made by clipping is up to 2 / 65536 of the edge off, and in Fast3D and F3DEX up to 60 / 65536 when
  the edge ends more than about 170 clip units outside; linear texture coordinates can be one unit off, and so can a colour under
  many of Conker's lights. F3DEX2 up to 2.06 with a near plane loses a
  corner when an edge that it clips spans less than 1.0 in clip space; this is not imitated.
- **Audio HLE:** runs a task's command list with the RSP's own integer arithmetic, so that it writes the samples that LLE writes. The
  arithmetic is learnt with `audio_lab` ([development](../development.md#the-audio-lab)), which gives commands to the game's microcode on an
  RSP of its own and compares what comes out. Three families are known, each in more than one form:
  - `aspMain` (`AudioAbi1`): the envelopes' rate multiplies the volume. In `AudioAbi1Linear` (Blast Corps, Diddy Kong Racing, GoldenEye 007) it
    is added. GoldenEye's first 2 KiB of code are those of the multiplying form, and it is told apart by what follows them.
  - `n_aspMain` (`AudioAbi2`), 184 samples at a time. In `AudioAbi2Surround`, which Rare had from Donkey Kong 64 on, bit 0 of the dry gain
    turns the left side over, and bit 0 of the wet gain the right one.
  - Nintendo EAD's: Mario Kart 64's (`AudioEadEarly`), Star Fox 64's (`AudioEadMiddle`), 1080 Snowboarding's (`AudioEad1080`) and the later
    ones' (`AudioEad`).

  The resampler's filter (64 rows of 4) is read from the microcode's data in RDRAM, where it is found by its shape: the last rows are the first
  ones backwards. A microcode without one falls back to LLE, as do unknown ones. What a command does with counts and addresses that games do not
  send (a count of 0, buffers of the mixers off a multiple of 16) is not reproduced. After the start of a voice, the resampler's state has
  unused words that differ from the RSP's, which leaves its scratch there.
- **Switching microcodes (`G_LOAD_UCODE`, `0xDD` / `0xAF`):** the display list goes on with the microcode at the given address when it is one
  that the HLE knows. Watched with our own display lists on F3DZEX and S2DEX 2.08: segments, matrices and their stack, the viewport, the
  perspective scale, other modes and the scissor stay; geometry mode, texture state, lights, fog and vertices do not. GBI 1 also takes other
  modes back to their start, seen with F3DLX 1.21 and F3DEX 1.23. That the rest is the same in GBI 1 is a guess.
- **What a task starts with:** the high half of the other modes is `0x080CFF` in every microcode watched (Fast3D, and F3DEX, F3DLX and S2DEX
  of both GBIs): perspective, bilinear filter, and both dithers off.
- **Texture rectangles in GBI 2:** `G_TEXRECT` keeps the rectangle, and each `G_RDPHALF_2` draws it. Without one nothing is drawn.
- **`G_CULLDL`:** a corner on a plane counts as outside. GBI 2 `.NoN` leaves the near plane out and culls a volume behind the eye; the limit at
  `w = 0` is a guess.
- **Writing the combined matrix (`G_MW_MATRIX`, GBI 2):** a word counts when the matrix has been made, that is after a vertex load, and until a
  matrix command. In F3DEX 2.04H `0xD5` makes it at once; in 2.08 `0xD5` does not. A task of any other version with a `0xD5` goes to the LLE.
- **S2DEX (`s2dex.rs`):** backgrounds in copy mode and scaled backgrounds, rectangles, rectangles moved by the matrix, sprites, texture loads
  with their status, and the render mode. Command numbers and structures were guesses from general knowledge, and each was confirmed by
  what the exact RSP makes of display lists of ours (`n64emu-dev --gfx-probe`); the arithmetic was fitted to such recordings. Compared on
  1.03, 1.06 and 2.06 with random cases that the fit had not seen:
  - Copied backgrounds are the same in 298 of 300 cases, also when the words of the structure do not fit each other: the microcode takes the
    length of a row, and the bytes of a load, as they are given, and does not look at the image's width.
    The bytes of a load are at `0x26` of the structure. 1.07 and 2.0x take them from `0x20`, with `0x26` as the bits above, when the image is
    loaded as tiles: 540 of 540 cases with random words are the same (90 each for 1.03, 1.06, 1.07, 2.06, 2.07 and 2.08). Rows that are not whole 8-byte words go
    to the exact RSP when the first one shown is odd.
  - A row of a scaled background is as long as the whole texels of the image's width, down to whole 8-byte words. That held at each of 748 widths. With
    less than one word the microcode loads something else or stops, and the task goes to the exact RSP.
  - Rectangles are the same in 97% (175 of 180), and those moved by the matrix in 91% (163 of 180). The rest is a quarter of a pixel off.
  - Turned sprites are two triangles. The first has the highest corner and its neighbours. Their words are the exact RSP's in 579 of 600 random
    triangles in each of 1.06, 1.07, 2.06, 2.07 and 2.08; the rest have an edge less than one line high. In 1.03 332 of 600 are the same. It divides
    in a simpler way, and where some corners lie is not known. Of the pixels that sprites cover, 0.09% (2.06), 0.06% (1.06) and 0.6% (1.03) differ.
  - Left to the exact RSP: the command that chooses another list (`0xB0`, `0x04`), turned sprites smaller than what the mode takes off them,
    and in 1.03 those with mode bit `0x02`, which moves edges in a way that is not known.
  When the RDP copies or fills (cycle type 2 or 3), a sprite's rectangle ends 4 quarter pixels earlier on both axes and its S step
  is four times as large. Backgrounds and turned sprites are the same in every cycle type. Measured in 1.03, 1.06, 2.06 and 2.08.
- **Sprites of Fast3D 2.0H (`sprite2d.rs`, commands `0x09`, `0xBE` and `0xBD`):** learnt and confirmed in the same way. Unscaled sprites on whole lines are the
  same as the exact RSP's in every random case, other than bits that the RDP does not use. Scaled ones, and ones that start inside a line, are left to
  the exact RSP.
- **L3DEX:** lists that only set state are handled as F3DEX. One that draws a line or a triangle is left to the exact RSP.
- **Timing and `DPC_FREEZE` pacing:** handled tasks complete natively and schedule `SP_INTR` and `DP_INTR` independently so `osSpTaskStartGo`
  and OS schedulers observe authentic completion ordering. Audio tasks complete in `2,000` RCP cycles. Graphics tasks mirror real
  `F3DEX`/`F3DEX2` FIFO microcode: they clear `DPC_XBUS` (leaving `DPC_FREEZE` untouched), and if the processor had set `DPC_FREEZE` (as
  Rareware's engine does in Donkey Kong 64, Banjo-Kazooie, and Banjo-Tooie to pace frames across VI interrupts), `KeptRsp` stages a
  zero-length `DPC_START`/`DPC_END` pair so `DPC_STATUS` reads `FREEZE | CBUF_READY | END_VALID | START_VALID` (`0x682`) and pauses the task
  until the processor writes `DPC_CLR_FREEZE`. Once unfrozen, `SP_INTR` paces by `4,000 + 100 * rdp_cmds` (capped at `120,000` RCP cycles),
  `DP_INTR` paces by `Dpc::estimate_hle_cycles` (the same `Dpc::Drawing` rasterization and texture-load model used in accurate mode, at least
  `+2,000` cycles after `SP_INTR`), and deferred RDP commands flush when `DP_INTR` fires so double-buffered framebuffers are not overwritten
  while VI scans out the prior frame. If the processor writes `SP_SET_SIG0` (`osSpTaskYield`) while a graphics task is pacing its `SP_INTR`
  (or queued before thaw), `SP_INTR` completes promptly (`+1,000` cycles after yield/thaw) so audio tasks are never delayed while `DP_INTR`
  preserves RDP frame pacing. Before saving a state or switching back to LLE mode live, `KeptRsp::drain_hle` flushes any paused or pending
  HLE task into hardware registers and `RealRdp` so the state remains self-contained and resumable in both HLE and LLE.

## How it was checked

- **It was compared with ares's own RSP,** compiled by itself at the same commit, with nothing else of ares: one step at a
  time from random states, random programs after each step, DMA in each cycle, and the divisions with all inputs of 16 bits and some of 32. What was left out
  is in the [differences](#differences-from-ares). That the two agree does not show that ares is right.
- **The crate's own tests** compare multiplications with accumulators of 48 bits, comparisons and clips with numbers of 32 bits, and loads and stores with
  a second way to write their rules. Others have small programs for all of the above.
- **The recompiler** is compared with the interpreter: every node from the same state on random programs, and whole runs in any pieces
  ([above](#the-recompiler-n64-rsp-jit)). In games, the hashes of 900 frames of two games were the same with and without it.
- **Not checked yet:** test programs on this core, and the console.

## Differences from ares

- **Rows of a DMA end at their exact times.** In ares, rows end between steps of the RSP, and at most one of them ends after each step. So times can
  differ when a program starts a transfer with several rows, or one that has to wait. Such transfers were only compared while the RSP was halted.
- **The program counter can be read while the RSP runs.** ares gives a random number, as its notes say that the console gives garbage. n64emu is the same each time, so it gives
  the program counter. What the console really gives is not known.
- **Opcodes that some emulators use for debugging** (emux) do nothing, and wait for no register.
- **ares lets its parts run ahead of each other, and brings them together at some accesses.** n64emu does not. Each access has its own time.

## What is not known

- **When the bytes of a row move on the console.** Here, all of them move at the row's end.
- **If there is time between rows or transfers,** or before the first one, and how long a row really takes. 8 bytes in each cycle is what ares has, which names no source for it.
- **What single step does.** The flag can be set and read, and does nothing, as in ares.
- **What a reset in the middle of a row does,** and what the memories have at power-on. Here they are 0, as in ares.
- **If the RSP still waits for older instructions after it was halted and started again.** It does here, as in ares.
- **Four things that ares marks as unverified:** that control register 3 is VCE, when it is read and when it is written, and
  that VEQ, VNE and VGE clear the upper half of VCC. *VLT does the same, without such a mark.*
- **Parts of the timing.** ares's authors say that the times of instructions that do not exist are not there, and that a few cases are missing in which two instructions cannot
  run beside each other.
- **Where the accesses of a step are in time,** when the step first waits for a register. Here they are at its start.
- **What a jump to an address that is no multiple of 4 leaves in the program counter.** Here, as in ares, its lowest bits stay,
  and the instruction is the one of that word.

## What a test program could measure

- **When the bytes of a row move to RDRAM.** A program fills DMEM with zeros, and starts a DMA of 4 KB in one row to RDRAM. Right after that, it writes
  another number to one word after the other, from the last one to the first. Words that have that number in RDRAM were copied after the program
  wrote them, and the others before. The same is done from the first word to the last one, and with a wait before the first write. With
  the copy at the row's end, as it is here, all that the program wrote during the row arrives.
- **When they move from RDRAM.** A program starts a DMA of 4 KB in one row to DMEM, and reads one word of it again and again. It counts until
  that word changes. The same is done with other words, and with SP_DMA_BUSY. Here, all of them change together with SP_DMA_BUSY, which only
  becomes 0 after the last row.
- **How long rows take, and if there is a gap.** A program counts until SP_DMA_BUSY is 0, for 1 to 512 times 8 bytes in one row, for 1 to 256 rows
  of 8 bytes, with and without a gap in RDRAM, and with a second transfer that waits. Here, each takes one cycle for 8 bytes. With RDRAM, the gap and the page in RDRAM can matter,
  so the same is done with several addresses. The main processor should run in its cache and not use RDRAM meanwhile.
- **What the registers show during a row:** the addresses and the length, read again and again. Here they only change at a row's end.
- **What halting, a write to the program counter, and the time between halt and start do** to a DMA, and to a register that the next
  instruction waits for.
- **What the program counter reads as** while the RSP runs, and what single step does.

None of these has been run yet.
