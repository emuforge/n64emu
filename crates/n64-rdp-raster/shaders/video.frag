#version 450
#extension GL_GOOGLE_include_directive : require
// The VI's picture from a framebuffer.
// Ported from RT64 (MIT, the RT64 contributors): shaders/VideoInterfacePS.hlsl, with the placement of docs/hw/rdp.md.
#include "noise.glsl"

layout(set = 0, binding = 0) uniform texture2D image;
layout(set = 0, binding = 3) uniform sampler linearClamp;

layout(push_constant) uniform Push {
    // The image's pixel, from its upper left corner, at the center of the picture's first one, and from one to the next.
    vec2 first;
    vec2 step_;
    // Of the framebuffer in the image, in pixels.
    vec2 used;
    vec2 size;
    uint filters;
    uint field;
} push;

layout(location = 0) out vec4 outColor;

const uint DITHER = 1u;
const uint GAMMA = 2u;

// Gamma is the square root of the 8 bits with 6 more behind them. Dither makes these random, and without gamma it adds 0 or 1.
vec3 filtered(vec3 color) {
    vec3 noise = vec3(0.0);
    if ((push.filters & DITHER) != 0u) {
        uint seed = noiseSeed(push.field, uint(gl_FragCoord.x), uint(gl_FragCoord.y));
        noise.r = noiseNext(seed);
        noise.g = noiseNext(seed);
        noise.b = noiseNext(seed);
    }
    const vec3 v = floor(color * 255.0 + 0.5);
    if ((push.filters & GAMMA) != 0u) {
        // The small part is for roots that are whole numbers.
        return floor(sqrt(v * 64.0 + floor(noise * 64.0)) + 0.001) * 2.0 / 255.0;
    }
    return (v + floor(noise * 2.0)) / 255.0;
}

void main() {
    const vec2 at = push.first + floor(gl_FragCoord.xy) * push.step_;
    vec3 color = vec3(0.0);
    // Outside of the framebuffer it is black.
    if (all(greaterThanEqual(at, vec2(0.0))) && all(lessThan(at, push.used))) {
        color = textureLod(sampler2D(image, linearClamp), clamp(at, vec2(0.5), push.used - 0.5) / push.size, 0.0).rgb;
    }
    outColor = vec4(filtered(color), 1.0);
}
