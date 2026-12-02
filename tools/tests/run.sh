#!/usr/bin/env bash
# Runs the test programs in $N64_TESTS on n64emu-dev, as closed boxes, and says for each whether it could not
# start, failed, passed, or gave no verdict.
#
#   N64_TESTS=/path tools/tests/run.sh [--details] [NAME...]      with no NAME, all of them
#
# tools/tests/fetch.sh puts the programs there. NAME is one of the names in the table below. A log of each run is
# kept in $N64_TESTS/logs/NAME.log (local only: it can hold what a test printed). --details also prints what each
# test printed; without it, only the verdicts are printed. A test's text can contain expected values that
# came from other emulators (docs/development.md says which tests): those are never the source of a rule.
#
# Each line of the result is "test NAME VERDICT [detail]", where VERDICT is:
#   missing          the ROM is not there (run tools/tests/fetch.sh NAME)
#   refused          the ROM does not start with libdragon's own IPL3 (tools/tests/ipl3.py), so it is not run
#   could_not_start  n64emu-dev refused it, stopped with an error before the boot ended, or the boot never ended
#   failed           the test said that something failed
#   passed           the test said that nothing failed
#   record           one of our measurement programs sent a complete record (it measures, and does not judge)
#   no_verdict       it started, but its verdict could not be read (the detail says why)
# The last line is "run: finished ...", and the exit status is 1 if a test failed, 3 if none failed but one could
# not start, 0 otherwise. Only a run whose last line is "run: finished" is complete.
#
# How the verdict is read: from IS-Viewer text, which n64emu-dev prints with --isviewer, as lines that start with
# "isviewer ". That option is a proposal (docs/development.md, "What n64emu-dev needs"); until n64emu-dev has it,
# a test that starts gives no_verdict.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${N64_TESTS:?set N64_TESTS to the folder that tools/tests/fetch.sh filled}"
details=0
if [[ ${1:-} == --details ]]; then details=1; shift; fi

# NAME | ROM (under $N64_TESTS, or @console/PROGRAM for ours) | frames | how its verdict is read
tests=(
  "nemu64-test|nemu64-test/ci-9a8b9f7d/base/n64-systemtest.z64|3000|summary"
  "nemu64-test-cycle-timing|nemu64-test/ci-9a8b9f7d/base-cycle-timing/n64-systemtest.z64|3000|summary"
  "snapper64|snapper64/snapper64-v1.0.0.z64|600|input"
  "rsp-inval-instrs|rsp-inval-instrs/src-25b99a46/rsp_inval_instrs.z64|600|screen"
  "savetest|savetest/src-74235925/savetest.z64|600|screen"
  "rdp-timing|rdp-timing/src-a81ced93/rdp_fill_timing.z64|600|usb"
  "measure-m1|@console/m1|600|record"
)

wanted=" $* "
dev=${N64EMU_DEV:-}
if [[ -z $dev ]]; then
  target=${CARGO_TARGET_DIR:-$root/target}
  (cd "$root" && cargo build --release -p n64emu-dev --locked -j 6 >&2)
  dev=$target/release/n64emu-dev
fi
isviewer=()
usage=$("$dev" 2>&1 || true) # without arguments, n64emu-dev prints its usage and exits 2
if [[ $usage == *--isviewer* ]]; then isviewer=(--isviewer); fi

logs=$N64_TESTS/logs
mkdir -p "$logs"
declare -A count=()
for entry in "${tests[@]}"; do
  IFS='|' read -r name rom frames reader <<<"$entry"
  if (($# > 0)) && [[ $wanted != *" $name "* ]]; then continue; fi
  if [[ $rom == @console/* ]]; then
    rom=${N64_MEASURE_OUT:-$root/target/console}/${rom#@console/}.z64
  else
    rom=$N64_TESTS/$rom
  fi
  verdict='' detail=''
  if [[ ! -f $rom ]]; then
    verdict=missing detail="($rom)"
  elif ! python3 -I "$here/ipl3.py" "$rom" >/dev/null; then
    verdict=refused
  else
    log=$logs/$name.log
    set +e
    "$dev" "${isviewer[@]}" --frames "$frames" --seconds 300 "$rom" >"$log" 2>&1
    code=$?
    set -e
    text=$(sed -n 's/^isviewer //p' "$log")
    # n64emu-dev says that the boot ended when the PIF gets command 08h. Whether libdragon's IPL3 sends it is not
    # known, so text from the test also shows that it started.
    if ((code != 0)) || grep -qE '^result (game|save)' "$log" \
      || { [[ -z $text ]] && grep -q '^boot_ended never' "$log"; } \
      || { [[ -z $text ]] && grep -q '^result error' "$log" && ! grep -q '^boot_ended frame' "$log"; }; then
      verdict=could_not_start detail="($(grep -m1 -E '^(result|boot_ended never)' "$log" || echo "exit $code"))"
    elif ((${#isviewer[@]} == 0)); then
      verdict=no_verdict detail="(n64emu-dev cannot print IS-Viewer text yet)"
    else
      case $reader in
        summary)
          failed=$(grep -oE 'Failed: *[0-9]+' <<<"$text" | tail -1 | grep -oE '[0-9]+' || true)
          tests_run=$(grep -oE 'Tests: *[0-9]+' <<<"$text" | tail -1 | grep -oE '[0-9]+' || true)
          if grep -qiE 'panic' <<<"$text"; then
            verdict=failed detail="(it panicked)"
          elif [[ -z $failed ]]; then
            verdict=no_verdict detail="(no summary line within $frames frames)"
          elif ((failed > 0)); then
            verdict=failed detail="($failed of ${tests_run:-?} failed)"
          else
            verdict=passed detail="(${tests_run:-?} tests)"
          fi
          ;;
        record)
          if python3 -I "$root/tools/console/decode.py" <<<"$text" >/dev/null; then verdict=record
          else verdict=no_verdict detail="(no complete record)"; fi
          ;;
        input) verdict=no_verdict detail="(it waits for a button press: n64emu-dev has no input yet)" ;;
        screen) verdict=no_verdict detail="(it shows its result on the screen only)" ;;
        usb) verdict=no_verdict detail="(it sends its result over a flashcart's USB)" ;;
      esac
    fi
    if ((details)) && [[ -n $text ]]; then sed "s/^/  $name: /" <<<"$text"; fi
  fi
  echo "test $name $verdict${detail:+ $detail}"
  count[$verdict]=$((${count[$verdict]:-0} + 1))
done

summary=""
for verdict in passed failed could_not_start record no_verdict refused missing; do
  summary+=" ${count[$verdict]:-0} $verdict,"
done
echo "run: finished:${summary%,}"
if ((${count[failed]:-0} > 0)); then exit 1; fi
if ((${count[could_not_start]:-0} > 0)); then exit 3; fi
exit 0
