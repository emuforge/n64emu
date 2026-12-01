//! The compiled shaders. Those of the VI's filters are beside them, and not used yet. `shaders/build.sh` makes them from the sources beside them, and `tests/shaders.rs` checks that they belong together.

macro_rules! shader {
    ($name:ident, $file:literal) => {
        pub(crate) const $name: &[u8] = include_bytes!(concat!("../shaders/spv/", $file, ".spv"));
    };
}

shader!(TMEM_UPDATE, "tmem_update");
shader!(SPAN_SETUP, "span_setup");
shader!(CLEAR_INDIRECT, "clear_indirect_buffer");
shader!(TILE_BINNING_0, "tile_binning_0");
shader!(TILE_BINNING_1, "tile_binning_1");
shader!(RASTERIZER_0, "rasterizer_0");
shader!(RASTERIZER_1, "rasterizer_1");
shader!(DEPTH_BLEND_0, "depth_blend_0");
shader!(DEPTH_BLEND_1, "depth_blend_1");
