// The RDP's formats, sizes and mode bits, with the values of n64brew.dev's page "Reality Display Processor/Commands".
// Ported in part from RT64 (MIT, the RT64 contributors): shared/rt64_other_mode.h, shared/rt64_render_flags.h.

const uint FMT_RGBA = 0u;
const uint FMT_YUV = 1u;
const uint FMT_CI = 2u;
const uint FMT_IA = 3u;
const uint FMT_I = 4u;
// No format of the RDP: a depth image.
const uint FMT_DEPTH = 7u;

const uint SIZ_4 = 0u;
const uint SIZ_8 = 1u;
const uint SIZ_16 = 2u;
const uint SIZ_32 = 3u;

const uint TILE_MIRROR = 1u;
const uint TILE_CLAMP = 2u;

// The upper word of the other modes.
const uint H_COLOR_DITHER = 3u << 6;
const uint H_COLOR_DITHER_NOISE = 2u << 6;
const uint H_ALPHA_DITHER = 3u << 4;
const uint H_ALPHA_DITHER_NOISE = 2u << 4;
const uint H_FILTER = 3u << 12;
const uint H_FILTER_POINT = 0u;
const uint H_FILTER_AVERAGE = 3u << 12;
const uint H_TLUT = 3u << 14;
const uint TLUT_RGBA16 = 2u << 14;
const uint TLUT_IA16 = 3u << 14;
const uint H_LOD = 1u << 16;
const uint H_SHARPEN = 1u << 17;
const uint H_DETAIL = 1u << 18;
const uint H_PERSPECTIVE = 1u << 19;
const uint H_CYCLE = 3u << 20;
const uint CYCLE_1 = 0u;
const uint CYCLE_2 = 1u << 20;
const uint CYCLE_COPY = 2u << 20;
const uint CYCLE_FILL = 3u << 20;

// The lower word.
const uint L_ALPHA_COMPARE = 3u;
const uint ALPHA_COMPARE_THRESHOLD = 1u;
const uint ALPHA_COMPARE_DITHER = 3u;
const uint L_PRIM_DEPTH = 1u << 2;
const uint L_DEPTH_COMPARE = 1u << 4;
const uint L_DEPTH_UPDATE = 1u << 5;
const uint L_COVERAGE = 3u << 8;
const uint COVERAGE_CLAMP = 0u;
const uint COVERAGE_WRAP = 1u << 8;
const uint COVERAGE_FULL = 2u << 8;
const uint COVERAGE_SAVE = 3u << 8;
const uint L_DEPTH_MODE = 3u << 10;
const uint DEPTH_MODE_DECAL = 3u << 10;
const uint L_COVERAGE_TIMES_ALPHA = 1u << 12;
const uint L_FORCE_BLEND = 1u << 14;

// What the renderer found out about a call (`RenderFlags` in `workload.rs`).
bool flagRect(uint f) { return (f & 1u) != 0u; }
uint flagBlendApproximation(uint f) { return (f >> 1) & 3u; }
bool flagDynamicTiles(uint f) { return (f & (1u << 3)) != 0u; }
bool flagRawTmem(uint f) { return (f & (1u << 4)) != 0u; }
uint flagCms0(uint f) { return (f >> 5) & 3u; }
uint flagCmt0(uint f) { return (f >> 7) & 3u; }
uint flagCms1(uint f) { return (f >> 9) & 3u; }
uint flagCmt1(uint f) { return (f >> 11) & 3u; }
bool flagTexture0(uint f) { return (f & (1u << 13)) != 0u; }
bool flagTexture1(uint f) { return (f & (1u << 14)) != 0u; }
uint flagSampler0(uint f) { return (f >> 15) & 15u; }
uint flagSampler1(uint f) { return (f >> 19) & 15u; }
bool flagUpscale2D(uint f) { return (f & (1u << 23)) != 0u; }
bool flagDeepColor(uint f) { return (f & (1u << 24)) != 0u; }
bool flagAlphaBit(uint f) { return (f & (1u << 25)) != 0u; }

const uint SAMPLER_NONE = 0u;

// Coverage is in eighths of a pixel, in the last steps of the alpha channel.
float coverageRange(bool deepColor) { return deepColor ? 65535.0 : 255.0; }
