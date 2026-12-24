#!/bin/sh
# Compiles the shaders to the SPIR-V that is in the repository, and checks it. It needs glslc and spirv-val.
# A build of the crate does not run it.
set -eu
cd "$(dirname "$0")"
mkdir -p spv
build() {
    out="spv/$1.spv"
    src="$2"
    shift 2
    glslc --target-env=vulkan1.1 -O "$@" -o "$out" "$src"
    spirv-val --target-env vulkan1.1 "$out"
}
build raster_vert raster.vert
build raster_frag raster.frag
build raster_spec_vert raster.vert -DSPECIALIZED
build raster_spec_frag raster.frag -DSPECIALIZED
build screen_vert screen.vert
build decode_comp decode.comp
for f in noise memory_color memory_depth copy_color copy_depth color_to_depth depth_to_color reinterpret video; do
    build "${f}_frag" "$f.frag"
done
