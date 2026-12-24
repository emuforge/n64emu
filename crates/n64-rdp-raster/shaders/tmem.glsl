// Texels straight from TMEM.
// Ported from RT64 (MIT, the RT64 contributors): shared/rt64_texture_decoder.h.
// The file that includes this has `uint tmemByte(uint copy, uint address)`.

uint tmemLoad(uint copy, uint relative, uint mask, uint upper, bool oddRow, uint start, uint stride) {
    uint address = start + relative;
    if (oddRow) {
        const uint row = stride == 0u ? 0u : (relative / stride) * stride;
        const uint word = (relative - row) / 4u;
        address = start + row + (word ^ 1u) * 4u + (relative & 3u);
    }
    return tmemByte(copy, ((address & mask) | upper) & 0xFFFu);
}

const vec4 NO_TEXEL = vec4(0.0, 0.0, 0.0, 1.0);

vec4 tmemTexel(uint copy, ivec2 texel, uint siz, uint fmt, uint start, uint stride, uint tlut, uint palette) {
    const bool oddRow = (texel.y & 1) != 0;
    const bool oddColumn = (texel.x & 1) != 0;
    // 32-bit color has red and green in the lower half of TMEM, and blue and alpha in the upper half.
    const bool halves = fmt == FMT_RGBA && siz == SIZ_32;
    const uint shift = halves ? 2u : siz;
    const uint mask = halves || tlut != 0u ? 0x7FFu : 0xFFFu;
    const uint at = uint(texel.y) * stride + ((uint(texel.x) << shift) >> 1);
    const uint b0 = tmemLoad(copy, at, mask, 0u, oddRow, start, stride);
    const uint b1 = tmemLoad(copy, at + 1u, mask, 0u, oddRow, start, stride);
    const uint nibble = (b0 >> (oddColumn ? 0u : 4u)) & 15u;
    if (tlut != 0u) {
        const uint entry = siz == SIZ_4 ? 0x800u + (palette << 7) + (nibble << 3) : 0x800u + (b0 << 3);
        const uint color = (tmemByte(copy, entry & 0xFFFu) << 8) | tmemByte(copy, (entry + 1u) & 0xFFFu);
        switch (tlut) {
        case TLUT_RGBA16: return rgba16ToColor(color);
        case TLUT_IA16: return ia16ToColor(color);
        default: return NO_TEXEL;
        }
    }
    if (fmt == FMT_YUV) {
        return NO_TEXEL;
    }
    switch (siz) {
    case SIZ_4:
        if (fmt == FMT_CI) return i8ToColor((palette << 4) | nibble);
        return fmt == FMT_IA ? ia4ToColor(nibble) : i4ToColor(nibble);
    case SIZ_8:
        return fmt == FMT_IA ? ia8ToColor(b0) : i8ToColor(b0);
    case SIZ_16:
        if (fmt == FMT_RGBA) return rgba16ToColor((b0 << 8) | b1);
        if (fmt == FMT_IA) return ia16ToColor((b0 << 8) | b1);
        return vec4(b0, b1, b0, b1) / 255.0;
    default: {
        const uint next = halves ? at : at + 2u;
        const uint upper = halves ? 0x800u : 0u;
        const uint b2 = tmemLoad(copy, next, mask, upper, oddRow, start, stride);
        const uint b3 = tmemLoad(copy, next + 1u, mask, upper, oddRow, start, stride);
        if (fmt == FMT_RGBA) return vec4(b0, b1, b2, b3) / 255.0;
        return (oddColumn ? vec4(b0, b1, b0, b1) : vec4(b2, b3, b2, b3)) / 255.0;
    }
    }
}
