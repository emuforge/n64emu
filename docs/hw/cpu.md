# The processor

The Nintendo 64's main processor is a VR4300 from NEC, a 64-bit MIPS processor (MIPS III) at 93.75 MHz. It has a
floating point unit, two caches, a TLB and a timer. n64emu has an **interpreter** for it, in the crate `n64-vr4300`. It is written
from the manual below. **It has not been compared with a console yet.** What floating point instructions compute is a part of its own (`n64-fpu`).

"The manual" is NEC's *VR4300, VR4305, VR4310 64-Bit Microprocessor User's Manual*, U10504EJ7V0UM00 (7th edition). Numbers in
brackets are its sections. No test program was used, and no other emulator's source. What the processor sees outside itself, such as RDRAM and the RCP, is the console's part.

## How it meets the console

The processor leads. The console lets it run up to a time, the stop, and it calls the console's bus for what its caches do not have.
**No call is for a time at or after the stop.** An access whose turn comes later waits, also in the middle of an instruction. So what
is due at a time always comes before an access at that time. The crate's own documentation has the exact rules.

An example, step by step. A program stores to a register of the RCP at cycle 1000, and the next instruction is a long division:

1. The store goes around the caches, so it goes to the write buffer. It is on the bus at cycle 1004, if nothing else is. The program goes on at once.
2. The division starts, and needs 69 cycles. It has changed nothing when they have passed.
3. The write is made before the division's result is there, with its own time. If it makes the RCP raise an interrupt, the division is
   aborted, and is run again after the interrupt.

## The pipeline

The processor has five stages: IC, RF, EX, DC and WB (4.1). They all move together, or all stand still (4.6). So n64emu has one
time for the whole pipeline. It goes from instruction to instruction, and adds the cycles in which the pipeline stands still.

- **The next instruction is always fetched before the current one uses memory,** as in the pipeline. A store or CACHE
  cannot change it any more. Its line is filled first, unless the current instruction raises an exception in EX (4.7.3). It
  is also the slot after a branch or jump.
- **EX goes on while RF and DC wait,** and RF starts to wait only after DC (4.6.1, 4.7.3). So of a long division and a cache miss at the same
  time, only the longer one counts.
- **An interrupt is taken in DC** (figure 4-12), so after the cycles that an instruction needs in EX. It comes after the
  instruction's own exceptions (4.7.6).
- The slot of a "likely" branch that is not taken does nothing, but has been fetched and needs its cycle.

| What | Cycles | From |
|---|---|---|
| any instruction | 1 | 1.6 |
| MULT, DIV, DMULT and DDIV, also unsigned, in EX | 5, 37, 8, 69 | table 3-12 |
| ADD, MUL, DIV and SQRT of singles; of doubles, in EX | 3, 5, 29, 29; 3, 8, 58, 58 | table 7-14 |
| conversions to and from integers; CVT.S.D; other floating point instructions, in EX | 5; 2; 1 | table 7-14 |
| ADD, MUL, DIV, SQRT or an integer conversion that ends early, in EX | 2 | 7.5.6 |
| the next instruction uses what a load gives, or a floating point result | 1 more | 4.6.5, 7.5.6 |
| the next instruction uses the data cache after a store | 1 more | 4.6.7 |
| a page that is not in the micro-TLB, but is in the TLB | 3 more | 4.6.2 |
| a cache miss, without the bus's time | 6 or 7 more | tables 11-1 and 11-2 |
| an exception | 5 more: 2 (4.7), and 3 to fill the pipeline | figure 4-1 |
| ERET | 2 more | note α in chapter 19 |

**A cache miss** needs 1 cycle until it is found, 1 to the write buffer, 1 or 2 to meet the bus's clock, 2 to the bus, and 1 back at the end. Between them is the time of
the memory, which the bus says. The wait for the bus's clock depends on the absolute time: 3 cycles of the processor are 2 periods of that clock (62.5 MHz).
Count goes up with every second cycle (6.3.3).

## The caches

Both caches are found by the virtual address and checked with the physical one (11.2). They have their real contents, tags and
states. **So a game sees old data or instructions where a console would,** such as after a DMA without CACHE, or when a program
changes its instructions.

- The instruction cache has 512 lines of 32 bytes. The processor waits for a whole line (4.6.3).
- The data cache has 512 lines of 16 bytes, and writes a line back when it is replaced (11.3). The doubleword with what the program
  needs comes first (12.12.2). After a load, the pipeline goes on as soon as that is there (11.3.2). A store waits for the whole line (4.6.7). Another access to the line waits until
  it is complete, and so does the bus.
- All operations of CACHE in the manual's table (16.6) are there. **Four of them were measured** on the data cache of one console, the owner's
  (`n64-bench/console/m2-2026-12-01.txt`): Index_Write_Back_Invalidate and Hit_Write_Back_Invalidate write a dirty line back and not a clean
  one, Hit_Write_Back writes nothing of a clean line and keeps it, and Hit_Invalidate drops a dirty line without writing it. n64emu gives the
  same 24 figures.

**The write buffer** has 4 doublewords (4.9). It takes stores that go around the caches, and lines that are written back. The pipeline only waits
when it is full. Requests go out in order, so a read comes after all earlier writes (12.4.1). Only the dirty line that a miss replaces goes out
after the miss's read (12.5.2).

## Addresses and the TLB

Kernel, Supervisor and User mode have the address spaces of 5.2, with 32-bit and 64-bit addresses. The TLB has 32 entries, with pages from 4 KB to 16
MB. Instructions also use a micro-TLB of the two 4 KB pages that were used last (1.5.1). If two entries match an address, the TLB
shuts down until a reset (5.1). A miss has the vector for 64-bit addresses when the space that the address is in has them (6.4.8). In User mode, Status can reverse the order of
bytes (16.1).

## Exceptions, resets and stops

All exceptions of chapter 6 are there, in the order of table 6-5, but for what the next section says. There are cold and soft resets, and the
NMI. When a read has no answer, the processor does nothing until a cold or a soft reset, and an NMI does not help (14.1). A
savestate keeps that. What a write without an answer does is not known, and not emulated.

## Where the manual contradicts itself

| What | What it says | Here |
|---|---|---|
| table 3-12 | the cycles are "stalled", and also "required" | all of the cycles in EX |
| interrupts and bus errors | table 6-5 has a data bus error first. 4.7.6 has it after a cache miss, and that after an interrupt | 4.7.6 |
| clearing IP7 in Cause | 6.4.18 and 14.4: that ends the timer's interrupt. 6.3.6: only IP0 and IP1 can be written | 6.3.6: only writing Compare ends it |
| Index_Write_Back_Invalidate | 16.6: it writes back a line that is not invalid. 11.3.1 and figure 11-6: only dirty lines are written back | only dirty lines |
| using what MTC1 wrote | 7.5.1: it has an interlock. 7.5.6: it has none | none |
| 64-bit floating point instructions in 32-bit User and Supervisor mode | their pages and 6.4.13: reserved. Figure 17-3: "unimplemented operation" | reserved |
| codes of COP1 with a gamma, such as format 18 | figure 16-1: reserved instructions. Figure 17-3: unimplemented operations | figure 17-3 |
| the immediate of TLTIU and TGEIU | table 3-18: no sign. 16.6: with its sign | with its sign |
| the vector of a TLB miss | 6.4.8 goes by the space of the address. 5.2.2 to 5.2.4 can be read as the mode | by the address |
| Random | it is read-only, and its bit 5 can be written (5.4.2) | only bit 5 can be written |

## What is a guess

**Each of these is a named constant, or is marked where it is used, so that a measurement can replace it.** The manual does not say more.

Time:

- **The wait for the bus's clock:** both clocks start together at time 0, also after a reset. An edge at the very start of a cycle is too
  early. Times are rounded up to whole cycles. Together, this makes the wait 2 cycles if the cycle's number is a multiple of 3, and 1 otherwise.
- **CACHE:** 1 cycle more, but for reading a data tag, besides its accesses. 4.6.8 has no number.
- **The write buffer:** a write needs 4 or 5 cycles to the bus, as a read's address does after its first cycle. Each store needs one doubleword of the buffer, also one of a part of
  a doubleword. A data line needs two, and a line of instructions all four. A place is free when the bus is done with the write.
- **The second half of a data line** comes 3 cycles after the first one.
- **Accesses around the caches** have the same 6 or 7 cycles as a miss. Instructions are fetched one word at a time.
- **The micro-TLB** is not used for addresses that are not mapped. Writing the TLB or changing the address space in EntryHi empties it.
- **A store makes the next instruction wait** only if both use cached addresses.
- **What MFC0, DMFC0, SC and SCD give** has the same interlock as a load. With FR = 0, the two halves of
  a floating point register count as one for the interlock.
- **Which conversions end early:** those of zero, infinity, NaNs and denormal numbers, and of 64-bit integers that are too large.

CP0 and memory:

- **MTC0 and DMTC0** have an effect from the next instruction on (`CP0_WRITE`). **Measured for Count** on one console, the owner's
  (`n64-bench/console/m2-2026-12-01.txt`, our program `tools/console/m2.c`): MFC0 right after MTC0 to Count read the new value. CP0 is written
  in WB and read in DC (4.6.9), which is the same cycle for the next instruction. That the other registers are the same is a guess. Chapter 19
  asks for more instructions between them, as it is meant for programs and also covers other processors. The results of TLB instructions are
  there at once.
- **32-bit addresses:** only the low 32 bits of an address count, in all modes. The manual says so for Kernel mode.
- **LLbit** is cleared when the linked line leaves the data cache. LL works in the same way without the cache.
- **After a bus error,** the line is not valid, and its old contents are gone. A dirty old line is still written back. Fill in CACHE raises a data bus error.
- **When Count and Compare are made equal** by writing one of them, the timer's interrupt comes at once, and it stays after 0 is written to
  Cause. Writing Compare clears it. **These were measured** on the owner's console (the same record): Count written equal to Compare and one
  below it set IP7, one above it did not, and so does n64emu. **Count goes up with even cycles, which the same record does not fit:** read
  0 to 4 instructions after it was written, it was 0, 0, 0, 1 and 1 there, and is 0, 1, 1, 2 and 2 in n64emu. On the console it goes up 3 cycles
  after the write, and every 2 after that. With 5 instructions or more, the next line of the instruction cache comes in between on the
  console, and one instruction later in n64emu. Neither is changed yet.
- **A shut down TLB** finds nothing. TLBP finds nothing if several entries match. PageMask values that are not in table 5-7 are used as they are. Bits of a frame's number that are inside of a
  page do not count.
- **MTC0 to a 64-bit register** writes its 32 bits with their sign, and DMFC0 reads a 32-bit one in the same way. Registers
  that do not exist are 0.
- **PRId is `0B10` and FCR0 `0A00`,** as one console, the owner's, has them (`n64-bench/console/m1-2026-12-01.txt`): other consoles may have
  other revisions. KSU = 3 is User mode. When other exceptions come, CE in Cause is 0.
- **With the order of bytes reversed,** the two instructions of a doubleword change places too.
- **After turning on and after a reset:** registers and caches are 0 at first. The TLB's entries are for addresses that are never looked for. Resets keep the caches,
  and lose the writes that wait.

Instructions:

- **32-bit instructions with registers that are not sign-extended** do what the manual's formulas say. It calls the result meaningless.
- **Divisions by zero,** but for DIV: B.1.6 has values without naming an instruction. The most negative number divided by -1 gives itself.
- **What the manual calls undefined for floating point registers:** with FR = 0, an odd number in arithmetic or with 64 bits is the even one before it. A 32-bit result leaves the upper half as it was.
- **A branch in a delay slot** counts its own target and return address from its own address. Codes of CACHE that are not in the
  table do nothing.
- **CFC0 and CTC0** do nothing. Figure 16-1 names them, and their pages only say that they are "not valid for CP0", with no exception.
- **CP2's instructions,** which figure 16-1 names, need CU2 (6.4.12), and then do nothing. BC2's condition is false. Only CP3's are reserved instructions (1.4.5).
- **Hazards of HI and LO** (MFHI or MFLO right before a multiplication or division) do nothing. A branch right after a comparison waits, and sees its result. A change of FCR31 is seen at once.

## What is missing

- **The multiplication bug** of some of these processors. It is not known what the wrong result is. Its place is marked in the code, and it is off.
- **Low power mode** (RP in Status) is kept, and does not change the clock.
- **BE and EP in Config** are kept, and do nothing. The manual only allows a change of them right after a cold reset.
- **The CP0 bypass interlock** (4.6.9) needs an instruction that has raised an exception, and one right after it. The second one is always
  aborted, so there is nothing that could wait.
- **Writes to the processor's interrupt register** from outside (14.5) are not there. The bus gives the pins instead.
- **A recompiler.** The interpreter stays the reference for one. [The recompiler](#the-recompiler) is experimental and off by default.

## How it is tested

The tests have a small bus and a small assembler. They run every encoding of the opcode tables (figures 16-1 and 17-3) with random free fields, after a cold reset, and check that what
the tables name is no reserved instruction. They also check each group of instructions, the order of exceptions, the TLB, the caches and the
times in the table above. What they expect comes from the manual. Where that says nothing, they check what n64emu does, so that a change of a guess is
seen.

**Random programs are run again and again, cut in different ways:** in as few pieces as possible, one instruction at a time, in random pieces, with a state saved and loaded at each
cut, and without any shortcuts (`Vr4300::set_careful`, which is for tests and off otherwise). A device changes interrupts, memory and the stop at
random times. All calls to the bus with their times, and the whole state, have to be the same. Two states are only compared
after the same last stop.

`cargo run --release --example speed -p n64-vr4300` measures small loops. It shows the shape of the interpreter, and not how fast games are.

## Speed

**Where the time goes,** by `perf` and by samples of the call stack, in the first 900 to 3000 frames of games with `n64emu-dev --gpu Arc` on one computer
(the owner's, a Ryzen 9 5950X), on main at `62d744d`: the processor's own code is about 25% of all time in Super Mario 64, Banjo-Kazooie and Ocarina of
Time, 23% in Star Fox 64, 14% in Mario Kart 64 and 9% in GoldenEye 007. The RSP is about half. F-Zero X is an exception: in its start, where the core tries
the boot of several chips (about 8 s), 94% is the processor, and most of that is looking for addresses in the TLB.

**No part stands out.** Of the processor's own time, the choice of what an instruction does is 13 to 20%, the loop of `run` and `attend` 10 to 15% (the
RSP stops the processor every 8 to 12 cycles while it runs), fetching 12 to 15%, the interlock after loads 7 to 11%, and the floating point unit's arithmetic
about 1 to 5%. In a loop of integer instructions, the interpreter runs about 75 of the computer's instructions for each of the processor's, at 3.7 of them in a cycle:
the time is the bookkeeping of each instruction, and not its decoding.

**What is done:** another line of kseg0 that the instruction cache has is fetched without the slow path. What an instruction needs for the interlock is kept for its word
(at the place of its address in the cache, checked by the word, so that it is right whoever wrote the cache). The next word from the same line is fetched without a call.
The hashes of each of 900 frames are the same as before in Super Mario 64, Banjo-Kazooie, Ocarina of Time and GoldenEye 007. In Super Mario 64 and Banjo-Kazooie,
900 frames need 3% fewer of the computer's instructions and 2 to 3% fewer cycles. The loops of the example went from 253 to about 265 million instructions a second for
integers, 208 to 250 for loads and stores in kseg0, and 107 to 135 for doubles.

**What was tried, and did not help:** one table for all opcodes and SPECIAL's functions (no difference in the example), a match in the TLB without branches (6% more
of the computer's instructions in F-Zero X's start), and a quicker way for ADD, SUB and MUL on the host's floating point unit, exact by TwoSum and a fused multiply-add
(`2c626bd`, taken out again): the exact way already needs only about 5 ns for each of these, and the quicker one was no faster. Floating point arithmetic is at most 4.5% of the
instructions (Banjo-Kazooie: MUL.S 1.1%, ADD.S 0.6%, MUL.D and ADD.D 0.6% each), and 0.1 to 1.5% in the other games.

### The recompiler

**Removed on 2026-12-02.** The recompiler (`n64-vr4300-jit`) and its hooks in the interpreter were taken out of the emulator, as it never ran
faster than the interpreter (at best 56 host cycles per instruction against the interpreter's 46). Everything below is what was learned. The code
is kept in the git tag `archive/cpu-jit-m5` and the branch `part-cpu-jit2`.

**Experimental and off by default** (`--jit` in n64emu-dev, `Options::recompiler` in the core; `--jit-lockstep` compares each block with the interpreter). The owner
approved Cranelift for shipping on 2026-12-02; the recompiler becomes the default only when it is exact and faster. It is the crate `n64-vr4300-jit`, a front end of
`n64-jit` (the framework that the processor and the RSP share, which has all `unsafe` code, the code heap, the dispatcher and the code cache). The interpreter stays the
reference: compiled code does what its steps do, in the same order, and leaves for it wherever it does not.

- **What is compiled is what is in the instruction cache,** as the console also runs only that: code in kseg0, in Kernel mode with kseg0 cached and no ITS, at a
  boundary between instructions that is not a delay slot (`Vr4300::block_entry`). Everything else (other segments, TLB-mapped code, delay slots, an access that waits for
  the bus) is the interpreter's.
- **A unit** is the code of one window of 4 KB of physical memory that can be reached from where it was wanted: blocks up to a branch and its delay slot, up to another
  block's start, or up to an instruction that is not compiled, joined by direct jumps where the targets are known when compiling, with the functions that it calls in the same
  window and the places they return to. Its source is the window with the words of the lines that it uses, and a stand-in word (a COP3 opcode, which does not exist) for
  all others, so that `n64-jit` finds it again by its words. A key where one of its blocks starts gets the same source while the cache has that block's lines with the
  same words.
- **Lines are checked by their words, never by a hash.** Each line's words get a number of this recompiler's own; before compiled code runs on a line, the line is
  compared with those words and gets that number in the processor (`Vr4300::set_line_owner`). A write that changes the line's tag or words sets it to 0, and so does
  loading a state. What leaves a line (made invalid, or replaced by code at another address that has the same place in the cache) keeps its number aside with its tag and
  words, two for each line, and gets it back when the line has them again, compared word by word: code that takes turns with other code in the cache keeps its number.
  Each block compares the numbers of the lines that it fetches from when it starts, and the processor's current and next word with its own. (The prototype kept a count of
  writes per line, which after a state load started from a 32-bit hash of the line: that is gone.)
- **Guest registers stay in the processor's memory,** and the pipeline, the time and the count of instructions are written at the end of each block, so every block starts
  from memory in the same way, from an entry or from another block. What its first instruction waits for (the interlock after a load, 4.6.5, and the wait after a store to
  the data cache, 4.6.7) depends on where the run came from, so it is found when it runs; all other waits are found when compiling.
- **The limit:** a block runs only if all of its cycles end before the processor's limit, when the interpreter would next look at interrupts, the timer, the write buffer
  and the bus's stop; otherwise the unit leaves and the interpreter goes on. So compiled code never passes a point where the interpreter would have stopped. **One run
  of `n64-jit`'s dispatcher for each run of the console's:** at the processor's limit, the interpreter's step looks at everything there (`Vr4300::block_attend`) and goes
  on, as `Vr4300::run` does, and the run ends only where the processor finds that its own run ends.
- **What is compiled:** integer arithmetic, HI and LO, branches and jumps, and loads and stores of bytes to doublewords when the data cache has their line, as the
  interpreter's quick way does. Branches and delay slots fetch where the program goes from the cache's arrays, as the interpreter's fetch does when the line is there.
  **Instructions that are not compiled** (the floating point unit, LWC1 and the like, MULT to DDIVU, CP0, CACHE, LWL and the like, delay slots that are not compiled, and
  instructions whose next words were not in the cache when the unit was made) **are calls of the interpreter's own step from compiled code:** a block ends with one, and
  the next block goes on where the step left the processor, or the unit leaves for the dispatcher. A compiled instruction whose quick way cannot be taken leaves
  **before it changes anything**, at the boundary before it, with the whole state as the interpreter has it there: an overflow, a miss, an access that is not to kseg0's
  cache, a line still filling, a fetch that the cache does not have. A branch back that is taken calls the interpreter's search for loops that wait, which can pass whole
  rounds of the loop.
- **Hot code at the start:** the units that were entered are the processor's list of hot code (`Console::hot_code`, `n64emu-dev --hot FILE`), which the next run
  compiles before its first instruction; their keys find them again by their words.
- **Checked as the interpreter is:** the random programs of `n64-vr4300` with the recompiler as one more way to cut a run (whole, cycle by cycle, random cuts, and with a
  state saved and loaded into a new processor), with and without lockstep; lockstep on games; and the hashes of each frame. In lockstep, units leave for the
  interpreter at the instructions that they step, so that only compiled code is compared.

### State on 2026-12-02: milestone 1

**It is exact and slower.** Measured with `n64emu-dev --gpu Arc` on the owner's computer, with other agents building and running at the same time (so wall times are noisy;
cycles are counted):

- **Exact:** the random-program tests pass in debug and release (888,030 units entered in release). Super Mario 64 (USA) ran 900 frames in lockstep: 55,740,388 blocks
  compared with the interpreter, no difference. The hashes of each of 900 frames are the same as the reference build's (`23ec1b7`) in Super Mario 64, GoldenEye 007,
  Banjo-Kazooie and Mario Kart 64 (all USA).
- **User cycles,** Super Mario 64, 900 frames (`perf stat -e cycles:u`): reference 41.0 G, with the recompiler 144.9 G. Speed was not the aim of this milestone.
- **Counters, Super Mario 64, 900 frames:**
  - The console runs the processor 1,289 times a frame (1,097 cycles on average); the processor's own limits cut that into **15,856 runs of `n64-jit` a frame, of 88
    cycles on average**, with 2.6 units entered per run. Most runs are 32 to 127 cycles; 67,117 runs of 4,096 cycles or more.
  - Of the processor's 1,410 M cycles, 649 M ran in compiled code and 602 M in the interpreter inside `n64-jit`'s runs. Neither counts the rest: the runs while the processor waits in a loop that was found (the interpreter runs them, as the recompiler is made for the bus's own type), and the part of a block before it leaves in its middle.
  - **Exits for the interpreter, per frame:** 23,916 at instructions that are not compiled (floating point 9,407, LWC1/SWC1/LDC1/SDC1 6,763, compiled instructions whose
    next words the cache did not have when the unit was made 7,505, CACHE 764, CP0 156, MULT/DIV 110, LWL and the like 3), 5,793 slow ways (loads 3,399, stores 1,533,
    branches 767, overflows 94), and 791 delay slots that are not compiled. In all, 30,508 a frame.
  - **Units compiled during play: 7,665** (7.1 s of compiling, 26 MB of code). 3,486,615 blocks found a line with another owner (the line was filled again) and left.
- **What makes it slow, from these counters** (no profile was taken): compiling during play; half of the time still in the interpreter, mostly at floating point
  instructions and the instructions around them; runs of under 100 cycles; and lines that are filled again, which send their units back through the dispatcher.
- **Next, in order:** floating point, LWC1/SWC1, MULT/DIV compiled; fetches of words that the cache did not have when the unit was made done as the branches' are, from
  the cache's arrays; the hot list compiled at the start; then TLB-mapped code (GoldenEye).

### State on 2026-12-02: milestone 2

**Exact, still slower than the interpreter.** Same conditions as above.

- **Exact:** the random-program tests pass in debug and release; lockstep on Mario Kart 64 (USA), 900 frames: 29,657,203 blocks compared, no difference. On
  `30a9fa2`, all hashes of each of 900 frames are the reference's (`23ec1b7`) in the four games, in a first run and in a second run with the hot list. On `2ede9b5`
  (after `modern`'s new picture, the VI's own area), memory, sound and state are the reference's in every frame of the four games, and every line, the pictures too,
  is the same as that build's without the recompiler, in both runs.

- **Why the runs were short:** in Super Mario 64, of 15,856 runs a frame, 11,745 ended where a use of the bus set the processor's limit to 0, 1,855 at a write that
  was due in the write buffer, 902 at the bus's stop, 608 at other zeros (exceptions, MTC0, changes of mode) and 62 at a write put in the buffer. All of these are the
  processor's own: now its step looks at everything there and goes on, compiled blocks check the processor's limit themselves, and a run ends only where the processor
  finds that its own run ends. **582 runs a frame of 1,475 cycles on average** (the console runs the processor 602 times a frame).
- **Lines that come back to the cache keep their owners** (kept aside, two for each line): the exits for lines with another owner fell from 3.29 M to 1.38 M in 900
  frames of Mario, and to about 0.9 M with `n64-jit`'s recheck at those exits.
- **No exits for instructions that are not compiled:** they are steps of the interpreter from compiled code. Exits for the interpreter in Mario fell from 30,508 a frame to
  about 9,500: 5,300 slow ways (misses and accesses that are not to kseg0's cache: 3,100 loads, 1,100 stores, 1,000 branches whose target the cache did not have),
  2,700 blocks that did not fit before the processor's limit, and 1,300 words that were not in the cache when their unit was made.
- **The hot list:** a second run of a game compiles almost nothing during play (Mario 42 units, from 12,057; Banjo 73 from 15,267; Mario Kart 64 36 from 5,678), but
  compiles all of them at its start: about 12 to 15 s for Mario and Banjo, so a second run is not faster yet. The list of Mario is 42 to 50 MB (4 KB of words for each
  unit).
- **User cycles,** 900 frames (`perf stat -e cycles:u`), first run / second run with the hot list, on `30a9fa2`: Mario 139.7 G / 128.2 G, GoldenEye 35.0 G / 35.3 G
  (its code is mapped by the TLB, so it runs in the interpreter), Banjo 166.8 G / 149.3 G, Mario Kart 64 59.1 G / 59.9 G; the reference build `23ec1b7`: 41.3, 35.4,
  40.4 and 26.2 G. After `modern`'s n64-jit v2 (the waiting processor on the recompiler too, and the RSP's lead across the RDP's reads), on `2ede9b5`: Mario
  140.1 / 140.4, GoldenEye 35.4 / 35.0, Banjo 137.3 / 137.5, Mario Kart 64 70.7 / 58.0.
- **What it costs now, from the counters** (no profile was taken): half of the processor's cycles outside the waits still run in the interpreter, after the slow ways
  (the interpreter goes on to the next block's start) and at places where no block starts (delay slots, other segments); compiling the hot list at the start;
  and the glue of short blocks (each writes the pipeline and the time at its end).

### State on 2026-12-02: milestone 3 (the profile)

**Where the time goes** in the second run of a game (with the hot list), from `perf record -m 16 -e cycles:u --call-graph dwarf` of 900 frames on
`0aeb408`, each sample put to the part at its leaf, and the processor's to their context. Compiling the hot list at the start is left out: it took the first 18 s
of Mario's 33 s and 15 s of Banjo's 30 s. Shares of what is left:

| | Super Mario 64 | Banjo-Kazooie |
|---|---|---|
| compiled code | 17.2% | 14.6% |
| the dispatcher (and its directory) | 8.7% | 10.9% |
| the interpreter's steps from the dispatcher | 4.2% | 9.4% |
| the interpreter's steps called from compiled code | 4.7% | 5.5% |
| lines and sources (rechecks), with their hashing | 8 to 10% | 8 to 9% |
| `attend` at the processor's limit | 2.9% | 0.6% |
| the RSP / the core / the RDP and the driver | 21% / 14% / 2% | 15% / 11% / 2% |

**The interpreter's steps in runs,** per frame in Mario (Banjo): 19,709 (11,964) inside blocks where no unit starts, after a unit left in their middle; 7,819
(6,480) right after a unit left there; 15,137 (14,647) at the processor's limit, after `attend`; 5,390 (5,003) in delay slots. Each costs about 49 ns with the
dispatcher, `attend` and the directory. A recheck cost about 1 µs in Mario (it hashed the whole source of 4 KB).

**What was tried, measured and kept or not** (Mario, second run, user cycles; two runs of one build differ by up to 5%, as other programs ran at the same time):

- **Pieces of units beside the known ones** at keys inside blocks (`n64-jit`'s `entries_beside`/`build_beside`), and **no step after `attend`** where compiled
  code can start: the steps inside blocks fell from 19,709 to about 1,000 a frame, but slow ways rose from 6,200 to 8,700 a frame (more code ran compiled
  and met them), blocks that did not fit before the limit from 2,800 to 4,300, and pieces were compiled too: 151 G against 140 G. **Not kept:** each slow way still
  costs an exit, a step, `attend` and a whole block head; this needs blocks that resume after a slow way in compiled code.
- **Rechecks of only the block's lines, the source found by its words, cheap hashing:** kept; no difference could be measured (138 and 141 G against 146 and
  138 G, alternating).
- **Units of at most 96 instructions** (768 before): 131.9 and 130.5 G, and 13.9 s of compiling at the start against 15.7 to 16.1 s. Kept. Still 10,286 units of
  about 6.5 KB of machine code each, about 1.4 ms of compiling each: **the code of a block is too large,** with its stores at each end (three times, for the waits of
  its first instruction), its head that reads everything from memory, and two fetches for each branch.
- **Checked on `4d2d26a`:** the random-program tests in debug and release; lockstep on Banjo-Kazooie, 900 frames: 126,993,977 blocks compared, no difference;
  memory, sound and state of each of 900 frames the reference's (`23ec1b7`) in the four games (`NO_PICTURE=1 EXTRA_B=--jit modern/hashcmp.sh`).
- **Next:** blocks whose boundary state stays in variables, written only when the unit leaves (`Emit::end_block_by`), entered from the block before without a
  head; blocks that resume after a slow way in compiled code (a step of the interpreter and `attend` as calls); then fewer units of the same code.

### State on 2026-12-02: milestone 4 (the gate)

**Measured before any change, and after slim blocks** (Super Mario 64, second run with the hot list, 900 frames, play only; the host's clock was 4.79 GHz):

| | before | after slim blocks |
|---|---|---|
| host cycles for each guest instruction that compiled code runs itself | 59 (9.3 G for 157 M) | 56 (9.0 G for 159 M) |
| bytes of machine code for each guest instruction compiled | 591 | 560 |
| µs of compiling for each guest instruction compiled | 120 | 123 |
| the interpreter alone (`n64emu-dev` without `--jit`): host cycles for each guest instruction that it runs, its slow ways and `attend` included | 46 | 46 |

How: user cycles of the samples whose leaf is compiled code (`n64-jit`'s perf map), against the instructions that ended in compiled code itself (all
that ended in runs, less those of the interpreter's steps from the dispatcher and of calls from compiled code, which include rounds of loops that wait
that were passed). The interpreter: the processor's share of a plain run's samples (28.1% of 40.2 G), against its instructions without the rounds passed (about
247 M of 882 M). An example, `cargo run --release --example ir -p n64-vr4300-jit -- HOTFILE`, compiles the units of a hot list and prints their IR: 80
of Cranelift's instructions and 461 bytes of machine code for each guest instruction, in units of about 5 guest instructions.

**Slim blocks** (step 1): a head that reads the boundary from memory, and a body that the blocks of a unit enter with it in variables, written only on the
ways out (`Emit::end_block_by`); one end, whose cycles are known when it runs; a branch's words from the source where its targets' are known, with their lines
checked with the block's. Exact (below), but **compiled code is not cheaper per instruction than the interpreter, so step 2 was not started.** The cause, from
the counters and the IR: **units are tiny, and are entered from the dispatcher once for every 6.5 instructions** (24.4 M entries in 900 frames). A unit has
only what the cache had around its first key when it was made (about 5 instructions in the first 200 of Mario's list), so each entry pays the dispatcher, the
frame, the switch to its entry and a head, and each exit the stores of the boundary, for a few instructions; and each guest instruction is about 80 IR
instructions, a load or store of the state for each register that it uses.

**Checked** on slim blocks: the random-program tests in debug and release; lockstep on Mario Kart 64, 900 frames: 29,625,336 blocks compared, no difference;
`NO_PICTURE=1 EXTRA_B=--jit modern/hashcmp.sh` against `23ec1b7`: SAME on the four games.
