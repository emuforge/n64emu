#!/usr/bin/env python3
"""Receives what a measurement program sends over SummerCart64's USB, keeps it, and decodes its record.

    tools/console/receive.py --device /dev/ttyUSB0 --out results/m1-console.txt [--seconds 60] [--reset]

It needs only Python's standard library. SummerCart64's docs/03_usb_interface.md (commit a1e7996d2cbe) say that the
cart is a serial device, that every packet starts with a 3-byte identifier and a 1-byte id, and that the cart sends
`PKT` packets on its own: `U` (data from the N64: a type byte, a 24-bit length and the data), `I` (IS-Viewer 64
text) and `X` (the AUX register). This program prints and keeps the data of `U` and `I` packets, and counts the rest.
`--reset` first resets the link with the DTR and DSR lines, as that document describes.

Do not run it while `sc64deployer` has the device open. The device can also be a file of bytes that were received
before (for tests of this program).

It stops when tools/console/decode.py finds the same complete record twice in a row, with checksums that match (exit 0), or after
--seconds (exit 1). A program sends a longer record after each of its groups, and repeats the last one. Everything received is in --out, which decode.py reads again later.
"""

import argparse
import os
import select
import struct
import sys
import time

sys.dont_write_bytecode = True  # no __pycache__ in the repository
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import decode  # noqa: E402  (the decoder next to this file)


def reset_link(fd, seconds=2.0):
    """DTR high, wait for DSR high, then DTR low and wait for DSR low (docs/03_usb_interface.md)."""
    import fcntl
    import termios

    def lines():
        return struct.unpack("I", fcntl.ioctl(fd, termios.TIOCMGET, struct.pack("I", 0)))[0]

    def wait(dsr_high):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if bool(lines() & termios.TIOCM_DSR) == dsr_high:
                return True
            time.sleep(0.01)
        return False

    fcntl.ioctl(fd, termios.TIOCMBIS, struct.pack("I", termios.TIOCM_DTR))
    if not wait(True):
        raise SystemExit("receive: DSR did not go high after DTR: is this SummerCart64?")
    termios.tcflush(fd, termios.TCIOFLUSH)
    fcntl.ioctl(fd, termios.TIOCMBIC, struct.pack("I", termios.TIOCM_DTR))
    if not wait(False):
        raise SystemExit("receive: DSR did not go low again")


def packets(buffer: bytearray):
    """Takes whole packets off the front of the buffer: yields (identifier, id, data)."""
    while True:
        starts = [at for at in (buffer.find(b"PKT"), buffer.find(b"CMP"), buffer.find(b"ERR")) if at >= 0]
        if not starts:
            del buffer[: max(0, len(buffer) - 2)]
            return
        start = min(starts)
        del buffer[:start]
        if len(buffer) < 8:
            return
        length = int.from_bytes(buffer[4:8], "big")
        if len(buffer) < 8 + length:
            return
        identifier, packet_id, data = bytes(buffer[:3]), chr(buffer[3]), bytes(buffer[8 : 8 + length])
        del buffer[: 8 + length]
        yield identifier, packet_id, data


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("--device", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--seconds", type=float, default=60.0)
    parser.add_argument("--reset", action="store_true")
    arguments = parser.parse_args()

    fd = os.open(arguments.device, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    if os.isatty(fd):
        import termios
        import tty

        tty.setraw(fd, termios.TCSANOW)
        if arguments.reset:
            reset_link(fd)
    received = ""
    others = {}
    buffer = bytearray()
    end = time.monotonic() + arguments.seconds
    with open(arguments.out, "a", encoding="utf-8") as out:
        while time.monotonic() < end:
            ready, _, _ = select.select([fd], [], [], 0.2)
            if not ready:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                if not os.isatty(fd):
                    break  # the end of a file
                continue
            buffer += chunk
            for identifier, packet_id, data in packets(buffer):
                if identifier == b"PKT" and packet_id == "U" and len(data) >= 4:
                    kind, length = data[0], int.from_bytes(data[1:4], "big")
                    text = data[4 : 4 + length].decode("ascii", errors="replace")
                    print(f"receive: data type {kind}, {length} bytes", file=sys.stderr)
                elif identifier == b"PKT" and packet_id == "I":
                    text = data.decode("ascii", errors="replace")
                else:
                    key = f"{identifier.decode()} {packet_id}"
                    others[key] = others.get(key, 0) + 1
                    continue
                out.write(text)
                out.flush()
                sys.stdout.write(text)
                received += text
            good = [w for w, problems in decode.records(received) if w is not None and not problems]
            if len(good) > 1 and good[-1] == good[-2]:
                print(f"receive: a complete record is in {arguments.out}", file=sys.stderr)
                return 0
    for key, count in sorted(others.items()):
        print(f"receive: {count} other packets {key}", file=sys.stderr)
    print("receive: no finished record arrived", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
