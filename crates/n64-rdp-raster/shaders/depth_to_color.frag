#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_samplerless_texture_functions : require
// Depth that is used as a color image.
// Ported from RT64 (MIT, the RT64 contributors): shaders/RtCopyDepthToColorPS.hlsl.
#include "modes.glsl"
#include "formats.glsl"
#include "copy.glsl"

layout(location = 0) out vec4 outColor;

void main() { outColor = rgba16ToColor(depthToBits(texelFetch(source, sourcePixel(), 0).r)); }
