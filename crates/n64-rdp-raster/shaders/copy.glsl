// One image into another.

layout(set = 0, binding = 0) uniform texture2D source;

layout(push_constant) uniform Push {
    vec2 offset;
    // Pixels of the source for each one of the target.
    vec2 step_;
    uint deepColor;
} push;

ivec2 sourcePixel() { return ivec2(push.offset + gl_FragCoord.xy * push.step_); }
