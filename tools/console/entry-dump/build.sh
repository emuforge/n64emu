#!/usr/bin/env bash
# Builds the entry dump (entry.S) and puts it behind a game's own header and boot code, with tools that need no N64
# toolchain: clang and ld.lld (LLVM 19) for MIPS III, big-endian, and python3.
#
#   tools/console/entry-dump/build.sh GAME.z64      writes target/console/entry-dump-nocheck.z64
#
# The image is the game's first 4 KiB (its header and its boot code, read from the owner's file, which is not changed),
# then our program at ROM 1000h, padded to 1 MiB + 4 KiB. **It is the owner's game data: it stays on their machine and
# their cart, and is never committed.** Its header still has the game's own check code at 10h, which does not fit our
# program: the boot code refuses it until the check code is made again (docs/development.md says how).
#
# Exit status: 0 built, 4 a tool is missing, 1 anything else.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
out=${N64_MEASURE_OUT:-$root/target/console}
clang=${CLANG:-clang-19}
lld=${LD_LLD:-ld.lld-19}
objcopy=${LLVM_OBJCOPY:-llvm-objcopy-19}
game=${1:?usage: build.sh GAME.z64 (big-endian)}

for tool in "$clang" "$lld" "$objcopy" python3; do
  command -v "$tool" >/dev/null || { echo "build: missing tool: $tool (clang, lld and llvm 19, and python3)" >&2; exit 4; }
done
mkdir -p "$out"
"$clang" --target=mips-unknown-none-elf -march=mips3 -mabi=32 -EB -mno-abicalls -fno-pic -G0 -c "$here/entry.S" -o "$out/entry-dump.o"
"$lld" -EB -T "$here/game.ld" --no-check-sections "$out/entry-dump.o" -o "$out/entry-dump.elf"
"$objcopy" -O binary "$out/entry-dump.elf" "$out/entry-dump.bin"
python3 -I - "$game" "$out/entry-dump.bin" "$out/entry-dump-nocheck.z64" <<'PY'
import sys
with open(sys.argv[1], "rb") as f:
    head = f.read(0x1000)
assert head[:4] == bytes.fromhex("80371240"), "the game has to be in the console's byte order (.z64)"
assert int.from_bytes(head[8:12], "big") == 0x80000400, "our program is linked at 80000400h: the game's entry has to be there"
code = open(sys.argv[2], "rb").read()
image = bytearray(0x101000)
image[:0x1000] = head
image[0x1000 : 0x1000 + len(code)] = code
open(sys.argv[3], "wb").write(image)
PY
chmod 600 "$out/entry-dump-nocheck.z64"
echo "build: $out/entry-dump-nocheck.z64 (private: it has the game's boot code)"
