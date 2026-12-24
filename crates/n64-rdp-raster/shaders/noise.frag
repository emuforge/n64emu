#version 450
#extension GL_GOOGLE_include_directive : require
// The noise that the RDP's dither adds to a rectangle, in two passes: one adds, and one takes away.
// Ported from RT64 (MIT, the RT64 contributors): shaders/PostBlendDitherNoisePS.hlsl.
#include "modes.glsl"
#include "noise.glsl"
#include "raster.glsl"

layout(constant_id = 0) const uint SUBTRACT = 0u;
layout(location = 0) out vec4 outColor;

void main() {
    const uvec2 pixel = uvec2(gl_FragCoord.xy);
    uint seed = noiseSeed(push.frame, push.call, (pixel.y << 16) | pixel.x);
    const float range = 7.0 / 255.0;
    vec3 noise;
    noise.r = noiseNext(seed) * range;
    noise.g = noiseNext(seed) * range;
    noise.b = noiseNext(seed) * range;
    noise -= range / 2.0;
    outColor = vec4(max(SUBTRACT != 0u ? -noise : noise, vec3(0.0)), 0.0);
}
