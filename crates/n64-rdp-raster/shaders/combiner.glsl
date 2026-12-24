// The color combiner.
// Ported from RT64 (MIT, the RT64 contributors): shared/rt64_color_combiner.h.

struct CombinerInputs {
    vec4 texel0;
    vec4 texel1;
    vec4 prim;
    vec4 shade;
    vec4 env;
    vec3 keyCenter;
    vec3 keyScale;
    float lodFraction;
    float primLodFraction;
    float noise;
    float k4;
    float k5;
};

// Selections 0 to 5 are the same in all four places.
vec3 combinerCommon(CombinerInputs i, bool second, uint select, vec4 combined) {
    switch (select) {
    case 0u: return combined.rgb;
    case 1u: return second ? i.texel1.rgb : i.texel0.rgb;
    case 2u: return second ? i.texel0.rgb : i.texel1.rgb;
    case 3u: return i.prim.rgb;
    case 4u: return i.shade.rgb;
    default: return i.env.rgb;
    }
}

vec3 combinerA(CombinerInputs i, bool second, uint select, vec4 combined) {
    if (select <= 5u) return combinerCommon(i, second, select, combined);
    switch (select) {
    case 6u: return vec3(1.0);
    case 7u: return vec3(i.noise);
    default: return vec3(0.0);
    }
}

vec3 combinerB(CombinerInputs i, bool second, uint select, vec4 combined) {
    if (select <= 5u) return combinerCommon(i, second, select, combined);
    switch (select) {
    case 6u: return i.keyCenter;
    case 7u: return vec3(i.k4);
    default: return vec3(0.0);
    }
}

vec3 combinerC(CombinerInputs i, bool second, uint select, vec4 combined) {
    if (select <= 5u) return combinerCommon(i, second, select, combined);
    switch (select) {
    case 6u: return i.keyScale;
    case 7u: return vec3(combined.a);
    case 8u: return vec3(second ? i.texel1.a : i.texel0.a);
    case 9u: return vec3(second ? i.texel0.a : i.texel1.a);
    case 10u: return vec3(i.prim.a);
    case 11u: return vec3(i.shade.a);
    case 12u: return vec3(i.env.a);
    case 13u: return vec3(i.lodFraction);
    case 14u: return vec3(i.primLodFraction);
    case 15u: return vec3(i.k5);
    default: return vec3(0.0);
    }
}

vec3 combinerD(CombinerInputs i, bool second, uint select, vec4 combined) {
    if (select <= 5u) return combinerCommon(i, second, select, combined);
    return vec3(select == 6u ? 1.0 : 0.0);
}

float combinerAlpha(CombinerInputs i, bool second, uint select, float combined) {
    switch (select) {
    case 0u: return combined;
    case 1u: return second ? i.texel1.a : i.texel0.a;
    case 2u: return second ? i.texel0.a : i.texel1.a;
    case 3u: return i.prim.a;
    case 4u: return i.shade.a;
    case 5u: return i.env.a;
    case 6u: return 1.0;
    default: return 0.0;
    }
}

float combinerAlphaC(CombinerInputs i, bool second, uint select, float combined) {
    switch (select) {
    case 0u: return i.lodFraction;
    case 6u: return i.primLodFraction;
    default: return combinerAlpha(i, second, select, combined);
    }
}

vec4 combinerWrap(vec4 v, vec4 low, vec4 high) {
    const vec4 range = high - low;
    v += range * step(v, low);
    return v - range * step(high, v);
}

const float COMBINER_STEP = 1.0 / 255.0;

vec4 combinerWrapClamp(vec4 v) {
    return clamp(combinerWrap(v, vec4(-0.5 - COMBINER_STEP), vec4(1.5 + COMBINER_STEP)), 0.0, 1.0);
}

vec4 combinerCycle(CombinerInputs i, uint low, uint high, bool secondSelects, bool twoCycles, vec4 combined) {
    uint ca, cb, cc, cd, aa, ab, ac, ad;
    if (secondSelects) {
        ca = (low >> 5) & 15u;
        cb = (high >> 24) & 15u;
        cc = low & 31u;
        cd = (high >> 6) & 7u;
        aa = (high >> 21) & 7u;
        ab = (high >> 3) & 7u;
        ac = (high >> 18) & 7u;
        ad = high & 7u;
    } else {
        ca = (low >> 20) & 15u;
        cb = (high >> 28) & 15u;
        cc = (low >> 15) & 31u;
        cd = (high >> 15) & 7u;
        aa = (low >> 12) & 7u;
        ab = (high >> 12) & 7u;
        ac = (low >> 9) & 7u;
        ad = (high >> 9) & 7u;
    }
    const bool second = twoCycles && secondSelects;
    if (second) {
        // The first cycle's result wraps, and in the place of the factor it has another range.
        const float colorOut = cc == 0u ? 1.0 : 0.0;
        // An alpha of the first cycle is no input of the alpha's factor.
        const vec4 factor = vec4(vec3(colorOut), 0.0);
        combined = combinerWrap(combined, mix(vec4(-0.5), vec4(-1.0), factor) - COMBINER_STEP,
                                mix(vec4(1.5), vec4(1.0), factor) + COMBINER_STEP);
    }
    vec4 result;
    result.rgb = (combinerA(i, second, ca, combined) - combinerB(i, second, cb, combined)) * combinerC(i, second, cc, combined)
               + combinerD(i, second, cd, combined);
    result.a = (combinerAlpha(i, second, aa, combined.a) - combinerAlpha(i, second, ab, combined.a))
             * combinerAlphaC(i, second, ac, combined.a) + combinerAlpha(i, second, ad, combined.a);
    return result;
}

vec4 combinerRun(CombinerInputs i, uint low, uint high, uint cycle, out float alphaTested) {
    if (cycle == CYCLE_COPY) {
        const vec4 texel = combinerWrapClamp(i.texel0);
        alphaTested = texel.a;
        return texel;
    }
    const bool twoCycles = cycle == CYCLE_2;
    vec4 color = combinerCycle(i, low, high, !twoCycles, twoCycles, vec4(0.0));
    alphaTested = combinerWrapClamp(color).a;
    if (twoCycles) {
        color = combinerCycle(i, low, high, true, true, color);
    }
    return combinerWrapClamp(color);
}
