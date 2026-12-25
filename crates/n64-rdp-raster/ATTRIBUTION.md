# Attribution

`n64-rdp-raster` is a port of the renderer of [RT64](https://github.com/rt64/rt64), by the RT64 contributors, at
`d9817c68ffd7328cd0af383af124971489366e18`. Its license is MIT (`LICENSE-MIT`), and our own code here is MPL-2.0.

Paths of RT64 are below its `src/`, except `include/`, which is beside it.

| Here | From RT64 | What was changed |
|---|---|---|
| `src/lib.rs` | nothing | the interface is our own |
| `src/memory.rs` | nothing | which bytes of RDRAM are old is our own |
| `src/rect.rs` | `common/rt64_common.h` (`FixedRect`) | `Area` and `Ranges` are our own |
| `src/modes.rs` | `shared/rt64_other_mode.h`, `shared/rt64_color_combiner.h`, `shared/rt64_blender.h`, `shared/rt64_render_flags.h` | constants have our own names. Their values are from RT64's code and what was already known, and were then compared with n64brew.dev, "Reality Display Processor/Commands" |
| `src/triangle.rs` | `gbi/rt64_gbi_rdp.cpp` (`decodeTriangles`) | each edge stays on its own line, and ends on a quarter of a pixel if it is close to one; rows are signed 14-bit numbers; W is at least 1/65536 |
| `src/rdp.rs` | `gbi/rt64_gbi_rdp.cpp` (its low-level path), `hle/rt64_rdp.cpp`, `hle/rt64_state.cpp`, `hle/rt64_framebuffer_pair.cpp` | see below |
| `src/tmem.rs` | `hle/rt64_rdp.cpp` (the loads), `hle/rt64_rdp_tmem.cpp`, `common/rt64_tmem_hasher.h` | see below |
| `src/framebuffers.rs` | `hle/rt64_framebuffer_manager.cpp`, `hle/rt64_framebuffer.cpp` | see below |
| `src/workload.rs` | `hle/rt64_workload.h`, `hle/rt64_framebuffer_pair.h`, `hle/rt64_draw_call.h`, `shared/rt64_rdp_params.h`, `shared/rt64_rdp_tile.h`, `shared/rt64_gpu_tile.h` | only what this renderer needs |
| `src/vi.rs` | `hle/rt64_vi.cpp` | dots are placed as `docs/hw/rdp.md` describes them |
| `src/gpu/mod.rs` | `hle/rt64_workload_queue.cpp`, `render/rt64_framebuffer_renderer.cpp`, `render/rt64_render_target.cpp`, `render/rt64_texture_cache.cpp`, `hle/rt64_framebuffer_manager.cpp`, `render/rt64_vi_renderer.cpp` | one renderer, on Vulkan |
| `src/gpu/pipelines.rs` | `render/rt64_raster_shader.cpp`, `render/rt64_raster_shader_cache.cpp`, `render/rt64_shader_library.cpp` | on Vulkan |
| `src/gpu/vk.rs`, `src/gpu/external.rs`, `src/gpu/share.rs` | nothing | Vulkan and shared pictures are our own |
| `shaders/` | the file of `shaders/` that each one names | written in GLSL |
| `src/tests.rs`, `src/tests/` | nothing | the command lists are our own |

## Not ported

Display lists and microcode, compute shaders for vertices, frame interpolation, matching of draw calls, ray tracing, presets, the debugger,
texture packs, the extended commands, and the renderer at the console's own size with its writes to RDRAM, which `n64-rdp` does.

## Code that RT64 took from elsewhere

| In RT64 | It names | Here |
|---|---|---|
| `shaders/TextureSampler.hlsli`, the bilinear filter with three samples | a thread of emutalk.net (54215), no license | not copied; `shaders/sampler.glsl` has our own: the plane through the three texels around a point |
| `shaders/Random.hlsli`, random numbers | the tutorial intro-to-dxr.cwyman.org, no license | not copied; `shaders/noise.glsl` is our own, with the finalizer of MurmurHash3 (public domain, by Austin Appleby) |
| `shaders/VideoInterfacePS.hlsl`, smoothing of enlarged pixels | shadertoy.com/view/csX3RH | not ported |
| `shaders/Depth.hlsli`, depth packed in a color | a post on skytiger.wordpress.com | not ported |
| `shared/rt64_formats.h`, the formulas for converting colors | Tharo, no other license than RT64's | ported, in `shaders/formats.glsl` |

`src/tools/texture_hasher`, which has a GPL license, was not opened.

## The hardware's numbers

RT64 names many of the RDP's values with constants of `shared/rt64_f3d_defines.h`, `gbi/rt64_f3d.h` and `include/rt64_extended_gbi.h`. Their names
are those of the console's development kit. None of the three is ported, and no file here includes one or has a name from them. The last two were
not opened. Of the first, its header and seven of its definitions (alpha compare, depth source, color dither) were seen, and the rest was not
read. The header says only "RT64", and names no other origin or license. RT64's shaders for drawing, decoding and reading framebuffers include that file, directly or through
`shared/rt64_other_mode.h` and `shared/rt64_texture_decoder.h`. Ours have the values in `shaders/modes.glsl`, under our own names.

| Values | Where they come from | Checked against |
|---|---|---|
| Command numbers and the fields of each command | `gbi/rt64_gbi_rdp.cpp` | n64brew.dev, "Reality Display Processor/Commands" |
| Formats and sizes, clamp and mirror bits | `gbi/rt64_gbi_rdp.cpp`, `shared/rt64_texture_decoder.h` | the same page |
| Mode bits | `shared/rt64_other_mode.h`; the values of alpha compare and depth source from the page | the same page |
| Inputs of the combiner and the blender | `shared/rt64_color_combiner.h`, `shared/rt64_blender.h` | the same page |
| Both dither tables | `shared/rt64_formats.h` | the same page |
| VI registers | `hle/rt64_vi.cpp`; their order from `n64_rdp::ViRegisters` | n64brew.dev, "Video Interface", `docs/hw/rdp.md`, and the pictures of `n64-rdp` |
| Copy mode's alpha compare | n64brew.dev, "Reality Display Processor/Pipeline" | the pixels of `n64-rdp` |
| Noise in alpha | that alpha dither can be noise: n64brew.dev, "Reality Display Processor/Commands"; how much it is: the pixels of `n64-rdp` | the pixels of `n64-rdp` |
| The VI's gamma and its noise | that gamma is a square root, and that noise goes into the low bits: n64brew.dev, "Video Interface"; the formulas: the pictures of `n64-rdp` for each of the 256 greys | the pictures of `n64-rdp` |
| Depth in 16 bits, the tolerance of decals, the least level of detail (5 bits) | RT64's own code | nothing else |

The pages of n64brew.dev are as they were on 2026-12-24. Every value that was compared is the same there, except that the page gives the least level of
detail 8 bits.

## Where it differs

- **Memory.** RT64 hashes RDRAM to find what the processor changed. Here the console says it. Bytes that commands drew are asked of the exact RDP, and only
  when a texture needs them and no framebuffer here has them.
- **TMEM.** A palette marks all the words that it fills, and a load of 32-bit texels those in both halves. Rows of a load are left out only if later rows
  overwrite all of them. Textures that cannot be decoded as an image are read from a copy of TMEM in a buffer, and not in a texture of one dimension.
- **Textures** are found by a 64-bit hash of our own instead of XXH3.
- **Copies of framebuffers** that a part of TMEM still names are not used again for something else.
- **Copy mode** on a 16-bit image looks at the texel's own alpha bit when alpha compare is on, as the console does. RT64 compares it with the blend color's
  alpha or with noise, as in the other modes, and still does here for images of other sizes.
- **Triangles** have each edge on the line that the command gives it, as the RDP draws them. The RSP rounds slopes, so an edge ends a little
  beside its corner, and two triangles that share a corner find it from different edges. RT64 takes one of these places, which can be
  another 1/256 of an output pixel in each triangle, and then rows of pixels between them stay empty. Here an end that is within 1/32 pixel
  of a quarter of a pixel, which is what the RSP has corners in, is put there. That depends on the edge alone, so it is the same in both
  triangles. Where the ends of a triangle still differ, one or two thin triangles are added; where its edges cross before its last row, it
  ends there.
- **Tiles without an end,** whose mask is larger than TMEM, can use the copy of a framebuffer when it has every texel that is read. RT64 takes them from RDRAM.
- **Noise.** Alpha dither with noise moves the alpha for tests and for blending, as on the console; RT64 has none. Color dither with noise is for
  rectangles without depth, as in RT64, but the rectangle's own shader adds it. It is never more than what the rectangle adds to the pixel, so black stays
  black. RT64 adds and takes away noise in two more passes. On the console, noise also decides how a color is rounded to 5 bits, and here colors are not
  rounded.
- **Rectangles.** Fills are cut off at the scissor, and 8-bit images have fill colors.
- **Surfaces** keep what is in them when they grow. Rows that nothing drew come from RDRAM in one step, a fragment shader that reads the bytes.
- **Reading a framebuffer in another format** is a fragment shader, and not a compute shader.
- **Pipelines** for one state use Vulkan's specialization constants instead of changed SPIR-V. There are no linear samplers or mipmaps.
- **Depth** goes up to 1.
- **Pictures.** The VI shows the newest framebuffer that has its origin in it, with the same width and size of pixels. Rows that it lacks come from RDRAM.
- **Gamma** is a square root, with the VI's noise in the low bits when it is on. RT64 uses a power of 1/2.2, and has no noise.
