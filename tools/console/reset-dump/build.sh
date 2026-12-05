#!/usr/bin/env bash
# Builds the reset dump (dump.S) into a ROM whose boot code it is, with tools that need no N64 toolchain: clang and
# ld.lld (LLVM 19) for MIPS III, big-endian, and python3.
#
#   tools/console/reset-dump/build.sh      writes target/console/reset-dump-unsigned.z64
#
# The ROM is 1 MiB: 80371240h, the name N64EMU RESET DUMP at 20h, and our boot code at 40h. The console runs it only
# once its last two words (FF8h and FFCh) make the checksum of the chip that started the console, and no tool for that
# is in this repository (docs/development.md says how it was done). One signature is kept here, for the 6105: when the
# unsigned ROM is the one that was signed, byte for byte, it also writes reset-dump-6105.z64 and its first 4 KiB,
# reset-dump-6105-4k.z64, which is what is uploaded over a running game. Any change to dump.S needs a new signature
# (4 h 33 min on one Intel Arc), and then its two words go here.
#
# Exit status: 0 built, 4 a tool is missing, 1 anything else.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
out=${N64_MEASURE_OUT:-$root/target/console}
clang=${CLANG:-clang-19}
lld=${LD_LLD:-ld.lld-19}
objcopy=${LLVM_OBJCOPY:-llvm-objcopy-19}

for tool in "$clang" "$lld" "$objcopy" python3; do
  command -v "$tool" >/dev/null || { echo "build: missing tool: $tool (clang, lld and llvm 19, and python3)" >&2; exit 4; }
done
mkdir -p "$out"
"$clang" --target=mips-unknown-none-elf -march=mips3 -mabi=32 -EB -mno-abicalls -fno-pic -G0 -c "$here/dump.S" -o "$out/reset-dump.o"
"$lld" -EB -T "$here/ipl3.ld" --no-check-sections "$out/reset-dump.o" -o "$out/reset-dump.elf"
"$objcopy" -O binary "$out/reset-dump.elf" "$out/reset-dump.bin"
python3 - "$out/reset-dump.bin" "$out/reset-dump-unsigned.z64" <<'PY'
import sys
code = open(sys.argv[1], "rb").read()
# The boot code ends before the saved words at E00h and the two words that signing changes
assert len(code) <= 0xE00 - 0x40, f"the boot code is {len(code):#x} bytes"
rom = bytearray(1 << 20)
rom[0:4] = bytes.fromhex("80371240")
rom[0x20:0x34] = b"N64EMU RESET DUMP   "
rom[0x40 : 0x40 + len(code)] = code
open(sys.argv[2], "wb").write(rom)
PY
echo "build: $out/reset-dump-unsigned.z64"

# The words that ipl3hasher-new found on 2026-12-04 for this ROM (Y=00012A32 X=38D7BD0D), and the ROM that they are for
signed_for=fff220c71e00b55254532b99e9339395052e48ab584808e477bb6a53bc0c9509
if [[ $(sha256sum "$out/reset-dump-unsigned.z64" | cut -d' ' -f1) == "$signed_for" ]]; then
  python3 - "$out/reset-dump-unsigned.z64" "$out/reset-dump-6105.z64" "$out/reset-dump-6105-4k.z64" <<'PY'
import sys
rom = bytearray(open(sys.argv[1], "rb").read())
rom[0xFF8:0x1000] = bytes.fromhex("00012A32 38D7BD0D")
open(sys.argv[2], "wb").write(rom)
open(sys.argv[3], "wb").write(rom[:0x1000])
PY
  echo "build: $out/reset-dump-6105.z64 and $out/reset-dump-6105-4k.z64, signed for the 6105"
else
  echo "build: dump.S changed since it was signed, so it has to be signed again (docs/development.md)" >&2
fi
