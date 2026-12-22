#!/usr/bin/env bash
# Builds one of our measurement programs into a ROM that boots on a console and in emulators, with tools that need
# no N64 toolchain: clang and ld.lld (LLVM 19) for MIPS III, big-endian, and python3.
#
#   tools/console/build.sh [PROGRAM]       PROGRAM is m1 (the default), m2 or m3; writes target/console/PROGRAM.z64
#
# The ROM is libdragon's own IPL3 (Unlicense, prebuilt and signed for CIC 6102 by libdragon), followed by our ELF
# file at a 256-byte boundary, as libdragon's boot/README.md says. The IPL3 is not in this repository: it is read from
# $N64_IPL3, or from $N64_TESTS/libdragon-ipl3/r10/ipl3_prod.z64, which tools/tests/fetch.sh downloads.
# tools/tests/ipl3.py has to recognise it as one of libdragon's production builds, or nothing is built.
#
# Exit status: 0 built, 4 a tool or the IPL3 is missing, 1 anything else.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
program=${1:-m1}
out=${N64_MEASURE_OUT:-$root/target/console}
clang=${CLANG:-clang-19}
lld=${LD_LLD:-ld.lld-19}
objdump=${LLVM_OBJDUMP:-llvm-objdump-19}

for tool in "$clang" "$lld" "$objdump" python3; do
  command -v "$tool" >/dev/null || { echo "build: missing tool: $tool (clang, lld and llvm 19, and python3)" >&2; exit 4; }
done
[[ -f "$here/$program.c" ]] || { echo "build: no program $program ($here/$program.c)" >&2; exit 1; }
if [[ -z "${N64_IPL3:-}" ]]; then
  [[ -n "${N64_TESTS:-}" ]] || { echo "build: set N64_TESTS (tools/tests/fetch.sh fills it) or N64_IPL3" >&2; exit 4; }
  N64_IPL3=$N64_TESTS/libdragon-ipl3/r10/ipl3_prod.z64
fi
[[ -f "$N64_IPL3" ]] || { echo "build: no IPL3 at $N64_IPL3: run tools/tests/fetch.sh libdragon-ipl3" >&2; exit 4; }
verdict=$(python3 -I "$root/tools/tests/ipl3.py" "$N64_IPL3" || true)
[[ "$verdict" == *" libdragon r"*" prod" ]] || { echo "build: $N64_IPL3 is not one of libdragon's production IPL3 builds ($verdict)" >&2; exit 1; }

mkdir -p "$out/$program"
flags=(--target=mips-unknown-none-elf -march=mips3 -mabi=32 -EB -mno-abicalls -fno-pic -G0 -msoft-float
  -ffreestanding -fno-builtin -fomit-frame-pointer -O2 -Wall -Wextra -Werror)
objects=()
sources=(start.S timing.S lib.c "$program.c")
[[ -f "$here/$program.S" ]] && sources+=("$program.S")
for source in "${sources[@]}"; do
  object="$out/$program/${source/./_}.o"
  "$clang" "${flags[@]}" -c "$here/$source" -o "$object"
  objects+=("$object")
done
elf="$out/$program/$program.elf"
"$lld" -EB -T "$here/n64.ld" --no-check-sections -o "$elf" "${objects[@]}"

# Code compiled from C must not use the FPU: if it does, the compiler used it on its own (lib.h says when that was
# seen), and the program is refused. Assembly (.S) uses the FPU only where a program measures it.
if "$objdump" -d --no-show-raw-insn "$out/$program/lib_c.o" "$out/$program/${program}_c.o" | grep -E $'\t(d?mfc1|d?mtc1|lwc1|swc1|ldc1|sdc1|ctc1|[a-z.]+\\.[sd])\t' ; then
  echo "build: the program uses the FPU (above): avoid 64-bit and floating-point types in C" >&2
  exit 1
fi

python3 -I - "$N64_IPL3" "$elf" "$out/$program.z64" "$program" <<'EOF'
import sys
ipl3_path, elf_path, rom_path, program = sys.argv[1:5]
ipl3 = bytearray(open(ipl3_path, "rb").read())
elf = open(elf_path, "rb").read()
# The header's title (20 bytes at 20h). libdragon's README says that its IPL3 does not read the header.
title = f"N64EMU MEASURE {program.upper()}".encode("ascii")[:20].ljust(20, b" ")
ipl3[0x20:0x34] = title
rom = ipl3 + bytes((-len(ipl3)) % 256) + elf
rom += bytes((-len(rom)) % 512)
open(rom_path, "wb").write(rom)
print(f"build: {rom_path} ({len(rom)} bytes, ELF at {len(ipl3) + (-len(ipl3)) % 256:#x})")
EOF
