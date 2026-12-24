# Attribution

**n64emu is our own implementation, written from public documentation and tests,** and not a port of an emulator.
**Four parts are ported,** each in a crate of its own, and named below. Our code is MPL-2.0 (`COPYING`). It is not
called a clean room: AI agents write it with a person, and what they learned in their training cannot be ruled out.
[How it was made](docs/how-it-was-made.md) says how, and [the harness](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md)
has the general rules.

It rests on the research of many people. They have no part in n64emu: please report its problems here, and not to them.
If somebody is missing or something is wrong, please say so: that comes first.

## The people whose research it rests on

- **The writers of [n64brew.dev](https://n64brew.dev).** Nearly every part of the console that is ours rests on its pages:
  the memory map, RDRAM and the RDRAM Interface, the MIPS Interface, the Parallel, Serial, Audio and Video Interfaces, the RDP's
  and the RSP's interfaces, PIF-NUS, CIC-NUS, the Joybus Protocol, Flash, the ROM Header, the Controller Pak and the Rumble Pak. Their
  measurements of how long the memory takes, on a console, are the first numbers that n64emu's model of time was fitted to. The pages
  do not name their authors, so we thank everybody who wrote them.
- **NEC,** for the public user's manual of the VR4300, which the processor and its floating point unit are written from, and for the
  data book of its RDRAM chip, which the memory's times come from.
- **Hans-Kristian Arntzen (Themaister),** for paraLLEl-RDP, and **Near, Giovanni Bajo, invertego** and the other authors of ares, for
  its RSP, **the RT64 contributors,** for RT64's renderer, and **X-Scale,** for the 6105's answer to a challenge: the four ported parts, below.
- **Giovanni Bajo and thekovic,** for libdragon's own boot code, which told us what a game's boot code finds at its start.
- **The makers of SummerCart64,** whose flashcart and its documentation let our measurement programs run on a console.

## Not used

- The source of any other emulator of this console, but for the four ported parts.
- Leaked or confidential documents, with the console maker's development kits and manuals among them, and libultra.
- Dumps, disassemblies and decompilations of the PIF's boot program, the security chips, the cartridges' boot code and games.
- Where a page of n64brew rests on one of these, or on libultra or a manual of the console maker, that part is not used. The
  [hardware pages](docs/hw/README.md) say which parts, page by page.

## What is ported

| Crate | From | License | Commit | What |
|---|---|---|---|---|
| `crates/n64-rdp` | [paraLLEl-RDP](https://github.com/Themaister/parallel-rdp-standalone), by Hans-Kristian Arntzen (Themaister) | MIT | `388d70f5835b352d841d9d9e5a08c5de01470f41` of its standalone version | the RDP and the VI's filters, with their shaders. Its noise, its Vulkan code, its upscaling beside the exact picture and the pictures that it shares are our own. [Its credits](crates/n64-rdp/ATTRIBUTION.md) name the files, the license and what was changed |
| `crates/n64-rdp-raster` | [RT64](https://github.com/rt64/rt64), by the RT64 contributors | MIT | `d9817c68ffd7328cd0af383af124971489366e18` | the renderer behind the RDP mode Fast (HLE), with its shaders: framebuffers, TMEM and textures, the combiner and the blender on the GPU's triangle hardware. It only makes pictures. Its microcodes, its frame interpolation and its texture packs are not ported. [Its credits](crates/n64-rdp-raster/ATTRIBUTION.md) have the details |
| `crates/n64-rsp` | the RSP of [ares](https://github.com/ares-emulator/ares), by Near, Giovanni Bajo, invertego and others | ISC (the crate is `MPL-2.0 AND ISC`) | `1875ec6ec4942e162b1ac84ed482dc8d960ed69f` | the RSP's interpreter, its timing, DMA and registers. Its interface, what it finds ahead and how it passes its waits are our own. [Its credits](crates/n64-rsp/ATTRIBUTION.md) name everyone, the files and the license |
| `crates/n64-cic-6105` | [X-Scale's algorithm](https://github.com/mupen64plus/mupen64plus-core/blob/43206c936f7453047140b33c0d143882d7f07c05/src/memory/n64_cic_nus_6105.c) for the 6105, by X-Scale (2011), as published in mupen64plus-core | BSD-2-Clause (the crate is `MPL-2.0 AND BSD-2-Clause`) | `43206c936f7453047140b33c0d143882d7f07c05` of mupen64plus-core: only `src/memory/n64_cic_nus_6105.c` and `.h`, X-Scale's own files with only X-Scale's notice | the 6105's and 7105's answer to a challenge. Its interface and how the 15 bytes become nibbles are our own. X-Scale states that it was found only from recorded challenges and answers, from Jet Force Gemini and Banjo-Tooie. [Its credits](crates/n64-cic-6105/ATTRIBUTION.md) name everyone and the guesses |
| `crates/n64-rsp-jit` | the same port of ares's RSP | ISC (the crate is `MPL-2.0 AND ISC`) | as above | the RSP's recompiler. Its design is our own, and ares's recompiler is not ported. What each instruction does is written again as Cranelift's code from `n64-rsp`'s port, so ares's notice is kept. [Its credits](crates/n64-rsp-jit/ATTRIBUTION.md) have the details |

Those who port one of them write no code outside it, and those who write the rest read only the ported crates' public interface, README and
credits.

## Documents and tests

| What | By | Used for |
|---|---|---|
| VR4300, VR4305, VR4310 64-Bit Microprocessor User's Manual, U10504EJ7V0UM00 (7th edition) | NEC | the processor, with its floating point unit |
| Data book of 1995, the uPD488170L (pages 298 and 299) | NEC | how long an access of RDRAM takes |
| [n64brew.dev](https://n64brew.dev), the pages that the [hardware pages](docs/hw/README.md) name (CC BY-SA 4.0). Only facts were taken, and no text, table or code | its writers | the memory map, RDRAM, the RCP's interfaces, the cartridge, the joybus, the PIF, the security chips and the paks |
| US patent 6,331,856, Appendix A | its inventors | the formats of the few RDP commands that the model of time looks at, checked against tests, as it has errors |
| libdragon's IPL3 (`boot/`), at `f26e1c16145e4d6ad7e391e1306513d684083c02` (Unlicense) | Giovanni Bajo, and for `cleanup.c` thekovic | facts only: where its boot code starts, and which registers hold the boot flags and the seed. No code is used. libdragon does not say where these facts come from. Our measurement programs boot with its prebuilt IPL3, which is not in this repository |
| SummerCart64's documentation, at `a1e7996d2cbe` | its makers | how our measurement programs are sent to a console and send their results back over USB |
| "N64 save methods", a public list of what each game saves to (2014, updated 2020) | Aaron Wilcott, who credits Elitendo for much of it | which chip a commercial game saves to (`crates/n64-cart/data/save-types.tsv`): facts only, keyed by game code. The list's text is not in this repository |
| ipl3hasher-new (`c3e90848`, no license) and n64crc (GPL-2.0 or later, from n64dev.org) | ipl3hasher-new: the authors of its repository (Polprzewodnikowy's); n64crc: Parasyte, with an addition by spinout | run from outside this repository, never part of it: they made the signature of our reset dump and the check code of our entry dump ([Development](docs/development.md#the-reset-dump-and-the-entry-dump)). No code of them is used |
| Test programs: nemu64-test, snapper64, N64-CPU-Tests, rsp_inval_instrs, SaveTest-N64, RDP-Timing-Tests and libdragon's tests | their authors, as [Development](docs/development.md#test-programs) names them with their licenses | run as closed boxes, when their licenses allow. No rule of n64emu comes from their source |

## Crates that it is built with

`cargo deny check` checks that the license of each is allowed (`deny.toml`). These matter the most:

| Crate | By | License | Used for |
|---|---|---|---|
| [forge](https://github.com/emuforge/forge) (`forge-app`, `forge-sweep`, `forge-state`, `forge-jit-memory`, `forge-libretro`) | emuforge | MPL-2.0. `forge-libretro` has libretro's types and numbers from `libretro.h` (MIT, the RetroArch team) | the app, the lab, how state is saved, the memory that the recompiler's code runs from, and the libretro core |
| [Cranelift](https://github.com/bytecodealliance/wasmtime) (`cranelift-codegen`, `cranelift-frontend`, `cranelift-native`), 0.128.4 | the Cranelift Project Developers, of the Bytecode Alliance | Apache-2.0 WITH LLVM-exception | machine code for the RSP's recompiler, in `n64-jit` |
| [ash](https://github.com/ash-rs/ash) | Maik Klein, Benjamin Saunders, Marijn Suijten and others | MIT or Apache-2.0 | Vulkan, for the RDP |

## Shipped beside the binary

| What | Where | License |
|---|---|---|
| [MoltenVK](https://github.com/KhronosGroup/MoltenVK) (Vulkan on Metal), Homebrew's build | `n64emu.app/Contents/Frameworks` in the macOS app, its license in `Contents/Resources/licenses` | Apache-2.0 |
