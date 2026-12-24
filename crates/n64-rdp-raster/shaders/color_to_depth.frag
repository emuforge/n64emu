#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_samplerless_texture_functions : require
// Color that was drawn where a depth image is.
// Ported from RT64 (MIT, the RT64 contributors): shaders/RtCopyColorToDepthPS.hlsl.
#include "modes.glsl"
#include "formats.glsl"
#include "copy.glsl"

void main() { gl_FragDepth = bitsToDepth(colorToRgba16(texelFetch(source, sourcePixel(), 0), 0u, push.deepColor != 0u)); }
