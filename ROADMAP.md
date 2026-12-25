# Roadmap

Where n64emu is going. `docs/status.md` says where it is.

1. **The parts**, each with its tests: the processor with its floating point unit, and the two ports (the RSP and the RDP), which are
   compared with their bases. *Done.*
2. **The console around them**: memory, the cartridge, the devices and starting a game, until the first game can be played. *Done:* Super
   Mario 64 was played on 2026-12-01.
3. **More games**, with the hardware in the order in which they use it, and measurements from a console for what no document says.
   *Started:* two measurement programs ran on a console. Next: the games with the 6105 chip that stop (Perfect Dark, Banjo-Tooie, Donkey
   Kong 64, Conker's Bad Fur Day). The 6105's challenge is answered by a port of X-Scale's algorithm.
4. **Recompilers** for the processor and the RSP, where a profile shows the need. They match the interpreters exactly. *Started:* the
   framework (`n64-jit`, on Cranelift) and the RSP's recompiler are in, and on by default. The processor's first recompiler was never faster
   than its interpreter and was taken out. A new one starts from a written design. Then the 64DD, after a survey of its own.
5. **One binary**, with the modes from forge: standalone, `--core` and the C API,
   then libretro, in forge's standard wrapping. The rest of the base, with button
   mapping (`docs/features.md`). *Started:* the standalone app has the base from forge, with the render scale.
6. **The lab and the first results.** *Started:* the lab is there, with a list of 896 retail releases.
7. **Speed** on modest hardware: the core, measured on movies that stay in sync,
   and each mode in use, from the core to the screen. One command measures the
   standard build against the standard in this repository. *Started:* waits are passed, the RSP runs ahead of the processor, and optional live
   `CPU mode` (`n64-vr4300-jit`) and `RSP mode` (`n64-rsp-hle`) HLE modes are available alongside `Accurate` mode. `RDP mode` (`n64-rdp-raster`)
   still runs the exact RDP at 1x beside it. It is faster at `4x` on an Intel N97, but on a phone it takes more processor time than `Accurate`, and
   not every game is faster ([Performance](docs/performance.md#measured-results)): what limits it there is open.
8. **More platforms.**

It is complete when it keeps all of
[the commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md).
`docs/status.md` lists those it does not keep yet.
