/* Copyright (c) 2020 Themaister
 *
 * Permission is hereby granted, free of charge, to any person obtaining
 * a copy of this software and associated documentation files (the
 * "Software"), to deal in the Software without restriction, including
 * without limitation the rights to use, copy, modify, merge, publish,
 * distribute, sublicense, and/or sell copies of the Software, and to
 * permit persons to whom the Software is furnished to do so, subject to
 * the following conditions:
 *
 * The above copyright notice and this permission notice shall be
 * included in all copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
 * MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
 * IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
 * CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
 * TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
 * SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
 */
// Changed for n64emu: the function that makes the noise is n64emu's own (below). It is not the base's, which is not here.
#ifndef NOISE_H_
#define NOISE_H_

u16 seeded_noise = U16_C(0);

// MurmurHash3's 32-bit finalizer, by Austin Appleby, in the public domain:
// https://github.com/aappleby/smhasher/blob/master/src/MurmurHash3.cpp
uint noise_mix(uint h)
{
	h ^= h >> 16u;
	h *= 0x85ebca6bu;
	h ^= h >> 13u;
	h *= 0xc2b2ae35u;
	h ^= h >> 16u;
	return h;
}

// n64emu's own noise, which is a choice and not how the hardware makes it. n is the number of the primitive (in the VI,
// of the field). c tells several values for one pixel apart: 0 and 1 in the RDP, and 2 in the VI.
void reseed_noise_as(uint x, uint y, uint n, uint c)
{
	seeded_noise = u16(noise_mix(noise_mix(noise_mix(noise_mix(n) + y) + x) + c) & 0xffffu);
}

void reseed_noise(uint x, uint y, uint n)
{
	reseed_noise_as(x, y, n, 0u);
}

i16 noise_get_combiner()
{
	return i16(((seeded_noise & U16_C(7u)) << U16_C(6u)) | U16_C(0x20u));
}

int noise_get_dither_alpha()
{
	return int(seeded_noise & U16_C(7u));
}

int noise_get_dither_color()
{
	// 3 bits of noise for RGB separately.
	return int(seeded_noise & U16_C(0x1ff));
}

u8 noise_get_blend_threshold()
{
	return u8(seeded_noise & U16_C(0xffu));
}

uvec3 noise_get_full_gamma_dither()
{
	uint seed = seeded_noise;
	return uvec3(seed & 0x3f, (seed >> 6u) & 0x3f, ((seed >> 9u) & 0x38) | (seed & 7u));
}

uvec3 noise_get_partial_gamma_dither()
{
	return (uvec3(seeded_noise) >> uvec3(0, 1, 2)) & 1u;
}

#endif
