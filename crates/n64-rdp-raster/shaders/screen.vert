#version 450
// One triangle over the whole viewport.
// Ported from RT64 (MIT, the RT64 contributors): shaders/FullScreenVS.hlsl.

void main() {
    const vec2 at = vec2(gl_VertexIndex == 2 ? 2.0 : 0.0, gl_VertexIndex == 1 ? 2.0 : 0.0);
    gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);
}
