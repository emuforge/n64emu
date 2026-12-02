# Status

What works today, and what does not. `ROADMAP.md` says what comes next.

**No game runs yet.** These parts are written, and each is tested by itself. **The processor has its floating point arithmetic, and the rest is not joined.** Nothing was compared with a console:

- **The processor's interpreter,** from NEC's manual: tested with its own programs, and cut into pieces in many ways with the same result. What the manual does not say is a
  [named guess](hw/cpu.md), and the multiplication bug of early consoles is missing.
- **Floating point arithmetic:** agrees with exact calculations. Nine choices are [guesses](hw/fpu.md#what-is-a-guess).
- **The RSP's interpreter,** a port: it agreed with ares wherever the two were compared. [The RSP](hw/rsp.md) says what was not compared and what is not known. It is not fast yet.
- **The RDP and the VI's filters,** a port, on Vulkan: the same bytes as the original in our own 63 lists of commands, except where the original has no defined result or its noise is not used,
  and the same on two drivers (Intel Arc and llvmpipe). **It is not joined to the console yet.** Registers of the VI that change by line are not ported ([the RDP](hw/rdp.md)).
- **Cartridges and the PIF:** file formats, saves, controllers, the clock and the state in which a game starts. Each is tested by itself, and **no game was started with them.** Not everything about that state is known,
  the 6105 and 7105 challenge is not answered, SRAM of more than 32 KB cannot be saved in full, and Controller Paks have one bank
  ([cartridges](hw/cartridges.md), [the PIF](hw/controllers-and-pif.md)).

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 1 to 9 | everything: nothing runs yet |
