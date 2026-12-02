// n64emu: how the VI's stages read and write pixels. MPL-2.0, as this repository.
#ifndef VI_PIXELS_H_
#define VI_PIXELS_H_

uvec4 unpack_pixel(uint word)
{
	return (uvec4(word) >> uvec4(0, 8, 16, 24)) & 0xffu;
}

uint pack_pixel(uvec4 color)
{
	return (color.r & 0xffu) | ((color.g & 0xffu) << 8u) | ((color.b & 0xffu) << 16u) | ((color.a & 0xffu) << 24u);
}

bool is_inside(ivec2 coord, ivec2 size)
{
	return all(greaterThanEqual(coord, ivec2(0))) && all(lessThan(coord, size));
}

#endif
