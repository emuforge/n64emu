# Attribution

**n64emu is our own implementation, written from public documentation and tests,** and not a port of an emulator.
**Two parts are ported,** each in a crate of its own, and named below. Our code is MPL-2.0 (`COPYING`). It is not
called a clean room: AI agents write it with a person, and what they learned in their training cannot be ruled out.
[The harness](https://github.com/emuforge/harness/blob/main/guides/from-scratch.md) says how it is made.

It rests on the research of many people. They have no part in n64emu: please report its problems here, and not to them.

## Not used

- The source of any other emulator of this console, but for the two ported parts.
- Leaked or confidential documents, with the console maker's development kits and manuals among them.
- Dumps, disassemblies and decompilations of the PIF's boot program, the security chips and the cartridges' boot code.

## What is ported

| Crate | From | License | Commit | What |
|---|---|---|---|---|
| `crates/n64-rdp` | [paraLLEl-RDP](https://github.com/Themaister/parallel-rdp-standalone), by Hans-Kristian Arntzen (Themaister) | MIT | `388d70f5835b352d841d9d9e5a08c5de01470f41` of its standalone version | the RDP and the VI's filters, with their shaders. Its noise is our own. [Its credits](crates/n64-rdp/ATTRIBUTION.md) name the files, the license and what was changed |
| `crates/n64-rsp` | the RSP of [ares](https://github.com/ares-emulator/ares), by Near, Giovanni Bajo, invertego and others | ISC | `1875ec6ec4942e162b1ac84ed482dc8d960ed69f` | the RSP's interpreter, its timing, DMA and registers. [Its credits](crates/n64-rsp/ATTRIBUTION.md) name everyone, the files and the license |

Each crate's own `ATTRIBUTION.md` has its authors, notices and details, once there is code from them. Those who
port one of them write no code outside it.

## Documents and tests

| What | By | Used for |
|---|---|---|
| VR4300 User's Manual, U10504EJ7V0UM00 | NEC | the processor, with its floating point unit |
| [n64brew.dev](https://n64brew.dev), the pages that the [hardware pages](docs/hw/README.md) name (CC BY-SA 4.0). Only facts were taken, and no text, table or code | its contributors | the cartridge, the joybus, the PIF, the security chips and the memory map |
| libdragon's IPL3 (`boot/`), at `f26e1c16145e4d6ad7e391e1306513d684083c02` (Unlicense) | Giovanni Bajo, and for `cleanup.c` thekovic | facts only: where its boot code starts, and which registers hold the boot flags and the seed. No code is used. libdragon does not say where these facts come from |
