#!/usr/bin/env python3
"""Turns the lines that our measurement programs show or send back into named numbers, and checks them.

    tools/console/decode.py [FILE]       (standard input without FILE)

FILE is anything that holds the lines: what tools/console/receive.py or `sc64deployer debug` wrote, or the lines
typed from a photo of the screen. Each line is

    NN WWWWWWWW WWWWWWWW WWWWWWWW CC

with the line number NN (00, 01, ...), three 32-bit words in hexadecimal, and CC, a CRC-8 (polynomial 07h, start 0)
of the line number and the three words as big-endian bytes. The last line is numbered FF and holds the number of
words and a CRC-32 (zlib's) of all of them. Other text is ignored, so a log can have anything else in it. When a
program sends its record several times, the copies have to agree.

It prints one `name value` line for each word (hexadecimal and decimal), with the names of the program's format,
and exits 0. A wrong checksum, a missing line or copies that disagree give exit 1 and say which line to read again.
A program that sends its record after each part of it (program 2) sends longer and longer copies: each shorter copy
has to be the start of the longest one, and the longest one is decoded. Lines that start with `derived` are worked
out from the words (decode.py says how), and are no measurement of their own.
"""

import re
import sys
import zlib

LINE = re.compile(r"^\s*([0-9A-Fa-f]{2})((?:\s+[0-9A-Fa-f]{8}){3})\s+([0-9A-Fa-f]{2})\s*$")


def crc8(data: bytes) -> int:
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc


def words_bytes(words) -> bytes:
    return b"".join(word.to_bytes(4, "big") for word in words)


def names_m1():
    names = ["header", "prid", "fcr0", "mi_version", "memory_bytes", "boot_flags", "trials"]
    for phase in range(3):
        for kind in ("hit", "miss", "uncached"):
            for what in ("least", "most", "sum"):
                names.append(f"phase{phase}_{kind}_{what}_ticks")
    return names


A, B, C = 0xA1A1A1A1, 0xB2B2B2B2, 0xC3C3C3C3
FPU_CASES = [
    "cvt_d_s_plus_inf", "cvt_d_s_minus_inf", "cvt_s_d_plus_inf", "cvt_s_d_minus_inf", "div_s_0_by_0",
    "div_d_0_by_0", "cvt_d_s_snan", "cvt_s_d_snan", "cvt_w_s_snan", "abs_s_qnan", "neg_s_qnan", "c_eq_s_snan",
    "div_s_denormal_by_0", "cvt_l_d_minus_2_53", "mul_s_fs_denormal", "sqrt_s_minus_1", "div_s_1_by_0",
]
CACHE_CASES = ["iwbi_clean", "iwbi_dirty", "hwbi_clean", "hwbi_dirty", "hwb_clean", "hinv_dirty"]


def names_m2_groups():
    groups = {
        0: ["prid", "fcr0", "mi_version", "boot_flags_0", "boot_flags_4", "boot_flags_8", "boot_flags_12",
            "status_before", "status", "syscall_exceptions", "syscall_cause", "syscall_epc_offset"],
        1: [f"{case}_{what}" for case in CACHE_CASES
            for what in ("line_loaded", "memory_before", "memory_after", "cached_after")],
        3: ["vi_ctrl_at_start", "sw"] + [f"sb_{k}" for k in range(4)] + ["sh_0", "sh_2"]
           + [f"lb_{k}" for k in range(4)] + ["lh_0", "lh_2"],
        5: ["sp_status"] + [f"sp_dma_{n}_{w}" for n in (8, 128, 4096) for w in ("least", "most", "failures")]
           + ["pi_dom1_lat", "pi_dom1_pwd", "pi_dom1_pgs", "pi_dom1_rls"]
           + [f"pi_dma_{n}_{w}" for n in (128, 512) for w in ("least", "most", "failures")]
           + ["pi_data_mismatches", "trials"],
        6: ["dacrate_1", "dacrate_2", "bytes_long", "bytes_short"]
           + [f"{run}_{w}" for run in ("rate1_long", "rate2_long", "rate1_short", "rate2_short")
              for w in ("length_zero", "busy_clear")],
        7: [f"count_after_{k}_nops" for k in range(8)]
           + ["cause_compare_far", "cause_count_equal", "cause_count_after", "cause_count_before",
              "cause_after_write_zero", "cause_after_compare_rewrite"],
        2: [f"{case}_{what}" for case in FPU_CASES for what in ("result_0", "result_1", "fcr31", "exceptions")],
        4: [f"byte_{j}_only_word_{w}" for j in range(8) for w in (0, 1)]
           + [f"{kind}_{byte}_word_{w}" for kind in ("sb", "sh", "sw", "sd", "line") for byte in ("7f", "80")
              for w in range(4)]
           + [f"{kind}_{byte}_word_{w}" for kind in ("pi_dma", "sp_dma") for byte in ("80", "7f") for w in range(4)]
           + ["ebus_problems", "mi_mode_after"],
        8: ["x_scale_after_sd", "y_scale_after_sd", "ld_high", "ld_low", "exceptions"],
    }
    return groups


GROUP_TITLES = {0: "the console", 1: "CACHE operations", 3: "byte lanes on VI_ORIGIN", 5: "DMA times",
                6: "the AI's sample period", 7: "Count and Compare", 2: "floating point (could hang)",
                4: "ninth bits in EBus mode (could hang)", 8: "64-bit accesses to VI_X_SCALE (could hang)"}
GROUP_ORDER = [0, 1, 3, 5, 6, 7, 2, 4, 8]


def derived_m2(group, values):
    """Lines worked out from a group's words."""
    lines = []
    if group == 1:
        for i, case in enumerate(CACHE_CASES):
            loaded, before, after, cached = values[4 * i:4 * i + 4]
            wrote = {A: "the line (clean, A)", C: "the line (dirty, C)", B: "nothing (memory kept B)"}
            lines.append(f"{case}_memory_after_means {wrote.get(after, 'something else')}")
    if group == 7:
        for name, value in zip(names_m2_groups()[7][8:], values[8:]):
            lines.append(f"{name}_ip7 {(value >> 15) & 1}")
    if group == 6 and len(values) >= 12:
        d1, d2 = values[0], values[1]
        for label, t1, t2 in (("long", values[5], values[7]), ("short", values[9], values[11])):
            if 0 < t1 < 0xFFFFFFFF and 0 < t2 < 0xFFFFFFFF and t1 != t2:
                # A sample lasts D + k clocks: t1 / t2 = (d1 + k) / (d2 + k), whatever the clocks' rates
                k = (t2 * d1 - t1 * d2) / (t1 - t2)
                lines.append(f"sample_clocks_minus_dacrate_{label} {k:.3f} (1 means DACRATE + 1, 0 means DACRATE)")
    if group == 2:
        for i, case in enumerate(FPU_CASES):
            exceptions = values[4 * i + 3]
            count, cause = exceptions >> 16, exceptions & 0xFFFF
            fcr31 = values[4 * i + 2]
            lines.append(f"{case}_exception_count {count} exccode {(cause >> 2) & 31} "
                         f"fcr31_cause {(fcr31 >> 12) & 63:06b} (E V Z O U I) flags {(fcr31 >> 2) & 31:05b} (V Z O U I)")
    return lines


def describe_m2(words):
    names = names_m2_groups()
    out = []
    at, seen = 1, []
    while at < len(words):
        tag = words[at]
        if tag >> 24 != 0x47:
            out.append(f"problem word {at} should start a group, and is {tag:08X}")
            break
        group, count = (tag >> 16) & 0xFF, tag & 0xFFFF
        values = words[at + 1:at + 1 + count]
        seen.append(group)
        out.append(f"group {group} {GROUP_TITLES.get(group, '')} ({count} words)")
        group_names = names.get(group, [])
        if count != len(group_names):
            out.append(f"problem group {group} has {count} words, and its names {len(group_names)}")
        for index, value in enumerate(values):
            name = group_names[index] if index < len(group_names) else f"word{index}"
            out.append(f"g{group}.{name} {value:08X} {value}")
        out += [f"derived g{group}.{line}" for line in derived_m2(group, values)]
        at += 1 + count
    missing = [g for g in GROUP_ORDER if g not in seen]
    if missing:
        out.append(f"note the record stops before group {missing[0]} ({GROUP_TITLES[missing[0]]}): "
                   "it may have hung there, or the copy was sent before it ended")
    return out


# Program 3: loops of accesses, and the RDP. A Count tick is two cycles of the processor, 4/3 of the RCP's.
RCP = 4 / 3
LOOPS = ["load_hit", "load_miss", "load_miss_other_rows", "load_miss_puts_out_same_bank", "load_miss_puts_out_other_bank",
         "store_miss_puts_out_same_bank", "write_back", "sd_uncached", "sd_uncached_other_rows"]
LOOP_COUNTS = [32, 128, 256, 512]
GAPS = [0, 4, 8, 12, 16, 24, 32, 48]
GAP_WRITES = 256
RDP_COMMANDS = [0, 16, 64, 256, 1024]
RDP_MODES = ["fill_16", "fill_32", "copy_16", "one_cycle", "one_cycle_reads", "one_cycle_depth", "two_cycles"]
RDP_SIZES = [(16, 16), (16, 64), (64, 16), (64, 64), (256, 16), (256, 64)]
RDP_MANY = [1, 8, 32, 128]
TOGETHER = ["fill_16", "one_cycle", "one_cycle_depth"]
TOGETHER_LOOP = 512
M3_TITLES = {0: "the console", 1: "loops of accesses", 2: "writes with NOPs between", 3: "the RDP alone",
             4: "accesses while the RDP draws"}


def names_m3_groups():
    both = ("least", "most")
    return {
        0: ["prid", "mi_version", "boot_flags_0", "boot_flags_4", "boot_flags_8", "boot_flags_12", "trials"],
        1: [f"{kind}_{count}_{w}" for kind in LOOPS for count in LOOP_COUNTS for w in both],
        2: [f"sd_{gap}_nops_{w}" for gap in GAPS for w in both],
        3: [f"commands_{n}_{w}" for n in RDP_COMMANDS for w in both]
           + [f"{mode}_{x}x{y}_{w}" for mode in RDP_MODES for x, y in RDP_SIZES for w in both]
           + [f"rectangles_{n}_{w}" for n in RDP_MANY for w in both] + ["failures"],
        4: [name for mode in TOGETHER for name in
            [f"{mode}_alone_{w}" for w in both]
            + [f"{mode}_{kind}_{what}" for kind in ("loads", "sds")
               for what in ("loop_least", "loop_most", "rdp_least", "rdp_most", "still_drawing")]] + ["failures"],
    }


def fit(rows, times):
    """The least squares fit of times to the columns of rows, and the largest difference from it."""
    size = len(rows[0])
    table = [[sum(row[i] * row[j] for row in rows) for j in range(size)]
             + [sum(row[i] * time for row, time in zip(rows, times))] for i in range(size)]
    for i in range(size):
        best = max(range(i, size), key=lambda k: abs(table[k][i]))
        table[i], table[best] = table[best], table[i]
        for k in range(size):
            if k != i:
                factor = table[k][i] / table[i][i]
                table[k] = [a - factor * b for a, b in zip(table[k], table[i])]
    found = [table[i][size] / table[i][i] for i in range(size)]
    return found, max(abs(sum(a * b for a, b in zip(row, found)) - time) for row, time in zip(rows, times))


def derived_m3(group, value):
    """Fits, in cycles of the RCP (62.5 MHz). `worst` is the largest difference of a time from its fit: when it is more than a few cycles, the
    time does not grow with the count, or the dots and the lines, alone."""
    lines = []
    if group == 1:
        for kind in LOOPS:
            times = [value[f"{kind}_{count}_least"] * RCP for count in LOOP_COUNTS]
            (each, start), worst = fit([(count, 1) for count in LOOP_COUNTS], times)
            lines.append(f"derived {kind}: {each:.2f} cycles each, {start:.0f} once, worst {worst:.1f}")
    if group == 2:
        for gap in GAPS:
            each = value[f"sd_{gap}_nops_least"] * RCP / GAP_WRITES
            lines.append(f"derived sd_{gap}_nops: {each:.2f} cycles each, of which the NOPs and the loop take {(gap + 4) * 2 / 3:.2f}")
    if group == 3:
        times = [value[f"commands_{n}_least"] * RCP for n in RDP_COMMANDS]
        (each, start), worst = fit([(n, 1) for n in RDP_COMMANDS], times)
        lines.append(f"derived commands: {each:.2f} cycles each, {start:.0f} once (with a full sync), worst {worst:.1f}")
        for mode in RDP_MODES:
            times = [value[f"{mode}_{x}x{y}_least"] * RCP for x, y in RDP_SIZES]
            (dot, line, start), worst = fit([(x * y, y, 1) for x, y in RDP_SIZES], times)
            lines.append(f"derived {mode}: {dot:.3f} cycles a dot, {line:.2f} a line, {start:.0f} once, worst {worst:.1f}")
        times = [value[f"rectangles_{n}_least"] * RCP for n in RDP_MANY]
        (each, start), worst = fit([(n, 1) for n in RDP_MANY], times)
        lines.append(f"derived rectangles of 16x4: {each:.2f} cycles each, {start:.0f} once, worst {worst:.1f}")
    return lines


def together_m3(value):
    """What each access of group 4 takes more than in group 1's loop of the same length."""
    lines = []
    for mode in TOGETHER:
        for kind, alone in (("loads", "load_miss"), ("sds", "sd_uncached")):
            more = (value[f"{mode}_{kind}_loop_least"] - value[f"{alone}_{TOGETHER_LOOP}_least"]) * RCP / TOGETHER_LOOP
            rdp = value[f"{mode}_{kind}_rdp_least"] / value[f"{mode}_alone_least"]
            lines.append(f"derived {kind} while {mode}: {more:.2f} cycles more each, and the RDP takes {rdp:.3f} times as long "
                         f"({value[f'{mode}_{kind}_still_drawing']} of {value['trials']} loops ended before it did)")
    return lines


def describe_m3(words):
    out, value, at, names, seen = [], {}, 1, names_m3_groups(), []
    while at < len(words):
        head = words[at]
        group, count = head >> 16 & 0xFF, head & 0xFFFF
        if head >> 24 != 0x47 or group not in names or count != len(names[group]) or at + 1 + count > len(words):
            return out + [f"problem word {at} ({head:08X}) does not start a group of this format"]
        out.append(f"group {group}: {M3_TITLES[group]}")
        value.pop("failures", None)
        for name, word in zip(names[group], words[at + 1:at + 1 + count]):
            value[name] = word
            out.append(f"{name} {word:08X} {word}")
        if value.get("failures"):
            out.append("note the RDP was not done in time in some trials: their times are left out")
        try:
            out += derived_m3(group, value) + (together_m3(value) if group == 4 else [])
        except ZeroDivisionError:
            out.append("note a fit has no answer")
        seen.append(group)
        at += 1 + count
    if len(seen) < len(names):
        out.append(f"note the record stops before group {len(seen)} ({M3_TITLES[len(seen)]})")
    return out


# Formats by the header word: "N6", program, format
FORMATS = {
    0x4E360101: ("program 1 format 1: versions and one load miss", names_m1()),
    0x4E360201: ("program 2 format 1: in groups", describe_m2),
    0x4E360301: ("program 3 format 1: in groups", describe_m3),
}


def records(text: str):
    """Yields each record in the text as (words, problems)."""
    lines = {}
    problems = []
    for number_in_text, raw in enumerate(text.splitlines(), 1):
        match = LINE.match(raw)
        if not match:
            continue
        number = int(match.group(1), 16)
        words = [int(word, 16) for word in match.group(2).split()]
        check = int(match.group(3), 16)
        if crc8(bytes([number]) + words_bytes(words)) != check:
            problems.append(f"line {number:02X} (text line {number_in_text}): its checksum does not match; read it again")
            continue
        if number == 0 and lines:
            problems.append("a record started before the last one ended")
            lines = {}
        if number != 0xFF:
            lines[number] = words
            continue
        count, crc32 = words[0], words[1]
        all_words = []
        for line in range((count + 2) // 3):
            if line not in lines:
                problems.append(f"line {line:02X} is missing")
            all_words += lines.get(line, [0, 0, 0])
        all_words = all_words[:count]
        if not problems and zlib.crc32(words_bytes(all_words)) != crc32:
            problems.append("the record's CRC-32 does not match: a line was read wrong in a way that its own checksum missed")
        yield all_words, problems
        lines, problems = {}, []
    if lines or problems:
        yield None, problems + ["the record has no line FF (its end)"]


def main(argv) -> int:
    text = open(argv[1], encoding="utf-8", errors="replace").read() if len(argv) > 1 else sys.stdin.read()
    found = list(records(text))
    good = [words for words, problems in found if words is not None and not problems]
    for words, problems in found:
        for problem in problems:
            print(f"problem {problem}")
    if not good:
        print("problem no complete record was found")
        return 1
    words = max(good, key=len)
    if any(copy != words[:len(copy)] for copy in good):
        print(f"problem {len(good)} copies of the record disagree")
        return 1
    header = words[0]
    title, names = FORMATS.get(header, (f"unknown format {header:08X}", []))
    print(f"format {title}")
    print(f"copies {len(good)}, of which {sum(copy == words for copy in good)} complete")
    if callable(names):
        print(f"header {header:08X} {header}")
        for line in names(words):
            print(line)
        return 1 if any(problems for _, problems in found) else 0
    for index, word in enumerate(words):
        name = names[index] if index < len(names) else f"word{index}"
        print(f"{name} {word:08X} {word}")
    return 1 if any(problems for _, problems in found) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
