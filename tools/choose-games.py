#!/usr/bin/env python3
# Chooses the retail releases for apps/n64emu-lab/games.tsv from what `n64emu-lab identify FOLDER` prints, by No-Intro's tags in the
# file names (the harness's guides/rules.md, "Games"). It reads only that text, and never a game.
#
#   target/release/n64emu-lab identify FOLDER > identify.txt
#   tools/choose-games.py identify.txt games-lines.tsv kept-names.txt
#
# games-lines.tsv has the list's lines without its header, and kept-names.txt each release with its file's name, to look over.
import re, sys, unicodedata
OUT = re.compile(r"^(beta.*|proto.*|demo.*|kiosk|debug|sample|unl|pirate|hack|aftermarket|homebrew|lodgenet|wii virtual console|gamecube|zelda collection|switch online|test program|limited run games|piko interactive|summer64|presence of mind '98|unknown|\d{4}-\d\d-[\dx]{2})$", re.I)
REGIONS = {"USA","Europe","Japan","Germany","France","Australia","Spain","Italy","Brazil","Korea","World","Canada","Netherlands","Sweden","UK","China","Asia"}
NOT_GAMES = re.compile(r"^(Nintendo 64 Modem|64DD|Action Replay|GameShark|GameBooster|Wide-Boy64|.*Test Cartridge)", re.I)
kept, left = [], []
for line in open(sys.argv[1]):
    key, name = line.rstrip("\n").split("\t", 1)
    stem = name[:-4] if name.lower().endswith(".zip") else name
    tags = re.findall(r"\(([^)]*)\)", stem)
    title = re.split(r" \(", stem, maxsplit=1)[0].strip()
    why = [t for t in tags if any(OUT.match(part) for part in t.split(", "))]
    if why or NOT_GAMES.match(title) or "[BIOS]" in stem:
        left.append((name, why or ["not a game"])); continue
    kept.append((key, title, tags, name))
def slug(s):
    s = unicodedata.normalize("NFKD", s).encode("ascii", "ignore").decode()
    return re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")
def display(t):
    # "Legend of Zelda, The - Ocarina of Time" -> "The Legend of Zelda - Ocarina of Time"
    parts = t.split(" - ")
    m = re.match(r"^(.*), (The|A|An|Les|La|Le|Die|Der|Das|El)$", parts[0])
    if m: parts[0] = f"{m.group(2)} {m.group(1)}"
    return " - ".join(parts)
rows = []
other = {}
for key, title, tags, name in kept:
    region = next((t for t in tags if any(r in REGIONS for r in t.split(", "))), "")
    extra = [t for t in tags if t != region and not re.match(r"^(En|Fr|De|Es|It|Nl|Pt|Sv|No|Da|Fi|Ja)(,.*)?$", t)]
    for t in extra: other[t] = other.get(t, 0) + 1
    rel = "-".join(filter(None, [slug(region)] + [slug(t) for t in extra] + [key[:8]]))
    rows.append((key, slug(display(title)), rel, display(title), name))
rows.sort(key=lambda r: (r[1], r[2]))
# One name for each title: the USA release's, else the first by region, and the others as aliases.
ORDER = ["usa", "world", "europe", "japan"]
names = {}
for key, tid, rel, disp, name in rows:
    rank = next((n for n, r in enumerate(ORDER) if rel.startswith(r)), len(ORDER))
    names.setdefault(tid, []).append((rank, disp))
chosen = {tid: min(all_)[1] for tid, all_ in names.items()}
aliases = {tid: "|".join(sorted({d for _, d in all_} - {chosen[tid]})) for tid, all_ in names.items()}
with open(sys.argv[2], "w") as f:
    for key, tid, rel, disp, name in rows: f.write(f"{key}\t{tid}\t{rel}\t{chosen[tid]}\t\t{aliases[tid]}\t\n")
with open(sys.argv[3], "w") as f:
    for key, tid, rel, disp, name in rows: f.write(f"{rel}\t{name}\n")
print("kept", len(rows), "left out", len(left), "titles", len({r[1] for r in rows}))
print("other tags kept:", sorted(other.items(), key=lambda x: -x[1]))
reasons = {}
for n, w in left: reasons[w[0].lower() if w[0][0].isalpha() else "dated"] = reasons.get(w[0].lower() if w[0][0].isalpha() else "dated", 0) + 1
print("left out by reason:", sorted(reasons.items(), key=lambda x: -x[1]))
