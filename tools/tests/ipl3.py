#!/usr/bin/env python3
"""Says which of libdragon's own boot programs (IPL3) a ROM file starts with, or that it is none of them.

    tools/tests/ipl3.py ROM...

A ROM's first 4 KiB and more hold its boot program. A test program that may run here has to start with
libdragon's own IPL3 (Unlicense), which the owner allowed for running tests. Any other boot program could be
the console maker's, so a ROM whose boot program is not in the table below is not run.

**It never prints, saves or shows a byte of the ROM.** It compares SHA-256 hashes of the bytes after the
64-byte header (which tools rewrite) with the hashes of libdragon's prebuilt files, and prints only the name
of the one that matches.

The table was made from libdragon's `boot/bin/ipl3_{prod,dev,compat}.z64` at the commits of its releases
(n64brew/libdragon, "ipl3: release rN"). The md5 sum of each `ipl3_prod.z64` was checked against the one in
libdragon's `boot/README.md` (preview `f26e1c16145e`). r1 and r3 are not in it: their files were not found
under that name in the history that was read.

Exit status: 0 when every ROM starts with one of them, 3 when one does not, 2 when a file cannot be read.
"""

import hashlib
import sys

# (release, build, libdragon commit, size of the file, SHA-256 of the file after its first 0x40 bytes)
KNOWN = [
    ("r2", "prod", "4bf4823196ed", 6016, "67ec5c8571455b5c97fb32ab3296e46e56755dadc98401086bb73ed09a160981"),
    ("r2", "dev", "4bf4823196ed", 10983, "0abeb454c953a98b24e7a3df01c15659818cc363e93a2ad269bbce0eb507afb2"),
    ("r4", "prod", "066e5fc39efa", 5992, "29ae526cdbd9daa01cf01da7fe1ec389213d522bedbbd0e2dae182f5c103c29b"),
    ("r4", "dev", "066e5fc39efa", 10927, "aea80e6f666d8ffeb19454a5ebed325ccf6ea16c640e2ee5a53d97cb53e96d8f"),
    ("r4", "compat", "066e5fc39efa", 4096, "3d2c51115e349131ad7fa49bb5a54f88a004a5ca8b64d3fae58c013ca3627d0f"),
    ("r5", "prod", "42db7207454d", 6288, "1c94b3d149a9c13827e167f4b510fa5bc7653c093281c8a4a6ebd656b31de275"),
    ("r5", "dev", "42db7207454d", 11303, "f69b663a95038e4538df1e0109ed7f770b58f2f315667ace41ca9a04992eb11e"),
    ("r5", "compat", "42db7207454d", 4096, "9af0e628caa33b2b130b4b986a7f0bbfb6e03e6f94451822e50e2fd553dbb614"),
    ("r6", "prod", "3d16a077290d", 6288, "ef734cd69d8887caa29ab14544fbe20fa19cf5560ca34961ee9c9043d3bd3538"),
    ("r6", "dev", "3d16a077290d", 11367, "13f1c2947e05fdfe9524cd523f517d5819e5bfbccd51fe90ada031352a4911ba"),
    ("r6", "compat", "3d16a077290d", 4096, "acd33ba0d9f78ab86fa4aef9582d42b3a10455fb0eba5ffe5bd7c47a8c423826"),
    ("r7", "prod", "49edb42f6441", 6336, "1027ecc8e5837f7f35a9b70ecf99d6aa4a69c56cb78819b0561aa7a9d70711eb"),
    ("r7", "dev", "49edb42f6441", 11367, "13f1c2947e05fdfe9524cd523f517d5819e5bfbccd51fe90ada031352a4911ba"),
    ("r7", "compat", "49edb42f6441", 4096, "b7b90ea4ac8bc5a3da59bce3dd5cfab1c51a021c3bca13b6e122b24281001c82"),
    ("r8", "prod", "ee6ad9862585", 6344, "4bb3b85be13e4856a26e7c4d6106dc526191b3563922c83346fa8b6821b91a11"),
    ("r8", "dev", "ee6ad9862585", 11575, "f203868ce5e55c766c356befc8c73e605963241454eb9fb785de2657b669f138"),
    ("r8", "compat", "ee6ad9862585", 4096, "f716a90b1d36ec4253d096790791256d3543455e54473a755ff8c3d1199b15d5"),
    ("r9", "prod", "0fbf90ad1d39", 6444, "3afbe58bb63f0f6fbd34d5138677222b7b27085bb30dc89296f57ae42adecc20"),
    ("r9", "dev", "0fbf90ad1d39", 11816, "eea8eaa3e7cc5d77245dedcf30c60f13a1573dda3d31c6b18e86ff340482c8e0"),
    ("r9", "compat", "0fbf90ad1d39", 4096, "8785c26e096c549b556c846c10ed0e80b8f76ef9deda3b1b164c616c8eb629c4"),
    ("r10", "prod", "924c9fd590f6", 6444, "587926030874012808dc2645a2eae0106b180f24892154eaded270ae3abbfcc9"),
    ("r10", "dev", "924c9fd590f6", 6444, "ba639aafb3fd077e059076d36932b25416c35fe6522a19d19c8cd300309081bb"),
    ("r10", "compat", "924c9fd590f6", 4096, "92c97cadda08d1a73c22ed81da850fbca8e821ea61c1c6420e8ed0b40e862204"),
]


def which(rom: bytes):
    """The (release, build) of libdragon's IPL3 that the ROM starts with, or None."""
    for release, build, _commit, size, digest in KNOWN:
        if len(rom) >= size and hashlib.sha256(rom[0x40:size]).hexdigest() == digest:
            return release, build
    return None


def main(paths):
    status = 0
    for path in paths:
        try:
            with open(path, "rb") as file:
                rom = file.read()
        except OSError as why:
            print(f"ipl3 {path} unreadable {why.strerror}")
            return 2
        # Only big-endian (.z64) files are compared; the first word says which order a file has
        if rom[:4] != b"\x80\x37\x12\x40":
            print(f"ipl3 {path} not_z64")
            status = 3
            continue
        found = which(rom)
        if found:
            print(f"ipl3 {path} libdragon {found[0]} {found[1]}")
        else:
            print(f"ipl3 {path} unknown")
            status = 3
    return status


if __name__ == "__main__":
    if len(sys.argv) < 2:
        print(__doc__.strip().splitlines()[2].strip(), file=sys.stderr)
        sys.exit(2)
    sys.exit(main(sys.argv[1:]))
