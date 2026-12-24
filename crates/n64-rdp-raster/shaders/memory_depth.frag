#version 450
#extension GL_GOOGLE_include_directive : require
// RDRAM into a depth image.
#include "modes.glsl"
#include "formats.glsl"
#include "memory.glsl"

void main() {
    uint bits;
    if (!pixelBits(bits)) {
        discard;
    }
    gl_FragDepth = bitsToDepth(bits);
}
