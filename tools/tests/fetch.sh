#!/usr/bin/env bash
# Downloads, or builds, the test programs that n64emu may run, at their recorded commits, into $N64_TESTS.
#
#   N64_TESTS=/path tools/tests/fetch.sh [NAME...]     with no NAME, all of them
#
# NAME is one of: libdragon-ipl3 nemu64-test snapper64 n64-cpu-tests rsp-inval-instrs savetest rdp-timing
# docs/development.md ("Test programs") has each one's license, what it bundles, and why it may be used.
#
# - Nothing here is ever committed to n64emu. Each test is in a folder of its own under $N64_TESTS.
# - Every ROM is checked with tools/tests/ipl3.py: one that does not start with libdragon's own IPL3 is moved
#   into a folder called refused/ and never run (its boot program could be the console maker's).
# - Building runs other people's build files (cargo, make), as their README says. Read docs/development.md first.
# - Clones fetch one commit only, and their remote is removed afterwards.
#
# Exit status: 0 all done, 4 a tool that is needed is missing (the message says which, and how it is installed;
# install nothing without the word of the person whose machine it is), 1 anything else.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
: "${N64_TESTS:?set N64_TESTS to the folder for downloaded tests}"
mkdir -p "$N64_TESTS"
status=0

missing() { echo "fetch: $1 needs $2. To install it (only with the word of the person whose machine it is): $3" >&2; status=4; }

download() { # URL FILE: downloads once
  [[ -s "$2" ]] && return 0
  mkdir -p "$(dirname "$2")"
  curl -fsSL -A generic-client -o "$2.part" "$1"
  mv "$2.part" "$2"
}

clone() { # URL COMMIT FOLDER: one commit, no remote afterwards
  [[ -d "$3/.git" ]] && return 0
  mkdir -p "$3"
  git -C "$3" init -q
  git -C "$3" remote add origin "$1"
  git -C "$3" fetch -q --depth 1 origin "$2"
  git -C "$3" checkout -q FETCH_HEAD
  git -C "$3" remote remove origin
}

check_rom() { # ROM: keeps it only when it starts with libdragon's IPL3
  if python3 -I "$here/ipl3.py" "$1"; then return 0; fi
  mkdir -p "$(dirname "$1")/refused"
  mv "$1" "$(dirname "$1")/refused/"
  echo "fetch: $1 does not start with libdragon's IPL3: moved to refused/, and it is never run" >&2
  status=1
}

libdragon_ipl3() {
  local raw=https://raw.githubusercontent.com/n64brew/libdragon
  local release commit
  while read -r release commit; do
    for build in prod dev compat; do
      # r2 has no compat build
      [[ $release == r2 && $build == compat ]] && continue
      download "$raw/$commit/boot/bin/ipl3_$build.z64" "$N64_TESTS/libdragon-ipl3/$release/ipl3_$build.z64"
    done
    echo "$commit" > "$N64_TESTS/libdragon-ipl3/$release/COMMIT"
  done <<'EOF'
r2 4bf4823196ed494e68d10374b3d32d530710f844
r4 066e5fc39efa5b95e4af8b1151a8eb65fe4ca483
r5 42db7207454de5683376189a81ca1734584395e5
r6 3d16a077290dc7f711ee3c52bb5a453b10164238
r7 49edb42f6441cc4a3dc4b4b74531dab971eaca33
r8 ee6ad9862585576027532c7fe0376f90ab04bbc0
r9 0fbf90ad1d3989a374eb1179f33810dd2a43c117
r10 924c9fd590f6f8757e8be829cd0294139839ed8f
EOF
  python3 -I "$here/ipl3.py" "$N64_TESTS"/libdragon-ipl3/r*/ipl3_*.z64 >/dev/null
}

nemu64_test() {
  # thelemmy/nemu64-test at 9a8b9f7d94ee (MIT). Its own CI built it with nust64 0.4.1, which bundles libdragon's
  # IPL3 r7 (the same git blobs). Those builds (GitHub run 34256763312) can be downloaded until 2026-12-07; after
  # that it is built here, which needs its pinned nightly Rust and nust64.
  local commit=9a8b9f7d94ee2f6f57d7feed70c98c22cdc30e6c folder=$N64_TESTS/nemu64-test
  local name artifact
  for name in base base-cycle-timing; do
    local rom=$folder/ci-9a8b9f7d/$name/n64-systemtest.z64
    [[ -f $rom ]] && { check_rom "$rom"; continue; }
    artifact=$([[ $name == base ]] && echo 10068208947 || echo 10068208099)
    if command -v gh >/dev/null && gh api "repos/thelemmy/nemu64-test/actions/artifacts/$artifact/zip" > "$folder.$name.zip" 2>/dev/null; then
      mkdir -p "$(dirname "$rom")"
      unzip -o -q "$folder.$name.zip" -d "$(dirname "$rom")" && rm -- "${folder:?}.$name.zip"
      check_rom "$rom"
      continue
    fi
    rm -f -- "${folder:?}.$name.zip"
    command -v nust64 >/dev/null || { missing nemu64-test nust64 "cargo +stable install nust64 --version 0.4.1 --locked"; return; }
    rustup toolchain list | grep -q '^nightly-2026-07-16' || {
      missing nemu64-test "Rust nightly-2026-07-16 with rust-src" \
        "rustup toolchain install nightly-2026-07-16 --profile minimal --component rust-src --component rustfmt"; return; }
    clone https://github.com/thelemmy/nemu64-test.git $commit "$folder/src-9a8b9f7d"
    local features=()
    [[ $name == base-cycle-timing ]] && features=(--features "cycle,timing")
    (cd "$folder/src-9a8b9f7d" && CARGO_TARGET_DIR="$folder/target-$name" cargo run --release "${features[@]}")
    mkdir -p "$(dirname "$rom")"
    cp "$folder/target-$name/mips-nintendo64-none/release/n64-systemtest.z64" "$rom"
    check_rom "$rom"
  done
}

snapper64() {
  # HailToDodongo/snapper64 release v1.0.0 (tag commit b39ee7e2657d, MIT). Built by its author with libdragon
  # preview; ipl3.py finds libdragon's IPL3 r10 in it.
  local rom=$N64_TESTS/snapper64/snapper64-v1.0.0.z64
  download https://github.com/HailToDodongo/snapper64/releases/download/v1.0.0/snapper64.z64 "$rom"
  check_rom "$rom"
}

n64_cpu_tests() {
  # Thar0/N64-CPU-Tests at fca9f40600f3 (CC BY-SA 4.0): data files, no program. Their final states were recorded
  # on a console, as its README says.
  local commit=fca9f40600f3bad680235b55d5a6ada486094418 file
  for file in LICENSE.txt README.md addu ddiv ddivu div divu dmult dmultu dsll32 dsll dsllv dsra32 dsra dsrav \
    dsrl32 dsrl dsrlv ldl ldr link lui lwl lwr mult multu sll sllv sra srav srl srlv; do
    [[ $file == *.* ]] || file=${file}_data.bin
    download "https://raw.githubusercontent.com/Thar0/N64-CPU-Tests/$commit/$file" "$N64_TESTS/n64-cpu-tests/$file"
  done
}

libdragon_built() { # NAME URL COMMIT ROM: a test that is built with libdragon's toolchain
  local folder=$N64_TESTS/$1
  if [[ -z "${N64_INST:-}" || ! -x "${N64_INST:-}/bin/mips64-elf-gcc" ]]; then
    missing "$1" "libdragon's toolchain and libdragon (preview f26e1c16145e) in \$N64_INST" \
      "see docs/development.md, \"What the owner installs\""
    return
  fi
  clone "$2" "$3" "$folder/src-${3:0:8}"
  make -C "$folder/src-${3:0:8}" N64_INST="$N64_INST"
  check_rom "$folder/src-${3:0:8}/$4"
}

all=(libdragon-ipl3 nemu64-test snapper64 n64-cpu-tests rsp-inval-instrs savetest rdp-timing)
(($# == 0)) && set -- "${all[@]}"
for name in "$@"; do
  case $name in
    libdragon-ipl3) libdragon_ipl3 ;;
    nemu64-test) nemu64_test ;;
    snapper64) snapper64 ;;
    n64-cpu-tests) n64_cpu_tests ;;
    rsp-inval-instrs) libdragon_built rsp-inval-instrs https://github.com/sauraen/rsp_inval_instrs.git \
      25b99a46714924752ee844e900ce57b51c33a4a5 rsp_inval_instrs.z64 ;;
    # The savetest.z64 in that repository was built in 2022, before libdragon had its own IPL3: it is never
    # downloaded. It is built again here.
    savetest) libdragon_built savetest https://github.com/meeq/SaveTest-N64.git \
      74235925e30d21f89e68151f554bdb577cdbcf37 savetest.z64 ;;
    rdp-timing) libdragon_built rdp-timing https://github.com/Thar0/RDP-Timing-Tests.git \
      a81ced93b28d51b920b5f9470d0bcc5f03726ae4 rdp_fill_timing.z64 ;;
    *) echo "fetch: not a test: $name (${all[*]})" >&2; exit 1 ;;
  esac
done
exit $status
