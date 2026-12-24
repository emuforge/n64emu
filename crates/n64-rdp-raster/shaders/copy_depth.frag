#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_samplerless_texture_functions : require
// Depth as it is.
#include "copy.glsl"

void main() { gl_FragDepth = texelFetch(source, sourcePixel(), 0).r; }
