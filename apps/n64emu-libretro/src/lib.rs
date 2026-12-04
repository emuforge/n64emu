//! n64emu as a libretro core: forge's adapter over the core that n64emu's app plays. Nothing
//! here is n64emu's own. The core is made by a call, as it lists the Vulkan devices for its GPU
//! setting.

forge_libretro::export!(n64emu::core());
