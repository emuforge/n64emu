# Roadmap

Where n64emu is going. `docs/status.md` says where it is.

1. **The parts**, each with its tests: the processor with its floating point unit, and the two ports (the RSP and the RDP), which are
   compared with their bases.
2. **The console around them**: memory, the cartridge, the devices and starting a game, until the first game can be played.
3. **More games**, with the hardware in the order in which they use it, and measurements from a console for what no document says.
4. **Recompilers** for the processor and the RSP, where a profile shows the need. They match the interpreters exactly. Then the 64DD, after a survey
   of its own.
5. **One binary**, with the modes from forge: standalone, `--core` and the C API,
   then libretro, in forge's standard wrapping. The rest of the base, with button
   mapping (`docs/features.md`).
6. **The lab and the first results.**
7. **Speed** on modest hardware: the core, measured on movies that stay in sync,
   and each mode in use, from the core to the screen. One command measures the
   standard build against the standard in this repository.
8. **More platforms.**

It is complete when it keeps all of
[the commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md).
`docs/status.md` lists those it does not keep yet.
