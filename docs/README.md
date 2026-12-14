# n64emu

n64emu is a Nintendo 64 emulator core written in Rust, part of [emuforge](https://emuforge.org).
Most of the console is written from scratch from public documentation and hardware measurements,
with three permissively licensed ported crates for the RDP/VI (`n64-rdp`), the RSP (`n64-rsp`),
and the CIC-6105 challenge algorithm (`n64-cic-6105`).

These pages are built from the `docs/` folder of
[the repository](https://github.com/emuforge/n64emu) at `main`. Per-game test results live in the
[compatibility database](https://emuforge.org/emulators/n64emu/compatibility/), never in these
pages.

## Using and building

- **[Using n64emu](using.md)**: running games, controls, analog stick and pak settings, Vulkan
  GPU selection, extras, data directory, platform notes, and libretro / `forge-c` usage.
- **[Status](status.md)**: implemented console hardware, apps and front ends, commandments
  remaining, and known gaps and guesses.
- **[Features](features.md)**: emuforge base features, Nintendo 64 hardware coverage, and optional
  extras.
- **[Development](development.md)**: building, Vulkan setup, `tools/check.sh`, `n64emu-dev`, HLE
  lockstep verification, test programs, and console measurement tools.
- **[Releasing](releasing.md)**: CI workflows, published artifacts for each platform, MoltenVK
  packaging, build attestation, and local release builds.
- **[Releases](releases.md)**: versioned release notes and milestone summaries.

## Design

- **[Architecture](architecture.md)**: crates, timing, synchronization, zero-copy GPU presentation,
  and front-end integration.
- **[Performance](performance.md)**: wait-loop skipping, RSP lookahead and JIT, MoltenVK/Vulkan
  RDP optimizations, optional CPU/RSP HLE modes, and verification methods.
- **[Savestates](savestates.md)**: `forge-state` file wrapper, ordered section table, save-file
  preservation on load, and versioning rules.
- **[How it was made](how-it-was-made.md)**: survey, sources, real-console measurements, build
  order, and caveats.
- **[The scheduler](hw/scheduler.md)**: how the VR4300, RSP, and RCP advance and synchronize.

## Hardware and formats

- **[The hardware](hw/README.md)**: system map linking [The processor](hw/cpu.md),
  [Floating point arithmetic](hw/fpu.md), [Memory and the bus](hw/memory-and-bus.md),
  [The RSP](hw/rsp.md), [The RDP and the VI's filters](hw/rdp.md),
  [The VI and the RDP's command interface](hw/vi-and-dpc.md), [PI, SI and AI](hw/pi-si-ai.md),
  [Cartridges](hw/cartridges.md), and [Controllers and the PIF](hw/controllers-and-pif.md).

n64emu is licensed under MPL-2.0, with MIT, ISC, and BSD-2-Clause ported crates. Full credits are
in [Attribution](../ATTRIBUTION.md). No game or proprietary console ROM data is included.
