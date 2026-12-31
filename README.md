<p align="center">
  <img src="assets/logo/n64emu-text.svg" alt="n64emu" width="420">
</p>

A Nintendo 64 emulator core in Rust, part of [emuforge](https://emuforge.org). It is our own
implementation, written from scratch from public documentation and tests, with four parts that are
ported and credited: the exact RDP from paraLLEl-RDP, the Fast (HLE) Vulkan raster RDP from RT64,
the RSP from ares, and the 6105's answer to a challenge from X-Scale's algorithm
(`ATTRIBUTION.md`). It is early software, and `docs/status.md` says what works.

- **Documentation:** <https://emuforge.org/emulators/n64emu/docs/>
- **Builds:** each commit to `main` is a pre-release on the
  [releases page](https://github.com/emuforge/n64emu/releases), for Linux (x86-64 and arm64,
  glibc and musl), macOS (Apple silicon with bundled MoltenVK), iOS (arm64 with bundled MoltenVK),
  Windows (x86-64), Android (arm64), and WebAssembly (`wasm32` with `"N64R"` WebGPU/WebGL2
  rendering). On Linux, a download is not executable yet: `chmod +x n64emu-*.AppImage`. Running
  with no arguments opens a file picker to choose a game.
- **What games do on it:** <https://emuforge.org/emulators/n64emu/compatibility/>
- **All-in-one app:** [emuforge](https://emuforge.org/frontend/) runs n64emu and every other emuforge core on Linux, macOS, Windows, Android, and iOS.
- **Self-hosted library:** [emuserver](https://emuforge.org/server/) plays your games in any browser via WebAssembly or Linux DMA-BUF zero-copy server streaming, pairs with the emuforge app, and syncs saves and savestates across devices.
- **In the browser:** [wasmemu](https://emuforge.org/web/) embeds the n64emu WebAssembly core on websites and web apps via hosted `stable` and `nightly` channels.
- **To help,** with an agent or without, start from the
  [harness](https://github.com/emuforge/harness).

n64emu builds on the work of others, which `ATTRIBUTION.md` credits. You need your
own games. None are here, and please do not ask for any.

## License

| | |
|---|---|
| **The code here** | the Mozilla Public License 2.0 (`COPYING`). It is our own implementation, written from public documentation and tests, but for the parts that are ported. The core and its crates can be used by others under these terms. [forge](https://github.com/emuforge/forge), which the app and the lab also have, is MPL-2.0 too |
| **The ported parts** | `crates/n64-rdp` and `crates/n64-rdp-raster` also have code under the MIT license, `crates/n64-rsp` and `crates/n64-rsp-jit` code under the ISC license, and `crates/n64-cic-6105` code under the BSD-2-Clause license. Their own `ATTRIBUTION.md` files and license files have the notices |
| **The libretro core** | the same: it is the app's core with forge's adapter, so it is MPL-2.0 with the ported parts' MIT, ISC and BSD-2-Clause code, and forge's copy of `libretro.h`'s types (MIT) |
| **Other crates that it is built with** | under licenses that allow this, which `deny.toml` lists and `cargo deny check` checks. Among them is Cranelift (Apache-2.0 WITH LLVM-exception), which the RSP's recompiler uses |
