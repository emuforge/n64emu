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
and exits 0. A wrong checksum, a missing line or copies that differ give exit 1 and say which line to read again.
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


# Formats by the header word: "N6", program, format
FORMATS = {0x4E360101: ("program 1 format 1: versions and one load miss", names_m1())}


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
    if any(words != good[0] for words in good):
        print(f"problem {len(good)} copies of the record differ")
        return 1
    words = good[0]
    header = words[0]
    title, names = FORMATS.get(header, (f"unknown format {header:08X}", []))
    print(f"format {title}")
    print(f"copies {len(good)}")
    for index, word in enumerate(words):
        name = names[index] if index < len(names) else f"word{index}"
        print(f"{name} {word:08X} {word}")
    return 1 if any(problems for _, problems in found) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
