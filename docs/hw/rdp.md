# The RDP and the VI's filters

The RDP (Reality Display Processor) draws. It takes commands, loads textures into its own 4 KiB of memory (TMEM), and writes pixels and
their depth into RDRAM. The VI (Video Interface) reads a finished image from RDRAM, filters it, and shows it. Both use the ninth bits of RDRAM.

**Both are in `crates/n64-rdp`, which is a port of [paraLLEl-RDP](https://github.com/Themaister/parallel-rdp-standalone), by Themaister**
(MIT), with thanks. [Its credits](../../crates/n64-rdp/ATTRIBUTION.md) name the commit, what was ported and how its author says that it was
made. The rest of n64emu is written from scratch. The noise, the Vulkan code and the way that memory is shared are n64emu's own.

**What works now:** drawing and loads, saving them in a state, and the VI's picture, on llvmpipe and on an Arc A750.

## How a list is drawn

1. **The console gives whole commands,** when the emulated RDP takes them. `length` says how long each one is.
2. Commands that set something change a register. **The registers are the last command of each kind,** so a state does not depend on a GPU.
3. Loads and primitives are put together as a **batch**. All loads of a batch come before all that it draws, and all primitives in it draw to
   one image. So a new batch starts when the image changes, when a load could read what the batch drew, and when there is no more
   room. Only the commands decide this, and never time.
4. The GPU runs a batch as compute shaders. It works out the spans of each line, and cuts the picture into squares of 8 by 8
   pixels to find which primitives each has. Loads write TMEM. Then each primitive is shaded in its squares, and at last each pixel goes
   through its primitives in their order, with depth, blending and coverage.
5. **Before its results can be seen, the console calls `finish`.** That waits for the GPU and copies the changed pages to RDRAM.

## RDRAM is there twice

The console's RDRAM is ordinary memory, and the GPU has its own copy. The base can also share the console's memory with the GPU (host
memory import). n64emu does not, because the console could then use memory that the GPU is changing, and Rust's rules do not allow that.

- **To the GPU:** before a batch, the pages (1 KiB) that it needs and that the console changed. `write` marks them as changed.
- **From the GPU:** in `finish`, the pages that batches could write.
- `pending` has every page that commands since the last `finish` could read or write, and `pending_writes` the part that they could write. The
  console calls `finish` before it writes in the first or reads in the second. If it does not, its bytes are old or wrong, in the same way each time.

## The ninth bits

Each byte of RDRAM has a ninth bit. The RDP keeps a part of a pixel's coverage or of its depth there, and the VI uses the coverage.
[n64brew's page about RDRAM](https://n64brew.dev/wiki/RDRAM) describes the ninth bits. The processor can read them in one mode of the MI (EBus), by
[its page about the MI](https://n64brew.dev/wiki/MIPS_Interface) (both CC BY-SA 4.0).

- `ninth` gives them as one bit for each byte. The GPU has them as a number from 0 to 3 for each two bytes, and nothing is lost between the two forms.
- **Which of the two bits is the first byte's is a guess.** The base does not need to know.
- **What a write by the processor does to them is not known.** That page says, as a thing to be tested further, that they seem to become the sign of
  each byte. `write` leaves them alone, and the console decides.
- At power-on they are all 1, and TMEM is 0. That is the base's choice.

## Noise

The RDP and the VI can use noise. **How the hardware makes it is not known, so n64emu has its own function,** and its bytes are not a console's. It depends on the
pixel, on the number of the primitive since reset (in the VI, on the number of the field), and on what it is for. It is the same each time.

## The picture

`picture` makes the VI's picture from its registers, after a `finish` of its own. **It depends only on its inputs, RDRAM, the ninth bits and the state,**
and not on the picture before it. It goes through four passes: it reads the image with its coverage, filters edges or takes dither out, then
the divot filter takes out single pixels that stand out, and at last it is scaled, with gamma if that is on.

- A picture has 640 columns, and 240 rows for NTSC or 288 for PAL.
- **Interlaced, a picture has only the rows of its field,** and `Picture::field` says which ones. The console puts the fields together.
- If the VI is off or has nothing to show, the picture has no pixels.
- **Registers that a game changes from line to line are missing.** A whole picture has the registers that it was given. A game that moves or
  scales single lines this way would show them all alike.

## The same bytes each time

- Nothing depends on how long the GPU takes or when a shader was compiled. **Each shader is compiled before it is used,** and nothing else is drawn in
  its place. The first use of a new combination of modes can make the game wait for that.
- Every variable in the shaders has a value before it is used. [Tests](../../crates/n64-rdp/tests/shaders.rs) look for that in the sources and in what was
  compiled, and say what they do not see.
- Lines in a load are worked out with whole numbers, and not with floating point.

**When the color image and the depth image overlap at different addresses,** pixels use each other's bytes. Then each primitive is drawn by itself. It reads what was
there before it, and all of its color is written before its depth. **That order is a guess,** and such drawing is slow. `Rdp::overlaps` counts these primitives.
In the base, the result depends on the order in which the GPU runs. The tests with broken commands found that this was so here too, before it was changed.

**When they start at the same address and a color pixel has 8 or 32 bits,** the depth of a pixel is in the color of other pixels, which the same batch draws. In the base,
the result depends on the order in which the GPU runs here too (a test showed it in n64emu before it was changed). Now each pixel reads memory as it was before its batch,
which is what the base gives where it does not depend on that order. With 16-bit pixels, a pixel's color and depth are the same bytes, and the base has a rule for that.

Where the base has no defined result, n64emu has one. **Each of these is a guess** until it is measured on a console:

| When | What happens |
|---|---|
| a palette is on and the texture is YUV | the texels are 0 |
| a level of detail is used that the mode does not work out, such as in one-cycle mode | it is 0 |
| a load reads past the end of RDRAM | it goes on at the start |
| a load would read before its first texel | nothing is written there |
| the VI's filter reads past the right edge of its image | it reads 0 |
| copy mode with a 32-bit image (a setting that the base leaves unset) | the setting is the one that the pass for depth and blending has |
| color and depth at the same address, with 8 or 32-bit color | depth is read from memory as it was before the batch |
| the mode that looks at the next line, on the last line of a primitive with all 1,024 lines | that line is worked out as for any other primitive |

In the base, these could give different bytes on two drivers. In three of the test lists they did, and after the first row of this table was defined,
two drivers agreed there. For one of the three, it was not checked that this is the only cause.

## Limits

From the base's README:

- Chroma keying in the color combiner is missing.
- Some very unusual loads into TMEM are missing. A load that is not supported does nothing.
- In the first cycle, the combined color and alpha are 0.
- In one-cycle mode, the fraction for the level of detail is not worked out. Nor is the level of detail in copy mode.
- In two-cycle mode, the blender reads the color in memory in its first cycle too. The alpha test uses the current pixel, and not the next one. Texel 1 in the
  second cycle is texel 0 of the current pixel.

In n64emu, there is also no upscaling. There is room for it beside the exact result, as an [extra](https://github.com/emuforge/harness/blob/main/guides/commandments.md#extras).

## How it is tested

The lists are made by [the tests](../../crates/n64-rdp/tests/lists/mod.rs), and none is from a game. There are 21 kinds. A program outside this repository runs
the base on the same ones and gives checksums of RDRAM, the ninth bits and TMEM. **Agreement with the base shows only that the port is right:** what the base has
wrong has to be found on a console.

- **54 lists without noise** (three of each kind) give the same bytes as the base without any change, with the port on an Arc A750 or on llvmpipe and the
  base on llvmpipe. With both on the Arc, and the base waiting for its shaders, 52 of them are the same. The other two use a palette with a YUV texture, which
  the base does not define. With that defined as here, and with this crate's noise, the base gives the same as the port in all 63 lists on both drivers.
- All 63 lists, those with noise too, were run twice on the Arc, with an empty shader cache and then with a full one. All results were the same.
- **Pictures:** 42 pictures of 9 lists, with random registers of the VI, are the same as the base's, on llvmpipe and on the Arc.
- **Random and broken commands** ([`broken`](../../crates/n64-rdp/tests/broken/mod.rs)) come in ten kinds: mixed commands of every kind, many primitives and
  states up to each limit of a batch, primitives on all 1,024 lines and columns, loads of every kind, color and depth that overlap or start at one address, and
  pictures with random registers of the VI. Most seeds keep color and depth apart. Each seed runs in a process of its own, with a time limit, in three ways that
  have to give the same: a plain one; one that copies all of RDRAM, fills the buffers of each batch with ones first, has no robust buffer access and
  calculates with 32-bit numbers only; and one that fills them with another pattern and goes on from a saved state in a new RDP. On llvmpipe, a second process
  does the plain run on one thread, so in another order. No page outside of `pending_writes` may change.
  On 2026-12-01, 6,000 seeds passed on llvmpipe with none failing and none at the time limit of 300 s: seeds 0 to 4,999 as the generator was at
  `6f398c5`, and 5,000 to 5,999 as it is now, where most seeds share their shader states (which changed what seeds 0 to 4,999 make). In 90 % of them, color
  and depth never overlapped at different addresses. The same 5,000 earlier seeds then passed on the Arc A750, one process at a time, without a Vulkan error.
- These found two faults before they were fixed, and each has a test of its own now: the line after the last one of a primitive on all 1,024 lines was not
  worked out, and color and depth at one address with 8-bit pixels gave results that depended on the order of work. With both faults put back, the random
  commands found them in 5 of 200 seeds of the kinds that make such cases. No failure is no proof.
- Two drivers cannot show that others agree.

**Tests take a CPU device such as llvmpipe, and never the first GPU that they find.** A real GPU needs its exact name in `N64_RDP_TEST_DEVICE` for that run.
Random lists run on it only when its exact name is in `N64_RDP_RANDOM_DEVICE` too, and only seeds that passed on a CPU device first. `MESA_SHADER_CACHE_DIR` has to name a folder for the run, or no device is used:

```
MESA_SHADER_CACHE_DIR=target/shader-cache cargo test -p n64-rdp
```

Building the crate needs no shader compiler, as the compiled shaders are in the repository. `crates/n64-rdp/shaders/build.sh` makes them again with
`glslc` and checks them with `spirv-val`.

## What a device needs

Vulkan 1.1, `VK_KHR_8bit_storage`, 8-bit and 16-bit values in storage buffers, 24 storage buffers for a shader, and a queue for
compute. Calculating with such values is optional. The base needs host memory import for its fastest way, and n64emu does not.
