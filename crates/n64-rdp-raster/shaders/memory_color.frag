#version 450
#extension GL_GOOGLE_include_directive : require
// RDRAM into a color image.
#include "modes.glsl"
#include "formats.glsl"
#include "memory.glsl"

layout(location = 0) out vec4 outColor;

void main() {
    uint bits;
    if (!pixelBits(bits)) {
        discard;
    }
    switch (push.siz) {
    case SIZ_8: outColor = i8ToColor(bits); break;
    case SIZ_16: outColor = rgba16ToColor(bits); break;
    case SIZ_32: outColor = rgba32ToColor(bits); break;
    default: outColor = vec4(0.0); break;
    }
}
