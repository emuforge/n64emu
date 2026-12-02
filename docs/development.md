# Development

You need the Rust toolchain that `rust-toolchain.toml` names.

```
cargo build --release
cargo test --workspace
tools/check.sh          # everything CI runs; before every push
tools/check.sh clippy   # only one of its parts: format, clippy, tests, licenses or markdown
```

`tools/check.sh` also needs two tools:

```
cargo install --locked cargo-deny
cargo install --locked --git https://github.com/emuforge/forge forge-docs
```

## The RDP needs Vulkan

The console's RDP runs on Vulkan 1.1. **Without a name, it takes a device that runs on the CPU** (Mesa's llvmpipe, `mesa-vulkan-drivers` on Debian),
and never the first one that it finds. The core reads no environment variable. These are for whoever runs it:

- **Tests:** the core's own tests use a stand-in for the RDP and need no GPU. Those of the real RDP (`real_rdp`) and of the app's layer need a device
  of the CPU type, and print a note and pass without one. To cover the RDP, have llvmpipe there, and keep its tests on it and Mesa's shader cache apart:

  ```
  export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json   # only llvmpipe is seen
  export MESA_SHADER_CACHE_DIR=$PWD/target/shader-cache          # not your own cache
  cargo test --workspace
  ```

- **A real GPU** is chosen by its name, or a part of it that only one device has: `GPU` in the app's menu, `gpu =` in its `settings.txt`, or
  `--gpu NAME` in the developer program. The name that is wrong says which devices there are.

## The app

```
cargo build --release -p n64emu
target/release/n64emu GAME.z64
```

A game is a `.z64`, `.n64` or `.v64` file, or a `.zip` with one. `--help` has the keys and the options, which are forge's for every app. Saves,
states, screenshots, `settings.txt` and `controls.txt` are in `~/.local/share/n64emu`, or in `--data-dir`. **The first start of a game can take some
seconds** while its security chip is found out. It is then kept in the game's save.

To run it without a screen, for a test: `xvfb-run -a target/release/n64emu GAME --frames 120 --screenshot-at 100`, with `WAYLAND_DISPLAY` unset so
that its window opens there.

## The developer program

```
cargo build --release -p n64emu-dev
target/release/n64emu-dev --frames 600 --hashes GAME.z64
target/release/n64emu-dev program:rsp-rounds --cic 6102 --frames 3
```

It has no window and prints only numbers: how the game started, what the RCP did, the processor's stops, and with `--hashes` the hashes of the
memory, the sound, the state and the picture after each frame. The comment at the top of `apps/n64emu-dev/src/main.rs` lists its options, and
`program:NAME` runs one of the core's own test programs.

## The lab

```
cargo build --release -p n64emu-lab
target/release/n64emu-lab identify GAME|FOLDER...
target/release/n64emu-lab sweep GAME|FOLDER... --jobs N --out DIR
```

It is forge's lab of stepped consoles, and `help` lists what it does. It runs only the releases in `apps/n64emu-lab/games.tsv`, each in a process of
its own. `identify` gives the line's first field: the SHA-1 of the game's data in the console's byte order. Its RDP runs on a Vulkan device of the
CPU type, so set `MESA_SHADER_CACHE_DIR` as for the tests.

## This documentation

It is the Markdown in `docs/`, and emuforge.org makes the pages. The harness says
[how it is written](https://github.com/emuforge/harness/blob/main/guides/documentation.md).
