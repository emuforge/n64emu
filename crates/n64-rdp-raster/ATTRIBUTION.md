# Attribution

`n64-rdp-raster` is a port of the renderer of [RT64](https://github.com/rt64/rt64), by the RT64 contributors, at
`d9817c68ffd7328cd0af383af124971489366e18`. Its license is MIT (`LICENSE-MIT`), and our own code here is MPL-2.0.

Paths of RT64 are below its `src/`.

| Here | From RT64 | What was changed |
|---|---|---|
| `src/lib.rs` | nothing | the interface is our own |
| `src/memory.rs` | nothing | which bytes of RDRAM are old is our own |
| `src/rect.rs` | `common/rt64_common.h` (`FixedRect`) | `Area` and `Ranges` are our own |
| `src/modes.rs` | `shared/rt64_other_mode.h`, `shared/rt64_color_combiner.h`, `shared/rt64_blender.h`, `shared/rt64_render_flags.h` | constants have our own names, and the values of n64brew.dev |
| `src/triangle.rs` | `gbi/rt64_gbi_rdp.cpp` (`decodeTriangles`) | rows are signed 14-bit numbers; W is at least 1/65536 |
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
Three-sample filtering in `shaders/TextureSampler.hlsli` names a forum's thread without a license, and `shaders/Random.hlsli` a tutorial. Neither
was copied: the filter is our own (the plane through the three texels around a point), and the noise is our own, with the finalizer of MurmurHash3 (public domain,
by Austin Appleby). The formulas in `shaders/formats.glsl` for converting colors are, as RT64 says, from Tharo.

## The hardware's numbers

RT64 names the RDP's formats, modes and commands with constants of `shared/rt64_f3d_defines.h` and `gbi/rt64_f3d.h`. Neither file is ported. The
layouts of commands, the formats, sizes, mode bits, and the combiner's and the blender's inputs were compared, one by one, with n64brew.dev's page
"Reality Display Processor/Commands", as it was on 2026-12-24, and are the same. That page has both dither tables too. How depth is kept in 16 bits,
the tolerance of decals and what the renderer does with all of it are from RT64's own code.

## Where it differs

- **Memory.** RT64 hashes RDRAM to find what the processor changed. Here the console says it. Bytes that commands drew are asked of the exact RDP, and only
  when a texture needs them and no framebuffer here has them.
- **TMEM.** A palette marks all the words that it fills, and a load of 32-bit texels those in both halves. Rows of a load are left out only if later rows
  overwrite all of them. Textures that cannot be decoded as an image are read from a copy of TMEM in a buffer, and not in a texture of one dimension.
- **Textures** are found by a 64-bit hash of our own instead of XXH3.
- **Copies of framebuffers** that a part of TMEM still names are not used again for something else.
- **Rectangles.** Fills are cut off at the scissor, and 8-bit images have fill colors.
- **Surfaces** keep what is in them when they grow. Rows that nothing drew come from RDRAM in one step, a fragment shader that reads the bytes.
- **Reading a framebuffer in another format** is a fragment shader, and not a compute shader.
- **Pipelines** for one state use Vulkan's specialization constants instead of changed SPIR-V. There are no linear samplers or mipmaps.
- **Depth** goes up to 1.
- **Pictures.** The VI shows the newest framebuffer that has its origin in it, with the same width and size of pixels. Rows that it lacks come from RDRAM.
