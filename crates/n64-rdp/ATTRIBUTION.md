# Where this crate is from

`n64-rdp` is a **port of paraLLEl-RDP, by Themaister** (Hans-Kristian Arntzen), with thanks. It is the Nintendo 64's RDP with
the filters of its VI, as Vulkan compute shaders.

| | |
|---|---|
| From | <https://github.com/Themaister/parallel-rdp-standalone>, commit `388d70f5835b352d841d9d9e5a08c5de01470f41` (2024-11-09). Its file `COMMIT` names `1cecd042b2619bc505c12bfdc713808386f2b54d` of the main repository |
| License | MIT, Copyright (c) 2020 Themaister (some files 2021). Its text is in [LICENSE-MIT](LICENSE-MIT) |
| Ported | `shaders/`: the RDP's shaders, as GLSL. `src/batch.rs`: from `rdp_device.cpp`, `rdp_renderer.cpp` and `rdp_data_structures.hpp`. `src/renderer.rs`: the order of the passes and what each one gets, from `rdp_renderer.cpp`. `src/blender_divide.bin`: the blender's table, from `luts.hpp` |
| Not ported | its Vulkan backend (from Granite), its other utilities, its upscaling, its tool that records commands, and its own noise. The VI's filters are ported too, but for its registers that change by line, and their pictures were compared with the original on llvmpipe only |

Each shader that comes from it keeps its notice, and says what was changed. `shaders/fb_formats.h` and `luts.hpp` have no notice of their own there, so
its LICENSE covers them. `shaders/vi_pixels.h` and `shaders/build.sh` are n64emu's own.

## How it says that it was made

From its README: it "uses Angrylion-Plus as an implementation reference", and it is "not a port, and not a derived codebase of said
project. It is written from scratch by studying Angrylion-Plus and trying to understand what is going on." It "builds heavily on the knowledge (but not code)
gained from studying the reference implementation". Its overall rendering architecture is from RetroWarp, by the same author.

**That is its author's statement.** Nobody at n64emu has used or looked at Angrylion's source for this. The README does not say where its tables come from in particular.

## Other sources

- **The noise is n64emu's own,** and not the base's. It mixes numbers with the 32-bit finalizer of
  [MurmurHash3](https://github.com/aappleby/smhasher/blob/master/src/MurmurHash3.cpp), by Austin Appleby, who placed it in the public domain.
- [ash](https://github.com/ash-rs/ash) (MIT or Apache-2.0) has Vulkan's types, and finds its functions when the crate runs.

## License

n64emu's own code here is MPL-2.0 (`COPYING` of the repository), and what was ported is MIT.
