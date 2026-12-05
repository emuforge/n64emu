#!/usr/bin/env python3
"""Reads the 64-byte header of each N64 game in a folder of ZIPs (read only, nothing is extracted to disk) and
prints: zip name, game code (header 3Bh-3Eh), internal name (20h-33h)."""
import os, sys, zipfile
folder = sys.argv[1]
for name in sorted(os.listdir(folder)):
    if not name.endswith('.zip'):
        continue
    try:
        with zipfile.ZipFile(os.path.join(folder, name)) as z:
            member = next(m for m in z.namelist() if m.lower().endswith(('.z64', '.n64', '.v64')))
            with z.open(member) as f:
                h = f.read(64)
    except Exception as e:
        print(f'{name}\tERROR {e}'); continue
    if h[:4] == b'\x37\x80\x40\x12':   # byte-swapped
        h = bytes(b for i in range(0, 64, 2) for b in (h[i+1], h[i]))
    elif h[:4] == b'\x40\x12\x37\x80':  # little-endian words
        h = b''.join(h[i:i+4][::-1] for i in range(0, 64, 4))
    code = h[0x3B:0x3F].decode('latin-1')
    title = h[0x20:0x34].decode('latin-1').strip()
    print(f'{name}\t{code}\t{title}')
