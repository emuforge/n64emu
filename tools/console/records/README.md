# Records from a console

What our own measurement programs (`../m1.c`, `../m2.c` and `../m2.S`) printed on a Nintendo 64, which code
and documentation cite as ``record `m1-2026-12-01` `` and ``record `m2-2026-12-01` ``. The console had an Expansion Pak, and is
thought to be an NTSC one from the US (its board revision is not known), and the programs were sent to it with a SummerCart64, whose USB link brought the
lines back, on 2026-12-01. `../decode.py` turns a record into the values that it measured.

A record is that one console's. Program 2 stopped before its group 8 (64-bit accesses to the VI's registers).
