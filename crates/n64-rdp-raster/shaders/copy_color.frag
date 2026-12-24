#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_samplerless_texture_functions : require
// Color as it is.
// Ported from RT64 (MIT, the RT64 contributors): shaders/TextureCopyPS.hlsl.
#include "copy.glsl"

layout(location = 0) out vec4 outColor;

void main() { outColor = texelFetch(source, sourcePixel(), 0); }
