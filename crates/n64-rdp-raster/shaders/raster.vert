#version 450
#extension GL_GOOGLE_include_directive : require
// Triangles and rectangles.
// Ported from RT64 (MIT, the RT64 contributors): shaders/RasterVS.hlsl.
#include "modes.glsl"
#include "raster.glsl"

layout(location = 0) in vec4 inPosition;
layout(location = 1) in vec2 inTexel;
layout(location = 2) in vec4 inColor;
layout(location = 0) out vec2 outTexel;
layout(location = 1) out vec4 outColor;

void main() {
    vec4 position = inPosition;
    // A rectangle has its corners at -1 and 1, and a triangle has the framebuffer's coordinates.
    if (!flagRect(FLAGS)) {
        position.xy -= push.resolution / 2.0;
        position.xy /= vec2(push.resolution.x / 2.0, push.resolution.y / -2.0);
        position.xyz *= position.w;
    }
    position.xy = position.xy * push.screenScale + push.screenOffset * position.w;
    if ((MODES_HIGH & H_CYCLE) != CYCLE_COPY && (MODES_LOW & L_PRIM_DEPTH) != 0u) {
        position.z = colors[push.call].primDepth.x * position.w;
    }
    // Vulkan's Y goes down.
    gl_Position = vec4(position.x, -position.y, position.zw);
    outTexel = inTexel;
    outColor = inColor;
}
