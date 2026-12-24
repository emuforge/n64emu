#version 450
// The VI's picture from a framebuffer.
// Ported from RT64 (MIT, the RT64 contributors): shaders/VideoInterfacePS.hlsl, with the placement of docs/hw/rdp.md.

layout(set = 0, binding = 0) uniform texture2D image;
layout(set = 0, binding = 3) uniform sampler linearClamp;

layout(push_constant) uniform Push {
    // The image's pixel, from its upper left corner, at the center of the picture's first one, and from one to the next.
    vec2 first;
    vec2 step_;
    // Of the framebuffer in the image, in pixels.
    vec2 used;
    vec2 size;
    float gamma;
} push;

layout(location = 0) out vec4 outColor;

void main() {
    const vec2 at = push.first + floor(gl_FragCoord.xy) * push.step_;
    // Outside of the framebuffer it is black.
    if (any(lessThan(at, vec2(0.0))) || any(greaterThanEqual(at, push.used))) {
        outColor = vec4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    const vec4 color = textureLod(sampler2D(image, linearClamp), clamp(at, vec2(0.5), push.used - 0.5) / push.size, 0.0);
    outColor = vec4(pow(color.rgb, vec3(push.gamma)), 1.0);
}
