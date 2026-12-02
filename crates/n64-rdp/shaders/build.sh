#!/usr/bin/env bash
# Makes spv/*.spv from the shaders here, checks each with spirv-val, and records checksums of the sources, this script and the results in
# spv/SUMS. Building the crate needs none of this: the results are in git. tests/shaders.rs checks the checksums. With the same
# glslc, it also makes the shaders again and compares each byte.
# build.sh [FOLDER]: puts them into FOLDER instead, without checksums.
set -euo pipefail
export LC_ALL=C
cd "$(dirname "$0")"
out=${1:-spv}
mkdir -p "$out"
compile() { # compile RESULT SOURCE [DEFINE...]
  local result=$out/$1.spv source=$2
  shift 2
  glslc --target-env=vulkan1.1 -O -DDEBUG_ENABLE=0 "${@/#/-D}" -o "$result" "$source"
  spirv-val --target-env vulkan1.1 "$result"
}
compile tmem_update tmem_update.comp
compile span_setup span_setup.comp
compile clear_indirect_buffer clear_indirect_buffer.comp
for small in 0 1; do
  # Without subgroups: they are optional in Vulkan, and their size is the driver's.
  compile tile_binning_$small tile_binning_combined.comp SUBGROUP=0 UBERSHADER=0 SMALL_TYPES=$small
  compile rasterizer_$small rasterizer.comp SMALL_TYPES=$small
  compile depth_blend_$small depth_blend.comp SUBGROUP=0 SMALL_TYPES=$small
done
compile extract_vram extract_vram.comp
for bug in 0 1; do
  compile vi_fetch_$bug vi_fetch.comp FETCH_BUG=$bug
  compile vi_divot_$bug vi_divot.comp FETCH_BUG=$bug
done
compile vi_scale vi_scale.comp
compile upscale_sync upscale_sync.comp
if (($# == 0)); then
  { glslc --version | tr '\n' ';'; echo; cksum -- *.comp *.h build.sh spv/*.spv; } >spv/SUMS
fi
