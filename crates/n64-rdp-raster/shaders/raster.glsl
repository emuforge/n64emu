// What the vertex and the fragment shader of a draw share.
// Ported from RT64 (MIT, the RT64 contributors): shaders/FbRendererCommon.hlsli, shaders/RenderParams*.hlsli and the shared structures.

struct Call {
    uint combineLow;
    uint combineHigh;
    uint modesLow;
    uint modesHigh;
    uint flags;
    uint firstTile;
    uint tileCount;
    uint pad;
};

struct Colors {
    vec4 prim;
    vec4 env;
    vec4 fog;
    vec4 blend;
    // With K4 and K5 in the last places.
    vec4 keyCenter;
    vec4 keyScale;
    vec2 primLod;
    vec2 primDepth;
};

layout(set = 0, binding = 0, std430) readonly buffer Calls { Call calls[]; };
layout(set = 0, binding = 1, std430) readonly buffer AllColors { Colors colors[]; };

layout(push_constant) uniform Push {
    vec2 screenScale;
    vec2 screenOffset;
    // Of the framebuffer, at the console's size.
    vec2 resolution;
    float scale;
    uint call;
    uint frame;
} push;

#ifdef SPECIALIZED
layout(constant_id = 0) const uint SPEC_MODES_LOW = 0u;
layout(constant_id = 1) const uint SPEC_MODES_HIGH = 0u;
layout(constant_id = 2) const uint SPEC_COMBINE_LOW = 0u;
layout(constant_id = 3) const uint SPEC_COMBINE_HIGH = 0u;
layout(constant_id = 4) const uint SPEC_FLAGS = 0u;
#define MODES_LOW SPEC_MODES_LOW
#define MODES_HIGH SPEC_MODES_HIGH
#define COMBINE_LOW SPEC_COMBINE_LOW
#define COMBINE_HIGH SPEC_COMBINE_HIGH
#define FLAGS SPEC_FLAGS
#else
#define MODES_LOW calls[push.call].modesLow
#define MODES_HIGH calls[push.call].modesHigh
#define COMBINE_LOW calls[push.call].combineLow
#define COMBINE_HIGH calls[push.call].combineHigh
#define FLAGS calls[push.call].flags
#endif
