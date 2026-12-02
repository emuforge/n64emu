# Attribution: n64-rsp

**The RSP in this crate is a port, and so a derived work, of the RSP of ares.** Its authors did the research that
it rests on. They have no part in n64emu: please report its problems here, and not to them.

- **Project:** ares, <https://github.com/ares-emulator/ares>
- **Authors:** "ares team, Near et al". The history of its RSP's folder names **Near,** who wrote the first version,
  **Giovanni Bajo,** who corrected most of the instructions' corner cases, the registers and the DMA, and **invertego,** who wrote the
  timing and corrected more. It also names Luke Usher, remutro, Adrian Siekierka, Dragorn421, Roger Sanders, kev4cards and tykkiman.
- **License:** ISC, "Copyright (c) 2004-2025 ares team, Near et al". The whole text is in [LICENSE-ISC](LICENSE-ISC), and at the
  top of each file with code from ares. What we changed is MPL-2.0. The crate is `MPL-2.0 AND ISC`.
- **Commit:** `1875ec6ec4942e162b1ac84ed482dc8d960ed69f`
- **What is ported:** the interpreter of the RSP, from these files of `ares/n64/rsp/`:

| Ours, in `src/` | From |
|---|---|
| `decode.rs` | `decoder.cpp`, `interpreter.cpp`, `rsp.hpp` |
| `execute.rs` | `interpreter.cpp`, `interpreter-ipu.cpp`, `interpreter-vpu.cpp` |
| `vector.rs`, `transfer.rs` | `interpreter-vpu.cpp`, `rsp.hpp` |
| `divide.rs` | `interpreter-vpu.cpp`, and the formulas for its tables from `rsp.cpp` |
| `pipeline.rs` | `rsp.hpp` |
| `run.rs` | `rsp.cpp`, `rsp.hpp` |
| `dma.rs` | `dma.cpp`, `io.cpp`, `rsp.hpp` |
| `registers.rs` | `io.cpp`, `interpreter-scc.cpp`, `interpreter-ipu.cpp`, `rsp.hpp` |
| `rsp.rs` | `rsp.hpp`, `rsp.cpp`, `serialization.cpp` |

**Our own** (MPL-2.0): `lib.rs` (the interface), `cache.rs` (what is found ahead from a program), `block.rs` (steps found once and run
again), `wait.rs` (loops that wait are passed), `mark.rs` (a cheap way back), `recompile.rs` (what a recompiler gets), `count.rs` (counts
for developers), `state.rs` (savestates), the tests in `tests/` and `examples/speed.rs`. Ported files that have parts of our own say so
in their headers.

**Not ported:** the recompiler, the debugger, the disassembler, and emux, which is for debugging in emulators. Of ares, only its
`LICENSE`, the messages of its history (below) and these files of `ares/n64/rsp/` were read: the ones above, the start of `emux.cpp`,
and `recompiler.cpp` for its design.

n64emu's recompiler for the RSP, [`n64-rsp-jit`](../n64-rsp-jit/ATTRIBUTION.md), is our own, and not a port of ares's. What each
instruction does in it is written again from this crate, so it has ares's notice too. Some of its ideas are also in ares's recompiler,
which was read for its design and of which no code was used.

## What ares's history says about its sources

These are its authors' statements. We did not check them. Thank you to everyone who is named.

- Many corrections to the instructions, the registers and the DMA were made with the test program n64-systemtest, and one
  after a test on a console.
- What the opcodes without an instruction among the SPECIAL ones do is from [Sauraen's research](https://github.com/sauraen/rsp_inval_instrs).
- The timing was tested on a console with random programs.
- None of the ported files, and none of the messages that were searched, names another emulator, a dump, a development kit or a manual as a source. The tables for the divisions are made by formulas,
  and are not data in its source. Nothing says who found these.

## Not from ares

- That a word is written whole, also for a store of one or two bytes, and what lies where: the page `Memory_map` of
  [n64brew.dev](https://n64brew.dev) (CC BY-SA 4.0), of which only facts were used. ares's RSP agrees.
