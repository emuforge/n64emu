// Pixels of a framebuffer as they are in RDRAM: a mask with a bit for each pixel, or none, and then the bytes.
// Ported from RT64 (MIT, the RT64 contributors): shaders/FbCommon.hlsli, FbReadAnyFullCS.hlsl and FbChangesDraw*PS.hlsl, as one step.

layout(set = 0, binding = 1, std430) readonly buffer Bytes { uint words[]; };

layout(push_constant) uniform Push {
    // Of the framebuffer, at the console's size.
    uint width;
    uint firstRow;
    uint fmt;
    uint siz;
    uint scale;
    // Where the mask and the bytes start, in words. Without a mask, it is `NO_MASK`.
    uint mask;
    uint bytes;
} push;

const uint NO_MASK = 0xFFFFFFFFu;

uint byteAt(uint i) { return (words[push.bytes + (i >> 2)] >> ((i & 3u) * 8u)) & 255u; }

// The pixel's bits, or nothing where it did not change.
bool pixelBits(out uint bits) {
    const uvec2 at = uvec2(gl_FragCoord.xy) / push.scale - uvec2(0u, push.firstRow);
    const uint i = at.y * push.width + at.x;
    bits = 0u;
    if (push.mask != NO_MASK && ((words[push.mask + (i >> 5)] >> (i & 31u)) & 1u) == 0u) {
        return false;
    }
    switch (push.siz) {
    case SIZ_8: bits = byteAt(i); break;
    case SIZ_16: bits = (byteAt(i * 2u) << 8) | byteAt(i * 2u + 1u); break;
    case SIZ_32: bits = (byteAt(i * 4u) << 24) | (byteAt(i * 4u + 1u) << 16) | (byteAt(i * 4u + 2u) << 8) | byteAt(i * 4u + 3u); break;
    default: break;
    }
    return true;
}
