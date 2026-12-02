# The hardware

A page for each part of the Nintendo 64 and each format of its games, such as a processor,
the picture, sound, cartridges or discs, and controllers. Each
one says what the part does, how n64emu emulates it, where its facts are from, and what
is missing or a guess. Add it to `SUMMARY.md`, and list it here.

- [The processor](cpu.md): the VR4300, with its time, caches, TLB and exceptions
- [Floating point arithmetic](fpu.md): what the processor's floating point unit gives
- [The RSP](rsp.md): the processor for sound and geometry, which is a port
- [The RDP and the VI's filters](rdp.md): drawing on Vulkan, which is a port
- [Cartridges](cartridges.md): file formats, ROM, SRAM and FlashRAM, and how the kind of save is found
- [Controllers and the PIF](controllers-and-pif.md): the joybus and its devices, EEPROM, the clock, and how a game starts
- [Memory and the bus](memory-and-bus.md): RDRAM, MI, RI, the map, and how long accesses take
- [PI, SI and AI](pi-si-ai.md): the cartridge's bus, the serial bus, and sound
- [The VI and the RDP's command interface](vi-and-dpc.md): lines, fields and pictures, and how commands reach the RDP
- [The scheduler](scheduler.md): who runs when, and how long its calls into each part run, with the counts of four games
