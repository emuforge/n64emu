# n64emu

A Nintendo 64 emulator core in Rust, part of [emuforge](https://emuforge.org). It is our own implementation, written from
public documentation and tests, with three parts that are ported. These pages are for people who play with it, build it and work
on it, and for anyone who wants to know how the Nintendo 64 works.

- [Status](status.md): what works today, and what does not
- [Features](features.md): the base and the console's hardware, and what is there
- [How it was made](how-it-was-made.md): from the survey to today, with the sources, the tests and what the work taught
- [Development](development.md): how to build, run, check and test it, and the tools for developers
- [Architecture](architecture.md): how it is put together, and how its parts run and talk to each other
- [The scheduler](hw/scheduler.md): who runs when, and how long each call into a part runs
- [The hardware](hw/README.md): the whole console at a glance, and a page for each part
