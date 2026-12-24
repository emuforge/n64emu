#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_samplerless_texture_functions : require
// A copy of a framebuffer that a tile reads in another format.
// Ported from RT64 (MIT, the RT64 contributors): shaders/FbReinterpretCS.hlsl.
#include "modes.glsl"
#include "formats.glsl"
#include "noise.glsl"

layout(set = 0, binding = 0) uniform texture2D source;
layout(set = 0, binding = 1, std430) readonly buffer TmemCopies { uint tmemCopies[]; };

layout(push_constant) uniform Push {
    uvec2 ditherOffset;
    float sampleScale;
    uint sourceSiz;
    uint sourceFmt;
    uint siz;
    uint fmt;
    // 0 without a palette.
    uint tlut;
    uint ditherPattern;
    uint ditherSeed;
    uint deepColor;
    uint copy;
} push;

layout(location = 0) out vec4 outColor;

uint tmemByte(uint address) { return (tmemCopies[push.copy * 1024u + (address >> 2)] >> ((address & 3u) * 8u)) & 255u; }

// One byte of a 16-bit pixel is the index of a color.
vec4 rgba16ToCi8(vec4 color, uvec2 from, uvec2 at) {
    const uvec2 dither = from + push.ditherOffset;
    const uint value = ditherValue(push.ditherPattern, dither, noiseSeed(push.ditherSeed, dither.y, dither.x));
    const uint bits = colorToRgba16(color, value, push.deepColor != 0u);
    const uint index = (bits >> (8u * (1u - (at.x & 1u)))) & 255u;
    const uint entry = 0x800u + (index << 3);
    const uint paletteColor = (tmemByte(entry) << 8) | tmemByte(entry + 1u);
    switch (push.tlut) {
    case TLUT_RGBA16: return rgba16ToColor(paletteColor);
    case TLUT_IA16: return ia16ToColor(paletteColor);
    default: return vec4(0.0, 0.0, 0.0, 1.0);
    }
}

// The bytes of a 16-bit pixel are intensity and alpha. It keeps more of the color's precision than the console does.
vec4 rgba16ToIa16(vec4 color) {
    const uvec4 c = uvec4(roundEven(clamp(color * 1023.0, 0.0, 1023.0)));
    const uint bits = (c.r << 22) | (c.g << 12) | (c.b << 2) | (c.a > 0u ? 3u : 0u);
    return vec4(vec3(float(bits >> 16) / 65535.0), float(bits & 0xFFFFu) / 65535.0);
}

void main() {
    const uvec2 at = uvec2(gl_FragCoord.xy);
    const uvec2 from = uvec2(uint(floor(float(at.x) * push.sampleScale)), at.y);
    const vec4 color = texelFetch(source, ivec2(from), 0);
    const bool from16 = push.sourceFmt == FMT_RGBA && push.sourceSiz == SIZ_16;
    // An 8-bit image has red in even columns and green in odd ones.
    const uint value = toU8((from.x & 1u) != 0u ? color.g : color.r);
    if (from16 && push.siz == SIZ_8 && push.tlut != 0u) {
        outColor = rgba16ToCi8(color, from, at);
    } else if (push.sourceSiz == SIZ_8 && push.siz == SIZ_8 && (push.fmt == FMT_CI || push.fmt == FMT_I)) {
        outColor = i8ToColor(value);
    } else if (push.sourceSiz == SIZ_8 && push.siz == SIZ_8 && push.fmt == FMT_IA) {
        outColor = ia8ToColor(value);
    } else if (from16 && push.fmt == FMT_IA && push.siz == SIZ_16) {
        outColor = rgba16ToIa16(color);
    } else {
        outColor = color;
    }
}
