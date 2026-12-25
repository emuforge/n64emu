#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_nonuniform_qualifier : require
#extension GL_EXT_samplerless_texture_functions : require
// Triangles and rectangles.
// Ported from RT64 (MIT, the RT64 contributors): shaders/RasterPS.hlsl.
#include "modes.glsl"
#include "formats.glsl"
#include "noise.glsl"
#include "raster.glsl"
#include "sampler.glsl"
#include "combiner.glsl"
#include "blender.glsl"

layout(set = 2, binding = 0) uniform texture2D surfaceDepth;

layout(location = 0) in vec2 inTexel;
layout(location = 1) in vec4 inColor;
// The color, with the coverage in its alpha channel.
layout(location = 0, index = 0) out vec4 outColor;
// How much of the color goes over what is there.
layout(location = 0, index = 1) out vec4 outShare;

bool shade(out vec4 color, out vec4 share) {
    const uint modesLow = MODES_LOW;
    const uint modesHigh = MODES_HIGH;
    const uint flags = FLAGS;
    const uint cycle = modesHigh & H_CYCLE;
    const Colors c = colors[push.call];
    const uvec2 pixel = uvec2(gl_FragCoord.xy);
    uint seed = noiseSeed(push.frame, push.call, (pixel.y << 16) | pixel.x);
    const vec2 ddx = dFdx(inTexel);
    const vec2 ddy = dFdy(inTexel);
    const float depthStep = (abs(dFdx(gl_FragCoord.z)) + abs(dFdy(gl_FragCoord.z))) * push.scale;

    // The near plane clamps, and the far one cuts.
    if (gl_FragCoord.z > 1.0) {
        return false;
    }
    const uint decal = L_DEPTH_COMPARE | DEPTH_MODE_DECAL;
    if (cycle != CYCLE_COPY && (modesLow & (L_DEPTH_COMPARE | L_DEPTH_MODE)) == decal) {
        const float surface = texelFetch(surfaceDepth, ivec2(pixel), 0).r;
        const float dz = (modesLow & L_PRIM_DEPTH) != 0u ? c.primDepth.y : depthStep;
        if (abs(max(gl_FragCoord.z, 0.0) - surface) > max(coplanarTolerance(surface), dz)) {
            return false;
        }
    }

    // A rectangle without scaling has the console's texels: each square of pixels has the coordinate of its first one.
    vec2 texelLow = inTexel;
    if (!flagUpscale2D(flags)) {
        texelLow -= mod(floor(gl_FragCoord.xy), vec2(push.scale)) * vec2(ddx.x, ddy.y);
    }

    int tile0 = 0;
    int tile1 = 1;
    float lodFraction;
    levelOfDetail(modesHigh, calls[push.call].tileCount, c.primLod.y, ddx * push.scale, ddy * push.scale, tile0, tile1, lodFraction);

    vec4 texel0 = NO_TEXEL;
    vec4 texel1 = NO_TEXEL;
    const uint first = calls[push.call].firstTile;
    if (flagTexture0(flags)) {
        Tile tile = tiles[first + uint(tile0)];
        if (!flagDynamicTiles(flags)) {
            tile.cms = flagCms0(flags);
            tile.cmt = flagCmt0(flags);
            tile.sampler_ = flagSampler0(flags);
        }
        const Source source = sources[first + uint(tile0)];
        const vec2 at = (source.flags & SOURCE_HIGH_RESOLUTION) != 0u ? inTexel : texelLow;
        texel0 = sampleTile(modesHigh, flags, at, tile, source, false);
    }
    if (flagTexture1(flags)) {
        // In one-cycle mode, texel 1 is the next pixel's texel 0.
        const bool next = cycle == CYCLE_1;
        const uint which = first + uint(next ? tile0 : tile1);
        Tile tile = tiles[which];
        if (!flagDynamicTiles(flags)) {
            tile.cms = next ? flagCms0(flags) : flagCms1(flags);
            tile.cmt = next ? flagCmt0(flags) : flagCmt1(flags);
            tile.sampler_ = next ? flagSampler0(flags) : flagSampler1(flags);
        }
        const Source source = sources[which];
        const vec2 at = (source.flags & SOURCE_HIGH_RESOLUTION) != 0u ? inTexel : texelLow;
        texel1 = sampleTile(modesHigh, flags, at, tile, source, next);
    }

    CombinerInputs inputs;
    inputs.texel0 = texel0;
    inputs.texel1 = texel1;
    inputs.prim = c.prim;
    inputs.shade = inColor;
    inputs.env = c.env;
    inputs.keyCenter = c.keyCenter.rgb;
    inputs.keyScale = c.keyScale.rgb;
    inputs.lodFraction = lodFraction;
    inputs.primLodFraction = c.primLod.x;
    inputs.noise = noiseNext(seed);
    inputs.k4 = c.keyCenter.a;
    inputs.k5 = c.keyScale.a;
    float alphaTested;
    vec4 combined = combinerRun(inputs, COMBINE_LOW, COMBINE_HIGH, cycle, alphaTested);

    const float combinedAlpha = combined.a;
    if (cycle != CYCLE_COPY && (modesHigh & H_ALPHA_DITHER) == H_ALPHA_DITHER_NOISE) {
        // Three random bits are added, tests see the sum, and blending has its upper 5 bits as parts of 32. Only 255 is all of it.
        const vec2 dithered = min(floor(vec2(combined.a, alphaTested) * 255.0 + 0.5) + floor(noiseNext(seed) * 8.0), 255.0);
        combined.a = dithered.x == 255.0 ? 1.0 : floor(dithered.x / 8.0) / 32.0;
        alphaTested = dithered.y / 255.0;
    }

    const uint compare = modesLow & L_ALPHA_COMPARE;
    if (flagAlphaBit(flags)) {
        // Copy mode writes 16-bit texels, and looks only at their alpha bit.
        if ((modesLow & ALPHA_COMPARE_THRESHOLD) != 0u && alphaTested < 0.5) {
            return false;
        }
    } else if (compare == ALPHA_COMPARE_DITHER) {
        if (alphaTested < noiseNext(seed)) {
            return false;
        }
    } else if (compare == ALPHA_COMPARE_THRESHOLD) {
        if (alphaTested < c.blend.a) {
            return false;
        }
    }

    const float range = coverageRange(flagDeepColor(flags));
    const float coverage = (8.0 / range) * ((modesLow & L_COVERAGE_TIMES_ALPHA) != 0u ? combinedAlpha : 1.0);
    if (coverage < 1.0 / range) {
        return false;
    }

    color = blenderRun(modesLow, cycle, flagBlendApproximation(flags), c.blend, c.fog, inColor.a, combined);
    share = vec4(1.0);
    if (cycle != CYCLE_COPY && usesAlphaBlend(modesLow, cycle)) {
        share.a = color.a;
    }
    // Dither adds noise to rectangles without depth. It is never more than what the rectangle adds to the pixel, so that black stays black.
    const bool noisy = (modesHigh & H_COLOR_DITHER) == H_COLOR_DITHER_NOISE && (modesLow & (L_DEPTH_COMPARE | L_DEPTH_UPDATE)) == 0u;
    if (flagRect(flags) && noisy && cycle != CYCLE_COPY && share.a > 0.0) {
        color.rgb = clamp(color.rgb, 0.0, 1.0);
        const vec3 most = min(vec3(3.5 / 255.0) / share.a, min(color.rgb, 1.0 - color.rgb));
        color.r += most.r * (2.0 * noiseNext(seed) - 1.0);
        color.g += most.g * (2.0 * noiseNext(seed) - 1.0);
        color.b += most.b * (2.0 * noiseNext(seed) - 1.0);
    }
    switch (modesLow & L_COVERAGE) {
    case COVERAGE_SAVE: color.a = 0.0; break;
    case COVERAGE_FULL: color.a = 7.0 / range; break;
    case COVERAGE_CLAMP: color.a = min(coverage, 7.0 / range); break;
    // The blending adds it to what is there, and it wraps.
    default: color.a = coverage; break;
    }
    return true;
}

void main() {
    vec4 color;
    vec4 share;
    if (!shade(color, share)) {
        discard;
    }
    outColor = color;
    outShare = share;
}
