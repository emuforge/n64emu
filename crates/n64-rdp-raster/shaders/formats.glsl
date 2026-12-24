// Pixels as numbers, and back.
// Ported from RT64 (MIT, the RT64 contributors): shared/rt64_formats.h, whose color conversion formulas are from Tharo, and shaders/Depth.hlsli.

const uint DITHER_BAYER[16] = uint[](0u, 4u, 1u, 5u, 4u, 0u, 5u, 1u, 3u, 7u, 2u, 6u, 7u, 3u, 6u, 2u);
const uint DITHER_MAGIC[16] = uint[](0u, 6u, 1u, 7u, 4u, 2u, 5u, 3u, 3u, 5u, 2u, 4u, 7u, 1u, 6u, 0u);

uint ditherValue(uint pattern, uvec2 at, uint noise) {
    const uint i = ((at.y & 3u) << 2) + (at.x & 3u);
    switch (pattern) {
    case 0u: return DITHER_MAGIC[i];
    case 1u: return DITHER_BAYER[i];
    case 2u: return noise & 7u;
    default: return 0u;
    }
}

vec4 i4ToColor(uint v) { return vec4(float((v << 4) | v) / 255.0); }

vec4 ia4ToColor(uint v) {
    uint i = v & 14u;
    i = (i << 4) | (i << 1) | (i >> 2);
    return vec4(vec3(float(i) / 255.0), (v & 1u) != 0u ? 1.0 : 0.0);
}

vec4 i8ToColor(uint v) { return vec4(float(v) / 255.0); }

vec4 ia8ToColor(uint v) {
    const uint i = (v >> 4) & 15u;
    const uint a = v & 15u;
    return vec4(vec3(float((i << 4) | i) / 255.0), float((a << 4) | a) / 255.0);
}

vec4 ia16ToColor(uint v) { return vec4(vec3(float((v >> 8) & 255u) / 255.0), float(v & 255u) / 255.0); }

vec4 rgba16ToColor(uint v) {
    const uvec3 c = uvec3(v >> 11, v >> 6, v >> 1) & 31u;
    return vec4(vec3((c << 3) | (c >> 2)) / 255.0, (v & 1u) != 0u ? 1.0 : 0.0);
}

vec4 rgba32ToColor(uint v) { return vec4(uvec4(v >> 24, v >> 16, v >> 8, v) & 255u) / 255.0; }

uint toU8(float v) { return uint(roundEven(clamp(v, 0.0, 1.0) * 255.0)); }

// The alpha bit is the top bit of the coverage.
uint colorToRgba16(vec4 color, uint dither, bool deepColor) {
    uvec3 c = uvec3(toU8(color.r), toU8(color.g), toU8(color.b));
    c = min(c + dither, uvec3(255u)) >> 3;
    const uint coverage = uint(roundEven(color.a * coverageRange(deepColor))) % 8u;
    return (c.r << 11) | (c.g << 6) | (c.b << 1) | ((coverage >> 2) & 1u);
}

// Depth is a 15.3 fixed-point number, kept in memory as a 3-bit exponent and an 11-bit mantissa.
const float DEPTH_RANGE = 32768.0 * 8.0 - 1.0;

uint depthToFixed(float z) { return uint(roundEven(z * DEPTH_RANGE)); }

uint depthExponent(uint z) { return uint(clamp(31 - findMSB(~(z << 14)), 0, 7)); }

uint depthToBits(float z) {
    const uint v = depthToFixed(z);
    const uint exponent = depthExponent(v);
    const uint mantissa = v >> (6u - min(6u, exponent));
    return (exponent << 13) | ((mantissa << 2) & 0x1FFCu);
}

float bitsToDepth(uint v) {
    const uint exponent = (v & 0xE000u) >> 13;
    const uint mantissa = (v & 0x1FFCu) >> 2;
    const uint bias = 0x40000u - (0x40000u >> exponent);
    return float((mantissa << (6u - min(6u, exponent))) + bias) / DEPTH_RANGE;
}

// How far apart two depths may be and still be one surface.
float coplanarTolerance(float z) {
    return 0.0005 / exp2(float(min(depthExponent(depthToFixed(z)), 3u)));
}
