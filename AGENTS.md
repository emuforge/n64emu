# n64emu: rules for agents and humans

n64emu is a Nintendo 64 emulator core in Rust, part of
[emuforge](https://emuforge.org). Start from the
[harness](https://github.com/emuforge/harness): it has
[the ten commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md)
that every core keeps, the
[spec](https://github.com/emuforge/harness/blob/main/guides/spec.md) every
emulator meets, the
[rules](https://github.com/emuforge/harness/blob/main/guides/rules.md), how an
emulator is
[written from scratch](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md) with ported parts, and
how it is tested with
[movies](https://github.com/emuforge/harness/blob/main/guides/movies.md), and how
[cores and front ends](https://github.com/emuforge/harness/blob/main/guides/frontends.md)
work together. They all hold here. MUST, SHOULD and MAY are used as in RFC 2119.

- Keep `docs/` (including `docs/overview.md`, `docs/using.md`, `docs/status.md`, `docs/features.md`,
  `docs/development.md`, `docs/releasing.md`, `docs/releases.md`, `docs/architecture.md`,
  `docs/performance.md`, `docs/savestates.md`, `docs/how-it-was-made.md`, and `docs/hw/*.md`) and
  `ROADMAP.md` in sync with code changes in the same piece of work (no HTML, no em dashes, no
  per-game compatibility counts, verified with `forge-docs check .`). Always update
  `docs/releases.md` on `main` before cutting a version tag
  ([documentation](https://github.com/emuforge/harness/blob/main/guides/documentation.md)).
- **n64emu is written from scratch,** from public documentation and tests, and is MPL-2.0. **Four parts are ported,**
  as an owner decided, each in a crate of its own: `n64-rdp` (from paraLLEl-RDP, MIT), `n64-rdp-raster` (from RT64, MIT), `n64-rsp`
  (from ares, ISC) and `n64-cic-6105` (from X-Scale's algorithm for the 6105's answer, BSD-2-Clause).
  No other emulator's source is read. `ATTRIBUTION.md` names what everything rests on. Nothing is ported before
  it is there, and the bases' projects are not contacted.
- **Those who port one of these crates write nothing else, and those who write the rest do not open the crates' source,**
  but for their public interface, their README and `ATTRIBUTION.md`. Nobody changes sides.
- **Nothing under the GPL or LGPL is used or ported.**
- **No BIOS, boot ROM or firmware is needed, shipped or used in a test.** What the PIF does when the console starts is our own
  code. A cartridge's own boot code (IPL3) is part of the game, and runs as it is. The PIF's own program can be watched, never
  read ([how](https://github.com/emuforge/harness/blob/main/guides/firmware.md)): from a dump of a developer's own console, behind a `firmware` feature of the developer program with
  forge's `forge-firmware`, which `n64emu-dev` does not have yet.
- **Exact means checked.** A value that no document or measurement gives is a named guess in the code and in `docs/status.md`.

## Code

- Every crate has `#![forbid(unsafe_code)]`. A crate that cannot is named here,
  with the reason, and each `unsafe` block says why it is sound.
  - `crates/n64-jit` runs the code that Cranelift writes, and calls it.
  - `crates/n64-vr4300-jit` maps executable memory and calls x86-64 machine code
    emitted for the optional fast HLE CPU dynarec on x86-64 Unix hosts.
  - `apps/n64emu` has `#![deny(unsafe_code)]` with one exception: `android_main`
    is `#[unsafe(no_mangle)]`, as Android's activity finds the app by that name.
- `crates/n64emu-core` is a core that others build on, through emuforge's own
  interface. It has no code for libretro or any other front end. Its settings are
  data. A game can be unloaded and another loaded, and several cores can run at
  once.
- It is published as one binary for each platform: standalone, `--core`, a library
  with the C API, and a libretro core. How it is started decides which. The modes
  the app's [basics](https://github.com/emuforge/harness/blob/main/guides/frontends.md#the-basics),
  the menu, the wrapping and the button mapping are forge's, and n64emu has none of its own.
  The core only gives its controllers and
  their default mapping, as data. The menu overlay is on in standalone mode only.
- The core has the
  [base](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-base)
  and stays pure. If it is a stepped core, that has rewind and fast forward, from
  forge. Anything else (HD textures, shaders, frame rate changes, cheats) is an
  [extra](https://github.com/emuforge/harness/blob/main/guides/commandments.md#extras):
  welcome as an optional crate that plugs in, here in `extras/<name>` (with its
  own workspace and lock file) or elsewhere. Nothing in `crates/` depends on it.
- There is one
  [standard build](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-standard-build),
  and its speed is measured automatically. No Cargo feature or environment
  variable may change what it does or how fast it is. **Switches that development
  or sweeps need are kept.** They are off by default, documented with the tests, and
  in no build that is published or measured.
- The core is deterministic. It reads no clock, random source, file or
  environment variable.
- Savestates use forge's `forge-state`. Each section has a version, and older ones are
  still read. A test records each layout.
- Emulate the hardware. Never recognise a game to treat it specially.
- No guessed behavior: a comment says what it rests on (the base, a hardware
  test, a document).
- `//!` on every module and `///` on every public item. Comments say what is
  true now, not how it came to be.

## Tests

- Named as a sentence that must be true. A fix has a test that fails without it.
  No test is weakened to make a check pass.
- A part from scratch is done when its documents, its tests and test programs agree. A ported one is done when it agrees with its base. Test programs are in git only with a license that
  allows it, which goes beside them.
- A test that needs a person's own game passes, with a printed note, when it is
  not there.

- Each ported part is
  [compared with its base](https://github.com/emuforge/harness/blob/main/guides/playbooks/compare-with-base.md),
  and the app is
  [tested as a player sees it](https://github.com/emuforge/harness/blob/main/guides/playbooks/test-app.md).

## Working

- What knows no console and the next emulator needs is made in forge or the
  harness, in the same piece of work, and not here.
- Commit each milestone as it is built once its tests pass. Never squash or
  bundle unrelated changes into a single commit.
- `tools/check.sh` (format, clippy, tests, bins, licenses, markdown) MUST pass
  before every push. Say which checks ran, and which did not.
- Documentation and comments describe what is there, without diaries.
- No AI attribution lines in commits. No comparison with another project.
