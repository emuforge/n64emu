# Where this crate is from

`n64-rdp` is a **port of paraLLEl-RDP, by Themaister** (Hans-Kristian Arntzen), with thanks. It is the Nintendo 64's RDP with
the filters of its VI, as Vulkan compute shaders.

| | |
|---|---|
| From | <https://github.com/Themaister/parallel-rdp-standalone>, commit `388d70f5835b352d841d9d9e5a08c5de01470f41` (2024-11-09). Its file `COMMIT` names `1cecd042b2619bc505c12bfdc713808386f2b54d` of the main repository |
| License | MIT, "Copyright (c) 2020 Themaister", as in every file that was ported. Its text, the same as its `LICENSE`, is in [LICENSE-MIT](LICENSE-MIT) |

## What was ported

Each of these files keeps paraLLEl-RDP's notice, and says at its top what was changed for n64emu.

| Here | From |
|---|---|
| `shaders/*.comp` and `shaders/*.h`, but for `upscale_sync.comp` and `vi_pixels.h` | its shaders: the RDP's and the VI's |
| `src/batch.rs` | `rdp_device.cpp`, `rdp_renderer.cpp` and `rdp_data_structures.hpp`: how commands become what the shaders get |
| `src/renderer.rs` | `rdp_renderer.cpp`: the order of the passes, and what each one gets |
| `src/vi.rs` | `video_interface.cpp`: the VI's passes. Registers that change from line to line are not ported |
| `src/blender_divide.bin` | the blender's table in `luts.hpp` (below) |

`luts.hpp` and `shaders/fb_formats.h` have no notice of their own there, so its `LICENSE` covers them. The other table in `luts.hpp`, for
gamma, is not used: `src/vi.rs` makes the same entries with a formula.

**The upscaling in the shaders is paraLLEl-RDP's,** and n64emu's render scale uses it. What runs it, and `shaders/upscale_sync.comp`, which keeps
the upscaled copy of RDRAM in step with the exact one, are n64emu's own.

**Not ported:** its Vulkan backend (from Granite) and its other utilities, its import of the host's memory, its tool that records commands,
the VI's cropping and scaling of the result for a screen, its noise, and the setting of its `Quirks`: they are as its defaults are (`src/batch.rs`).

**n64emu's own:** `src/lib.rs`, `src/rdp.rs` and `src/memory.rs` (the interface, and how RDRAM is shared with the GPU), `src/compile.rs`,
`src/share.rs`, `src/shaders.rs`, `src/vulkan.rs`, `shaders/upscale_sync.comp`, `shaders/vi_pixels.h`, `shaders/build.sh`, the noise function in
`shaders/noise.h`, and the tests.

## Files that are made, and how to check them

**`shaders/spv/*.spv`** are SPIR-V, compiled from the shaders beside them by `shaders/build.sh`, with `glslc --target-env=vulkan1.1 -O
-DDEBUG_ENABLE=0` and the definitions below. `spirv-val` checks each one. They are under the licenses of their sources. Of a pair, `_1` either
calculates with 8 and 16-bit numbers, for devices that can (`SMALL_TYPES`), or emulates the VI's fetch bug (`FETCH_BUG`), and `_0` does not.

| Made | From | Definitions |
|---|---|---|
| `tmem_update.spv` | `tmem_update.comp` | |
| `span_setup.spv` | `span_setup.comp` | |
| `clear_indirect_buffer.spv` | `clear_indirect_buffer.comp` | |
| `tile_binning_0.spv`, `tile_binning_1.spv` | `tile_binning_combined.comp` | `SUBGROUP=0 UBERSHADER=0 SMALL_TYPES=0` or `1` |
| `rasterizer_0.spv`, `rasterizer_1.spv` | `rasterizer.comp` | `SMALL_TYPES=0` or `1` |
| `depth_blend_0.spv`, `depth_blend_1.spv` | `depth_blend.comp` | `SUBGROUP=0 SMALL_TYPES=0` or `1` |
| `extract_vram.spv` | `extract_vram.comp` | |
| `vi_fetch_0.spv`, `vi_fetch_1.spv` | `vi_fetch.comp` | `FETCH_BUG=0` or `1` |
| `vi_divot_0.spv`, `vi_divot_1.spv` | `vi_divot.comp` | `FETCH_BUG=0` or `1` |
| `vi_scale.spv` | `vi_scale.comp` | |
| `upscale_sync.spv` | `upscale_sync.comp` | |

`shaders/spv/SUMS` has the compiler's version on its first line (shaderc 2025.2, as Debian packages it), and then POSIX `cksum` of every source,
of `build.sh` and of every result. `tests/shaders.rs` checks all of them, and **with the same version of `glslc` it compiles them again and compares
each byte.** Another version can give other bytes: then `shaders/build.sh` makes them all again, with new sums. Building the crate needs none of this.

**`src/blender_divide.bin`** is the array `blender_lut` of paraLLEl-RDP's `parallel-rdp/luts.hpp`, at the commit above: its 32,768 numbers, each
as one byte, in their order (16 divisors with 2,048 dividends each). Its SHA-256 is
`8072c219888f51694d2cd13cef8e83db02f0a41c0be3ba039415c79374634a3d`. It is kept as data.

## How it says that it was made

From its README: it "uses Angrylion-Plus as an implementation reference", and it is "not a port, and not a derived codebase of said
project. It is written from scratch by studying Angrylion-Plus and trying to understand what is going on." It "builds heavily on the knowledge (but not code)
gained from studying the reference implementation". Its overall rendering architecture is from RetroWarp, by the same author.

**That is its author's statement.** Nobody at n64emu has used or looked at Angrylion's source for this. The README does not say where its tables come from in particular.

## Other sources

- **The noise is n64emu's own,** and not paraLLEl-RDP's. It mixes numbers with the 32-bit finalizer of
  [MurmurHash3](https://github.com/aappleby/smhasher/blob/master/src/MurmurHash3.cpp), by Austin Appleby, who placed it in the public domain.
- [ash](https://github.com/ash-rs/ash) (MIT or Apache-2.0) has Vulkan's types, and finds its functions when the crate runs.

## License

n64emu's own files here are MPL-2.0 (`COPYING` of the repository). **A file that carries paraLLEl-RDP's notice is MIT as a whole,** with n64emu's changes in it.
