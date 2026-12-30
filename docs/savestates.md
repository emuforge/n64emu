# Savestates

n64emu supports full-machine savestates between frames across Accurate (LLE) and Fast (HLE) CPU
and RSP modes, exposed through `Console::save_state` and `Console::load_state`
(`crates/n64emu-core/src/console.rs`, `crates/n64emu-core/src/machine.rs`). The standalone app
provides ten slots per game (`F2` save, `F4` load, `F6`/`F7` select slot) with thumbnail pictures
and `--state N|FILE` boot support.

## File format and sections

When written to disk by `forge-app`, raw core savestate bytes are wrapped by `forge_state::pack`:

- **Magic:** 8-byte header `EMUFORG\x01`.
- **Envelope section:** `FILE` (version 1) containing the emulator name (`"n64emu"`), game ID
  (FNV-1a hash of the ROM normalized to big-endian `.z64` byte order), and an FNV-1a checksum of
  the payload.
- **Core stream:** uncompressed little-endian `forge-state` sections in fixed order.

Core sections written by `Machine::save_state`:

| Order | Tag | Current version | Owning crate | Contents |
|---|---|---|---|---|
| 1 | `CONS` | 1 | `n64emu-core` | Console region (`Region::Ntsc`, `Pal`, `Mpal`) and RDRAM size (`4 MiB` or `8 MiB`) |
| 2 | `CPU ` | 1 | `n64-vr4300` | VR4300 GPRs, HI/LO, PC, delay slot, CP0 registers, TLB, I-cache and D-cache, FPU registers and FCR31, write buffer, pipeline, and cycle state |
| 3 | `HALT` | 1 | `n64emu-core` | CPU frozen flag (set when PIF halts the processor) |
| 4 | `RSP ` | 1 | `n64-rsp` | RSP IMEM/DMEM, scalar/vector registers, accumulators, flags, SP registers, DMA state, and cycle state |
| 5 | `TIME` | 1 | `n64emu-core` | Master clock `now`, `frame_began`, and `frame_limit` |
| 6 | `RI  ` | 1 | `n64emu-core` | RDRAM Interface registers and RDRAM chip configuration |
| 7 | `MI  ` | 1 | `n64emu-core` | MIPS Interface mode, interrupt pending, and interrupt mask registers |
| 8 | `PI  ` | 1 | `n64emu-core` | Peripheral Interface registers and DMA state |
| 9 | `SI  ` | 1 | `n64emu-core` | Serial Interface registers and PIF DMA state |
| 10 | `AI  ` | 1 | `n64emu-core` | Audio Interface FIFO, DAC rate, and DMA state |
| 11 | `VI  ` | 1 | `n64emu-core` | Video Interface registers, current scanline, and field state |
| 12 | `DPC ` | 1 | `n64emu-core` | RDP command interface registers and command buffer pointers |
| 13 | `CART` | 1 | `n64-cart` | Cartridge parallel/save controller state, SRAM, and FlashRAM contents |
| 14 | `PIF ` | 1 | `n64-pif` | 64-byte PIF RAM, joybus channels, CIC state, reset/NMI timers, plugged port accessories (including Controller Pak data), EEPROM, and joybus RTC |
| 15 | `RDP ` | 1 | `n64-rdp` | RDRAM ninth bits (`size / 8` bytes), 4 KiB TMEM, and RDP command/combiner/blender/tile registers (`PRDP` v2 on WebAssembly `PacketRdp`, `NRDP` v1 in headless no-RDP test builds) |
| 16 | `RAM ` | 1 | `n64emu-core` | Full RDRAM bytes (`4 MiB` or `8 MiB`, matching `CONS`) |

Cross-platform portability: desktop (`RDP `), WebAssembly (`PRDP`), and headless (`NRDP`) backends
accept each other's section 15 tags cleanly (skipping the alternate RDP section and starting the
host RDP from power-on defaults while restoring the full CPU, RSP, VI, PIF, cartridge, and `RAM `
sections), and `forge_app::Library::load` automatically unpacks `EMUFORG` `.state` slot wrappers
so savestates move freely between desktop, mobile, WebAssembly, and `emuserver`.

Not stored in a savestate: the ROM image, host Vulkan objects/pipelines/caches, RSP JIT compiled
code or hot-code lists (`hot/`), RDP shader lists (`shaders/`), CPU fastmem translation caches,
and the in-flight audio output buffer.

Persistent battery saves (`saves/<game id>.sav`) also use `forge-state`, wrapping `CSAV` (v1,
`n64-cart`), `PSAV` (v1, `n64-pif`), and `KCIC` (v1, `n64-pif` cached CIC chip) inside a `SAVE`
(v1, `n64emu-core`) section.

## Save and load protocol

### Saving

1. `Bus::catch_up` advances all lazy subsystems to the current cycle, `rsp.drain_hle` flushes any
   in-flight RSP HLE work, and `memory.finish()` drains all pending Vulkan RDP commands so RDRAM,
   ninth bits, and TMEM reflect exact architectural state.
2. `Machine::state` writes all 16 sections in order into `StateIo`.

### Loading

1. `forge_state::check` validates section framing before mutating live state.
2. All 16 sections are read into temporary structures (`ReadCpu`, `Devices`, `Cart`, `Pif`,
   `RdpState`, `RAM `). `CONS` rejects states from a different region or RDRAM size, and trailing
   bytes past `RAM ` are rejected.
3. `Devices::is_sane` and `Processor::fits` / `Rsp::fits` verify clock synchronization invariants.
4. Only after every check succeeds does `Machine::load_state` commit the new state, flush CPU
   fastmem caches (`fastmem.forget()`), upload restored RDRAM/TMEM/ninth bits into `n64-rdp`, and
   re-queue late-picture presentation if active.
5. `Console::load_state` returns a `Loaded` struct carrying copies of the previous cartridge save
   and Controller Pak contents so the front end can preserve backups beside the save files before
   updating them.

## Versioning and compatibility rules

- Every section carries a `u16` version. Appending fields requires incrementing that section's
  version while keeping deserialization support for older versions.
- Unit tests across `n64-vr4300`, `n64-rsp`, `n64-cart`, `n64-pif`, `n64-rdp`, and `n64emu-core`
  verify round-trip state fidelity and rejection of wrong sizes or corrupt streams.

## Limitations

- **Save-backup copies on load:** Because `PIF ` includes the advancing joybus clock, loading a
  state differs from the current save and causes `forge-app` to write a safety backup
  (`saves/*.before-state-*.sav`) even on titles without a clock.
- **Controller Pak state on load:** `PIF ` stores plugged Controller Pak contents, so loading a
  state restores whatever pak state existed when the state was saved (with previous pak data
  backed up via `Loaded::paks_before`).
- **Savestates of CIC-6105 games made with 0.1.2 or older:** their RDRAM has the RSP start program in the form that does damage
  ([why](hw/controllers-and-pif.md#the-rsps-registers-after-a-6105s-boot)), so it still can damage the game after such a state is loaded.
- **GPU failure halt:** If Vulkan encounters a fatal device error during `load_state` or normal
  execution, further frames and savestate writes are halted until reset or a clean state reload.
