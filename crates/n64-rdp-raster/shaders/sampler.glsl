// Texture sampling as the RDP does it: shift, tile offset, clamp, mirror, mask, and the filter with three samples.
// Ported from RT64 (MIT, the RT64 contributors): shaders/TextureSampler.hlsli and shaders/Math.hlsli, without its filter with three samples,
// which came from elsewhere. The one here is our own: the plane through the three texels around a point.

struct Tile {
    uint fmt;
    uint siz;
    uint stride;
    uint address;
    uint palette;
    // The size of the mask in texels, or 0.
    int masks;
    int maskt;
    uint cms;
    uint cmt;
    uint sampler_;
    vec2 shift;
    vec2 upperLeft;
    vec2 lowerRight;
};

struct Source {
    vec2 upperLeftScale;
    vec2 scale;
    uvec2 texelShift;
    uvec2 texelMask;
    vec2 size;
    uint index;
    uint flags;
};

const uint SOURCE_ALPHA_IS_COVERAGE = 1u;
const uint SOURCE_HIGH_RESOLUTION = 2u;
const uint SOURCE_RAW_TMEM = 4u;

layout(set = 0, binding = 2, std430) readonly buffer Tiles { Tile tiles[]; };
layout(set = 0, binding = 3, std430) readonly buffer Sources { Source sources[]; };
layout(set = 0, binding = 4, std430) readonly buffer TmemCopies { uint tmemCopies[]; };
layout(set = 0, binding = 5) uniform sampler wrapWrap;
layout(set = 0, binding = 6) uniform sampler wrapMirror;
layout(set = 0, binding = 7) uniform sampler wrapClamp;
layout(set = 0, binding = 8) uniform sampler mirrorWrap;
layout(set = 0, binding = 9) uniform sampler mirrorMirror;
layout(set = 0, binding = 10) uniform sampler mirrorClamp;
layout(set = 0, binding = 11) uniform sampler clampWrap;
layout(set = 0, binding = 12) uniform sampler clampMirror;
layout(set = 0, binding = 13) uniform sampler clampClamp;
layout(set = 1, binding = 0) uniform texture2D textures[];

// TMEM as it was for a tile, 4,096 bytes for each copy.
uint tmemByte(uint copy, uint address) {
    return (tmemCopies[copy * 1024u + (address >> 2)] >> ((address & 3u) * 8u)) & 255u;
}

#include "tmem.glsl"

int modulo(int x, int y) { return y != 0 ? x - y * int(floor(float(x) / float(y))) : x; }

// The coordinate's steps in a texture that is as large as the console's.
const float PRECISION = 128.0;
const float HIGH_PRECISION = 8.0;

int clampTo(int texel, float scale, float low, float high) {
    const float last = roundEven(scale * high) / 4.0 - roundEven(scale * low) / 4.0 + roundEven(scale - 1.0);
    return int(clamp(float(texel), 0.0, last));
}

int mirrorAndMask(int texel, uint mode, int size) {
    if ((mode & TILE_MIRROR) != 0u && size > 0 && modulo(texel, size * 2) >= size) {
        return size - 1 - modulo(texel, size);
    }
    return modulo(texel, size);
}

vec4 texelAt(Tile tile, Source source, ivec2 texel, uint tlut, bool raw) {
    if ((tile.cms & TILE_CLAMP) != 0u) {
        texel.x = clampTo(texel.x, source.scale.x, tile.upperLeft.x, tile.lowerRight.x);
    }
    if ((tile.cmt & TILE_CLAMP) != 0u) {
        texel.y = clampTo(texel.y, source.scale.y, tile.upperLeft.y, tile.lowerRight.y);
    }
    texel.x = mirrorAndMask(texel.x, tile.cms, int(roundEven(float(tile.masks) * source.scale.x)));
    texel.y = mirrorAndMask(texel.y, tile.cmt, int(roundEven(float(tile.maskt) * source.scale.y)));
    // Some copies of a framebuffer use only certain columns or rows.
    texel = ivec2((uvec2(texel) & source.texelMask) + source.texelShift);
    if (raw) {
        return tmemTexel(source.index, texel, tile.siz, tile.fmt, tile.address, tile.stride, tlut, tile.palette);
    }
    // Outside of the image there is nothing to read.
    if (any(lessThan(texel, ivec2(0))) || any(greaterThanEqual(vec2(texel), source.size))) {
        return vec4(0.0);
    }
    return texelFetch(textures[nonuniformEXT(source.index)], texel, 0);
}

vec4 texelNative(Source source, uint which, ivec2 texel) {
    const vec2 at = (vec2(texel) + 0.5) / source.size;
    switch (which) {
    case 1u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], wrapWrap), at, 0.0);
    case 2u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], wrapMirror), at, 0.0);
    case 3u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], wrapClamp), at, 0.0);
    case 4u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], mirrorWrap), at, 0.0);
    case 5u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], mirrorMirror), at, 0.0);
    case 6u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], mirrorClamp), at, 0.0);
    case 7u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], clampWrap), at, 0.0);
    case 8u: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], clampMirror), at, 0.0);
    default: return textureLod(sampler2D(textures[nonuniformEXT(source.index)], clampClamp), at, 0.0);
    }
}

vec4 texel(Tile tile, Source source, ivec2 at, uint tlut, bool raw) {
    if (tile.sampler_ == SAMPLER_NONE || raw) {
        return texelAt(tile, source, at, tlut, raw);
    }
    return texelNative(source, tile.sampler_, at);
}

// The fragment's texel. `nextPixel` is for a rectangle in one-cycle mode, whose texel 1 is the next pixel's texel 0.
vec4 sampleTile(uint modesHigh, uint flags, vec2 coordinate, Tile tile, Source source, bool nextPixel) {
    const bool high = (source.flags & SOURCE_HIGH_RESOLUTION) != 0u;
    // Without the division by W, the hardware uses half of a triangle's coordinates.
    const bool halved = (modesHigh & H_PERSPECTIVE) == 0u && !flagRect(flags);
    vec2 at = coordinate * (halved ? 0.5 : 1.0) * tile.shift;
    if (!high) {
        at = roundEven(at * PRECISION) / PRECISION;
    }
    if (nextPixel && flagRect(flags)) {
        at.x += 1.0;
    }
    at = at * source.scale - tile.upperLeft * source.upperLeftScale / 4.0;
    const uint filterMode = modesHigh & H_FILTER;
    const bool filtered = filterMode != H_FILTER_POINT && (modesHigh & H_CYCLE) != CYCLE_COPY;
    if (!filtered && high) {
        at = roundEven(at * HIGH_PRECISION) / HIGH_PRECISION;
    }
    const uint tlut = modesHigh & H_TLUT;
    const bool raw = flagRawTmem(flags) && (source.flags & SOURCE_RAW_TMEM) != 0u;
    const ivec2 base = ivec2(floor(at));
    vec4 color;
    if (filtered) {
        const vec2 part = at - vec2(base);
        const vec4 t00 = texel(tile, source, base, tlut, raw);
        const vec4 t01 = texel(tile, source, base + ivec2(0, 1), tlut, raw);
        const vec4 t10 = texel(tile, source, base + ivec2(1, 0), tlut, raw);
        const vec4 t11 = texel(tile, source, base + ivec2(1, 1), tlut, raw);
        if (filterMode == H_FILTER_AVERAGE && all(lessThanEqual(abs(part - 0.5), vec2(1.0 / PRECISION)))) {
            color = (t00 + t01 + t10 + t11) / 4.0;
        } else if (part.x + part.y < 1.0) {
            // The triangle at the upper left of the four texels.
            color = t00 + part.x * (t10 - t00) + part.y * (t01 - t00);
        } else {
            color = t11 + (1.0 - part.x) * (t01 - t11) + (1.0 - part.y) * (t10 - t11);
        }
    } else {
        color = texel(tile, source, base, tlut, raw);
    }
    // A copy of a framebuffer has coverage in its alpha channel, and its alpha bit is the coverage's top bit.
    if ((source.flags & SOURCE_ALPHA_IS_COVERAGE) != 0u) {
        const uint coverage = uint(roundEven(color.a * coverageRange(flagDeepColor(flags)))) % 8u;
        color.a = (coverage & 4u) != 0u ? 1.0 : 0.0;
    }
    return color;
}

// Which tiles have texel 0 and texel 1, and how far it is between the two.
void levelOfDetail(uint modesHigh, uint tileCount, float primMinimum, vec2 ddx, vec2 ddy, inout int tile0, inout int tile1, out float fraction) {
    fraction = 1.0;
    if ((modesHigh & H_LOD) == 0u) {
        return;
    }
    const bool sharpen = (modesHigh & H_SHARPEN) != 0u;
    const bool detail = (modesHigh & H_DETAIL) != 0u;
    const int last = int(tileCount) - 1;
    const vec2 step_ = max(abs(ddx), abs(ddy));
    float distance_ = max(step_.x, step_.y);
    if (detail || sharpen) {
        distance_ = max(distance_, primMinimum);
    }
    int level = int(floor(log2(max(distance_, 1.0 / 65536.0))));
    fraction = distance_ / exp2(float(max(level, 0))) - 1.0;
    if (sharpen && distance_ < 1.0) {
        fraction = distance_ - 1.0;
    }
    if (detail) {
        if (fraction < 0.0) {
            fraction = distance_;
        }
        level += 1;
    } else if (level >= last) {
        fraction = 1.0;
    }
    if (detail || sharpen) {
        level = max(level, 0);
    } else {
        fraction = max(fraction, 0.0);
    }
    tile0 = clamp(level, 0, last);
    tile1 = clamp(level + 1, 0, last);
}
