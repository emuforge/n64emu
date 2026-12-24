// The blender, as far as the GPU's blending can do what is left of it.
// Ported from RT64 (MIT, the RT64 contributors): shared/rt64_blender.h.

const uint PM_COLOR = 0u;
const uint PM_MEMORY = 1u;
const uint PM_BLEND = 2u;
const uint PM_FOG = 3u;
const uint A_ZERO = 3u;
const uint B_ONE_MINUS_A = 0u;
const uint B_ZERO = 3u;

struct BlenderState {
    vec4 blend;
    vec4 fog;
    float shadeAlpha;
    vec4 combined;
    vec3 color;
    float alpha;
    bool passes;
    uint passed;
};

vec3 blenderPm(BlenderState s, uint select, vec3 color) {
    switch (select) {
    case PM_COLOR: return color;
    case PM_BLEND: return s.blend.rgb;
    case PM_FOG: return s.fog.rgb;
    default: return vec3(1.0);
    }
}

float blenderA(BlenderState s, uint select) {
    switch (select) {
    case 0u: return s.combined.a;
    case 1u: return s.fog.a;
    case 2u: return s.shadeAlpha;
    default: return 0.0;
    }
}

// Coverage in memory is taken as full.
float blenderB(uint select, float a) { return select == B_ONE_MINUS_A ? 1.0 - a : select == B_ZERO ? 0.0 : 1.0; }

uint alphaBlendCycles(uint low, uint cycle) { return cycle == CYCLE_2 ? 2u : cycle == CYCLE_1 ? 1u : 0u; }

bool alphaBlendIn(uint inputs, bool second, bool all) {
    const uint s = second ? 0u : 2u;
    const uint p = (inputs >> (12u + s)) & 3u;
    const uint a = (inputs >> (8u + s)) & 3u;
    const uint m = (inputs >> (4u + s)) & 3u;
    const uint b = (inputs >> s) & 3u;
    if (!all) return p == PM_MEMORY;
    return (p == PM_MEMORY && a != A_ZERO) || (m == PM_MEMORY && b != B_ZERO);
}

bool usesAlphaBlend(uint low, uint cycle) {
    const uint cycles = alphaBlendCycles(low, cycle);
    const bool force = (low & L_FORCE_BLEND) != 0u;
    const uint inputs = low >> 16;
    return (cycles == 2u && alphaBlendIn(inputs, true, force)) || (cycles >= 1u && alphaBlendIn(inputs, false, cycles == 2u || force));
}

void blenderCycle(inout BlenderState s, uint inputs, bool second, bool last, bool force) {
    const uint shift = second ? 0u : 2u;
    uint p = (inputs >> (12u + shift)) & 3u;
    const uint a = (inputs >> (8u + shift)) & 3u;
    uint m = (inputs >> (4u + shift)) & 3u;
    const uint b = (inputs >> shift) & 3u;
    const vec3 color = second && !s.passes ? s.color : s.combined.rgb;
    if (last && !force) {
        if (p == PM_MEMORY) {
            s.alpha = 0.0;
        } else {
            s.color = blenderPm(s, p, color);
            s.alpha = 1.0;
        }
        return;
    }
    const bool passes = a == A_ZERO || b == B_ZERO || (p == m && b == B_ONE_MINUS_A);
    if (s.passes) {
        if (p == PM_COLOR) {
            p = s.passed;
        } else if (m == PM_COLOR) {
            m = s.passed;
        }
    }
    const bool memory = p == PM_MEMORY || m == PM_MEMORY;
    if (passes) {
        const uint kept = a == A_ZERO ? m : p;
        if (!last) {
            s.passed = kept;
            s.passes = true;
        } else if (kept == PM_MEMORY) {
            s.alpha = 0.0;
        } else {
            s.color = blenderPm(s, kept, color);
            s.alpha = 1.0;
        }
    } else if (memory) {
        const float share = blenderA(s, a);
        s.color = blenderPm(s, p == PM_MEMORY ? m : p, color);
        s.alpha = p == PM_MEMORY ? 1.0 - share : share;
    } else {
        const float am = blenderA(s, a);
        const float bm = blenderB(b, am);
        // The sum overflows.
        const vec3 sum = mod(blenderPm(s, p, color) * am + blenderPm(s, m, color) * bm, 1.0 + 8.0 / 255.0);
        s.color = sum / max(am + bm, 1.0 / 255.0);
        s.alpha = 1.0;
    }
}

vec4 blenderRun(uint low, uint cycle, uint approximation, vec4 blend, vec4 fog, float shadeAlpha, vec4 combined) {
    if (cycle == CYCLE_COPY) {
        return combined;
    }
    const uint inputs = low >> 16;
    BlenderState s = BlenderState(blend, fog, shadeAlpha, combined, vec3(0.0), 0.0, false, PM_COLOR);
    if (approximation == 1u) {
        return vec4(combined.rgb, combined.a * combined.a);
    }
    if (approximation == 2u) {
        return vec4(blenderPm(s, (inputs >> 14) & 3u, combined.rgb), blenderA(s, (inputs >> 10) & 3u) * blenderA(s, (inputs >> 8) & 3u));
    }
    const uint cycles = alphaBlendCycles(low, cycle);
    if (cycles == 0u) {
        return vec4(combined.rgb, 1.0);
    }
    const bool force = (low & L_FORCE_BLEND) != 0u;
    blenderCycle(s, inputs, false, cycles == 1u, force);
    if (cycles == 2u) {
        blenderCycle(s, inputs, true, true, force);
    }
    return vec4(s.color, s.alpha);
}
