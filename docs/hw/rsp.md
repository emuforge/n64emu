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
  1.5. Counts in games will show more. `run_to_counted` counts this, and another bound that is only there to be counted.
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

What an instruction does is kept apart from how it is found and timed, so that a recompiler can be added in a crate of its own. There is none yet.

## A recompiler: the plan

**Nothing of it is built, and the owner decides how far it goes.** In Super Mario 64 (USA), the RSP's functions take about 53% of the developer program's time in
900 frames, about 15 ns of host time for each of its cycles, and the core runs it in pieces of about 8 cycles.

1. **Blocks, in safe Rust in this crate:** the steps from an address up to a branch and its delay slot, with their cycles found ahead from the pipeline's
   state at the start, kept for each address and state, and forgotten when IMEM changes. Running one does no fetching, pairing or pipeline work.
2. **Machine code, only if the owner wants it after that,** in a crate of its own that has all of the `unsafe` (`n64-rsp-jit`), behind a trait of this crate. As in
   ares's recompiler, the scalar unit and the time would be machine code, and the vector unit would call this crate's own functions. The way to make the code would most likely be
   `dynasm` (MPL-2.0), as a new dependency of the workspace.
3. **The interpreter stays, and is the reference.** A switch runs it alone. The same random tests compare both after each call, and the hashes of each frame in games.

Without any cost of the RSP, those 900 frames would take about half as long. A recompiler with the vector unit as calls is guessed to make the whole about 1.4 to 1.6
times as fast. That is a guess from a profile, not a measurement.

## How it was checked

- **It was compared with ares's own RSP,** compiled by itself at the same commit, with nothing else of ares: one step at a
  time from random states, random programs after each step, DMA in each cycle, and the divisions with all inputs of 16 bits and some of 32. What was left out
  is in the [differences](#differences-from-ares). That the two agree does not show that ares is right.
- **The crate's own tests** compare multiplications with accumulators of 48 bits, comparisons and clips with numbers of 32 bits, and loads and stores with
  a second way to write their rules. Others have small programs for all of the above.
- **Not checked yet:** test programs on this core, games, and the console.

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
