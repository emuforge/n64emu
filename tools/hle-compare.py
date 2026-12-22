#!/usr/bin/env python3
# Runs games in several modes of n64emu-dev, or in several builds of it, and says where they differ: what stops or draws nothing,
# what costs more, which microcodes fall back to the RSP, and how far the pictures and the sound are apart. docs/development.md
# ("Comparing modes and builds") explains it. It only reads the games. Its results have pictures of them, so they stay outside the repository.
#
#   tools/hle-compare.py titles FOLDER [--region USA] > games.txt
#   tools/hle-compare.py run --out DIR --games FOLDER --list games.txt --build PATH [--build NAME=PATH] [--modes acc,cpu,rsp,hle]
#   tools/hle-compare.py states --out DIR --games FOLDER --build PATH          (into play, by tools/play-inputs.txt)
#   tools/hle-compare.py run --out DIR --games FOLDER --states DIR --build PATH
#   tools/hle-compare.py report --out DIR
#   tools/hle-compare.py quick SET --out DIR --games FOLDER --build PATH [--against PATH]          (a set of tools/compare-sets.txt)
#   tools/hle-compare.py sheet --out DIR --to PICTURE.png GAME...
import argparse, hashlib, json, os, re, shutil, subprocess, sys, tempfile, threading, time
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
import numpy as np
from PIL import Image, ImageChops, ImageDraw

MODES = {"acc": [], "cpu": ["--cpu-hle"], "rsp": ["--rsp-hle"], "hle": ["--hle"]}
THUMB = (160, 120)
SETS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "compare-sets.txt")
PLAY = os.path.join(os.path.dirname(os.path.abspath(__file__)), "play-inputs.txt")
LEFT_OUT = re.compile(r"beta|proto|demo|kiosk|debug|sample|unl$|pirate|hack|aftermarket|homebrew|lodgenet|virtual console|gamecube|zelda collection"
                      r"|switch online|test program|limited run|piko interactive|\d{4}-\d\d-", re.I)


def titles(folder, region):
    """The newest revision of each retail title of a region, by No-Intro's tags in the file names."""
    best = {}
    for name in sorted(os.listdir(folder)):
        stem, end = os.path.splitext(name)
        tags = re.findall(r"\(([^)]*)\)", stem)
        if end.lower() not in (".zip", ".z64", ".n64", ".v64") or "[" in stem or not tags or region not in tags[0].split(", "):
            continue
        if any(LEFT_OUT.search(tag) for tag in tags):
            continue
        revision = max([int(m.group(1)) for m in (re.fullmatch(r"Rev (\d+)", tag) for tag in tags) if m], default=0)
        title = stem.split(" (")[0]
        if title not in best or revision > best[title][0]:
            best[title] = (revision, name)
    return [name for _, name in best.values()]


def slug(name):
    return re.sub(r"[^A-Za-z0-9]+", "_", name.split(" (")[0]).strip("_")


def inputs(path):
    """tools/play-inputs.txt: for each title, the frame at which play is reached, the inputs until then, and those from there on."""
    found, title = {}, None
    with open(path) as file:
        for line in map(str.strip, file):
            if m := re.fullmatch(r"\[(.*)\] (\d+)", line):
                title = m.group(1)
                found[title] = {"frame": int(m.group(2)), "before": [], "after": []}
                part = "before"
            elif line == "then":
                part = "after"
            elif line and not line.startswith("#"):
                found[title][part].append(line)
    return found


def sets(path):
    """tools/compare-sets.txt: for each set, the modes, the frames and the titles."""
    found = {}
    with open(path) as file:
        for line in map(str.strip, file):
            if m := re.fullmatch(r"\[(\S+)\] (\S+) (\d+)", line):
                titles_of = found[m.group(1)] = {"modes": m.group(2), "frames": int(m.group(3)), "titles": []}
            elif line and not line.startswith("#"):
                titles_of["titles"].append(line)
    return found


def chip(options, build, game):
    """The option that names the security chip. Without it, each run tries the chips out before the first frame, which can cost more than the run."""
    if "--cic" in options.option:
        return []
    path = os.path.join(options.out, "chips.json")
    with options.lock:
        known = json.load(open(path)) if os.path.exists(path) else {}
    if game not in known:
        done = subprocess.run([build, "--gpu", options.gpu, "--frames", "0", os.path.join(options.games, game)], capture_output=True, text=True,
                              errors="replace")
        m = re.search(r"^cic C(\d{4}) ", done.stdout, re.M)
        with options.lock:
            known = json.load(open(path)) if os.path.exists(path) else {}
            known[game] = m.group(1) if m else None
            with open(path, "w") as file:
                json.dump(known, file, indent=0)
    return ["--cic", known[game]] if known[game] else []


def held(lines):
    return [word for line in lines for word in ("--hold", line)]


def newest(folder, title):
    """The file of a title: the newest retail revision for the USA."""
    for name in titles(folder, "USA"):
        if name.split(" (")[0] == title:
            return name
    return None


def states(options):
    """Plays each scripted title with Accurate to its frame and keeps the core's state there, with a picture to look at."""
    os.makedirs(options.out, exist_ok=True)

    def make(item):
        title, script = item
        to = os.path.join(options.out, slug(title))
        name = newest(options.games, title)
        if os.path.exists(to + ".state") or not name:
            return f"{title}: {'there already' if name else 'no such game'}"
        frame = str(script["frame"])
        command = [options.build, "--gpu", options.gpu, "--frames", frame, "--seconds", str(options.seconds), *held(script["before"]),
                   "--save-state", f"{frame}:{to}.state", "--screenshot", f"{frame}:{to}.png", os.path.join(options.games, name)]
        done = subprocess.run(command, capture_output=True, text=True, errors="replace")
        return f"{title}: {numbers(done.stdout)['result']}"

    wanted = {t: s for t, s in inputs(options.inputs).items() if not options.only or any(slug(o).lower() in slug(t).lower() for o in options.only)}
    with ThreadPoolExecutor(options.jobs) as pool:
        for line in pool.map(make, wanted.items()):
            print(line, flush=True)
    # A core's state does not say which game it is of, and with another revision the game soon crashes
    with open(os.path.join(options.out, "games.tsv"), "w") as file:
        for title in inputs(options.inputs):
            if os.path.exists(os.path.join(options.out, slug(title) + ".state")):
                print(slug(title) + ".state", newest(options.games, title), sep="\t", file=file)


def numbers(log):
    """What a run printed, as numbers. A run that ended early has only a part of it."""
    out = {"result": (re.findall(r"^result (.*)$", log, re.M) or ["none"])[-1]}
    for name, value in re.findall(r"^counter (\w+) (\d+)$", log, re.M):
        out[name] = int(value)
    if m := re.search(r"^frames (\d+) seconds ([\d.]+)", log, re.M):
        out["frames"], out["seconds"] = int(m.group(1)), float(m.group(2))
    if m := re.search(r"^processor_place (\S+)", log, re.M):
        out["place"] = m.group(1)
    if m := re.search(r"^cpu_hle (.*)$", log, re.M):
        out["cpu_hle"] = m.group(1)
    if m := re.search(r"^rsp_hle audio (\d+) gfx (\d+) fallback (\d+) rdp_cmds (\d+) unk_gfx (\d+) last_unk (\S+)", log, re.M):
        out["rsp_hle"] = dict(zip(("audio", "gfx", "fallback", "rdp_cmds", "unk_gfx"), map(int, m.groups()[:5])), last_unk=m.group(6))
    out["ucodes"] = re.findall(r"^rsp_hle_ucode (.*)$", log, re.M)
    out["status"] = [line for line in log.splitlines() if "status" in line.split(" ")[0]]
    if out["result"] == "none":
        out["last_lines"] = [line[:300] for line in log.splitlines() if ":u" not in line][-3:]
    return out


def sound(path):
    """The sound as a loudness for each 1/50 s and a mean spectrum: enough to compare, and no recording is kept."""
    try:
        pcm = np.fromfile(path, "<i2")
    except OSError:
        return np.zeros(0, "f4"), np.zeros(0, "f4")
    mono = pcm[: len(pcm) // 2 * 2].reshape(-1, 2).mean(1).astype("f4")
    step = 640
    blocks = mono[: len(mono) // step * step].reshape(-1, step)
    loud = np.sqrt((blocks**2).mean(1)) if len(blocks) else np.zeros(0, "f4")
    pieces = mono[: len(mono) // 1024 * 1024].reshape(-1, 1024)
    power = (np.abs(np.fft.rfft(pieces * np.hanning(1024), axis=1)) ** 2).mean(0) if len(pieces) else np.zeros(513)
    return loud.astype("f4"), power[1:].reshape(64, 8).mean(1).astype("f4")


def one(job, options):
    game, variant, build, mode = job
    folder = os.path.join(options.out, "runs", slug(game))
    os.makedirs(folder, exist_ok=True)
    base = os.path.join(folder, variant)
    with tempfile.TemporaryDirectory(prefix="hle-compare-") as scratch:
        command = [build, "--gpu", options.gpu, "--frames", str(options.frames), "--seconds", str(options.seconds), "--rcp-status", *mode, *chip(options, build, game)]
        command += ["--audio-pcm", scratch + "/sound.pcm"]
        shots = range(options.shots_from, options.frames + 1, options.shots_step)
        for frame in shots:
            command += ["--screenshot", f"{frame}:{scratch}/{frame}.png"]
        if options.states:
            command += ["--state", os.path.join(options.states, slug(game) + ".state"), *held(options.scripts[game.split(" (")[0]]["after"])]
        command += [*options.option, os.path.join(options.games, game)]
        perf = ["perf", "stat", "-x,", "-e", "cycles:u,instructions:u", "-o", scratch + "/perf"] if shutil.which("perf") else []
        try:
            done = subprocess.run(perf + command, capture_output=True, text=True, errors="replace", timeout=options.seconds * 3 + 30)
            log, code = done.stdout + done.stderr, done.returncode
        except subprocess.TimeoutExpired as late:
            log, code = (late.stdout or b"").decode(errors="replace") + "\nresult killed\n", -1
        found = numbers(log)
        found.update(game=game, variant=variant, exit=code, stamp=stamp(job, options))
        if perf and os.path.exists(scratch + "/perf"):
            for line in open(scratch + "/perf"):
                for event in ("cycles", "instructions"):
                    if f",{event}:u" in line and line.split(",")[0].isdigit():
                        found[event] = int(line.split(",")[0])
        frames, small = [], []
        for frame in shots:
            try:
                with Image.open(f"{scratch}/{frame}.png") as picture:
                    picture = picture.convert("RGB")
                    small.append(np.asarray(picture.resize(THUMB, Image.BOX)))
                    frames.append(frame)
                    if frame == shots[-1]:
                        picture.save(base + ".png", optimize=True)
            except (OSError, ValueError, SyntaxError):
                pass
        loud, spectrum = sound(scratch + "/sound.pcm")
        np.savez_compressed(base + ".npz", frames=np.array(frames), small=np.array(small, "u1"), loud=loud, spectrum=spectrum)
        with open(base + ".txt", "w") as file:
            file.write(log)
        with open(base + ".json.new", "w") as file:
            json.dump(found, file)
        os.replace(base + ".json.new", base + ".json")
    return found


def stamp(job, options):
    """What a result was made with, so that another build or other options run again."""
    _, _, build, mode = job
    with options.lock:
        if build not in options.builds:
            with open(build, "rb") as file:
                options.builds[build] = hashlib.file_digest(file, "sha1").hexdigest()
    said = [options.builds[build], mode, options.frames, options.shots_from, options.shots_step, options.option, options.states or ""]
    return hashlib.sha1(json.dumps(said).encode()).hexdigest()


def there(job, options):
    try:
        with open(os.path.join(options.out, "runs", slug(job[0]), job[1] + ".json")) as file:
            return json.load(file).get("stamp") == stamp(job, options)
    except (OSError, ValueError):
        return False


def run(options):
    """Runs what is not there yet, and stops starting runs when the budget is used up. Returns how many runs are left."""
    options.lock, options.builds = threading.Lock(), {}
    builds = [(b.split("=", 1) if "=" in b else ("", b)) for b in options.build]
    if len(builds) > 1 and len({name for name, _ in builds}) != len(builds):
        sys.exit("name each build: --build old=PATH --build new=PATH")
    if options.states:
        options.scripts = inputs(options.inputs)
        made = [t for t in options.scripts if os.path.exists(os.path.join(options.states, slug(t) + ".state"))]
        games = [newest(options.games, title) for title in made]
    elif getattr(options, "titles", None):
        games = [name for title in options.titles if (name := newest(options.games, title)) or print(f"no such game: {title}")]
    elif options.list:
        with open(options.list) as file:
            games = [line.strip() for line in file if line.strip()]
    else:
        sys.exit("--list or --states says which games")
    games = [g if os.path.splitext(g)[1].lower() in (".zip", ".z64", ".n64", ".v64") else g + ".zip" for g in games]
    variants = [(".".join(filter(None, (name, mode))), path, MODES[mode]) for name, path in builds for mode in options.modes.split(",")]
    os.makedirs(options.out, exist_ok=True)
    with open(os.path.join(options.out, "variants.json"), "w") as file:
        json.dump([name for name, _, _ in variants], file)
    jobs = [job for g in games for v in variants if not there(job := (g, *v), options)]
    begun, left, lock = time.time(), [0], threading.Lock()

    def step(job):
        if time.time() - begun > options.budget:
            with lock:
                left[0] += 1
            return
        found = one(job, options)
        with lock:
            print(f"{slug(job[0])[:40]:40} {job[1]:10} {found['result'][:40]:12} {found.get('cycles', 0) / 1e9:6.1f}G"
                  f" syncs {found.get('rdp_full_syncs', '-')} seconds {found.get('seconds', '-')}", flush=True)

    with ThreadPoolExecutor(options.jobs) as pool:
        list(pool.map(step, jobs))
    print(f"left {left[0]} of {len(games) * len(variants)}")
    return left[0]


def quick(options):
    """Runs a set with the build, and says what differs from Accurate, or from the same modes of the build that --against names."""
    known = sets(options.sets)
    if options.set not in known:
        sys.exit(f"not a set: {options.set}. There are: {', '.join(known)}")
    chosen = known[options.set]
    options.titles, options.modes = chosen["titles"], options.modes or chosen["modes"]
    options.frames = options.frames or chosen["frames"]
    options.out = os.path.join(options.out, options.set)
    options.by_mode = bool(options.against)
    if options.against:
        options.build = ["old=" + options.against, "new=" + options.build]
        options.modes = ",".join(m for m in options.modes.split(",") if m != "acc") or "acc"
    else:
        options.build = [options.build]
    if run(options):
        print("not all of them ran: the same command goes on")
    options.only = [slug(newest(options.games, t) or t) for t in options.titles]
    report(options)


def load(out, game, variant):
    base = os.path.join(out, "runs", game, variant)
    try:
        with open(base + ".json") as file:
            found = json.load(file)
        with np.load(base + ".npz") as arrays:
            found["frames_run"] = found.get("frames", 0)
            found.update({name: arrays[name] for name in arrays.files})
    except (OSError, ValueError, KeyError):
        return None
    small = found["small"].astype("f4")
    found["drawn"] = int((small.std((1, 2, 3)) >= 3).sum()) if len(small) else 0
    moved = [f for f, a, b in zip(found["frames"][1:], small, small[1:]) if np.abs(a - b).mean() > 0.05] if len(small) > 1 else []
    found["moved"], found["last_move"] = len(moved), int(moved[-1]) if moved else 0
    return found


def pictures_apart(base, other, window):
    """For each picture, the mean difference from the nearest of the base's within the window, so that a shift in time does not count."""
    out = []
    a, b = (each["small"].reshape(-1, 60, 2, 80, 2, 3).mean((2, 4), dtype="f4") if len(each["small"]) else each["small"] for each in (base, other))
    for frame, picture in zip(other["frames"], b):
        near = np.abs(base["frames"] - frame) <= window
        if near.any():
            apart = np.abs(a[near] - picture).mean((1, 2, 3))
            at = int(apart.argmin())
            out.append((float(apart[at]), int(frame), int(base["frames"][near][at])))
    return out


def sound_apart(base, other):
    """Level in dB, the best correlation of the loudness within two seconds, and the spectra's mean distance in dB. None: silent in both."""
    a, b = base["loud"], other["loud"]
    size = min(len(a), len(b))
    if size < 50 or (a.max() < 30 and b.max() < 30):
        return None
    a, b = a[:size], b[:size]
    level = 20 * np.log10((np.sqrt((b**2).mean()) + 1) / (np.sqrt((a**2).mean()) + 1))
    best = 0.0
    for lag in range(-100, 101):
        x, y = (a[lag:], b[: size - lag]) if lag >= 0 else (a[: size + lag], b[-lag:])
        if len(x) > 50 and x.std() > 0 and y.std() > 0:
            best = max(best, float(np.corrcoef(x, y)[0, 1]))
    p, q = 10 * np.log10(base["spectrum"] + 1), 10 * np.log10(other["spectrum"] + 1)
    loudest = p > p.max() - 60
    shape = (q - p)[loudest]
    return float(level), best, float(np.abs(shape - np.median(shape)).mean())


def last_apart(out, game, base, variant):
    """The last pictures at their full size: the mean difference, and the part of the pixels that differ by more than 8 of 255."""
    try:
        with Image.open(os.path.join(out, "runs", game, base + ".png")) as a, Image.open(os.path.join(out, "runs", game, variant + ".png")) as b:
            if a.size != b.size:
                return None
            apart = np.abs(np.asarray(a, "i2") - np.asarray(b, "i2"))
            return float(apart.mean()), float((apart.max(2) > 8).mean() * 100)
    except OSError:
        return None


def base_of(options, variants, variant):
    """What a variant is compared with: with several builds, `new.hle` with `old.hle` when --by-mode is given."""
    if getattr(options, "by_mode", False):
        return variants[0].rpartition(".")[0] + "." + variant.rpartition(".")[2]
    return options.base or variants[0]


def compare_game(options, variants, game):
    """A row for each run of a game, beside its base's."""
    rows = {}
    for variant in variants:
        wanted = base_of(options, variants, variant)
        base = load(options.out, game, wanted) if variant != wanted else None
        found = load(options.out, game, variant)
        if not found:
            continue
        row = {k: v for k, v in found.items() if k not in ("small", "frames", "loud", "spectrum")}
        if base:
            if apart := pictures_apart(base, found, options.window):
                values = sorted(v for v, _, _ in apart)
                row["apart"], row["apart_most"], row["apart_at"] = values[len(values) // 2], values[-1], max(apart)[1:]
            row["sound"] = sound_apart(base, found)
            if last := last_apart(options.out, game, wanted, variant):
                row["last_apart"], row["last_pixels"] = last
        rows[variant] = row
    return rows


def compare(options):
    with open(os.path.join(options.out, "variants.json")) as file:
        variants = json.load(file)
    games = [g for g in sorted(os.listdir(os.path.join(options.out, "runs"))) if g in (getattr(options, "only", None) or [g])]
    options = argparse.Namespace(**{k: v for k, v in vars(options).items() if k != "lock"})
    with ProcessPoolExecutor(4) as pool:
        made = pool.map(compare_game, *zip(*((options, variants, game) for game in games)))
        return variants, {game: rows for game, rows in zip(games, made) if rows}


def behind(a, b, name):
    """In what the run b is behind the run a, whose name is given."""
    why = []
    if b["result"] != "frames" and b["result"] != a["result"]:
        why.append(f"ended: {b['result'][:60]} at frame {b['frames_run']}")
    if a["drawn"] and not b["drawn"]:
        why.append("draws nothing")
    elif b["drawn"] < a["drawn"] * 0.6:
        why.append(f"pictures that show something {b['drawn']} of {a['drawn']}")
    if b.get("rdp_full_syncs", 0) < a.get("rdp_full_syncs", 0) * 0.8:
        why.append(f"syncs {b.get('rdp_full_syncs', 0)} of {a.get('rdp_full_syncs', 0)}")
    if a["last_move"] - b["last_move"] >= 100:
        why.append(f"picture stands still from {b['last_move']}, {name} moves until {a['last_move']}")
    if b.get("bad_addresses", 0) > a.get("bad_addresses", 0):
        why.append(f"bad addresses {b['bad_addresses']} ({name} {a.get('bad_addresses', 0)})")
    return "; ".join(why)


COLUMNS = ("result", "frames_run", "cycles", "instructions", "rdp_full_syncs", "rsp_tasks", "rdp_commands", "sound_buffers", "bad_addresses",
           "drawn", "moved", "last_move", "apart", "apart_most", "apart_at", "last_apart", "last_pixels", "level_db", "loudness_match", "spectrum_db", "fallback", "unk_gfx", "ucodes")


def report(options):
    variants, rows = compare(options)
    with open(options.tsv or os.path.join(options.out, "runs.tsv"), "w") as file:
        print("game", "variant", *COLUMNS, sep="\t", file=file)
        for game, each in rows.items():
            for variant, row in each.items():
                cells = dict(row, **row.get("rsp_hle", {}))
                if row.get("sound"):
                    cells["level_db"], cells["loudness_match"], cells["spectrum_db"] = (round(v, 2) for v in row["sound"])
                cells["apart_at"] = ":".join(map(str, row.get("apart_at", ())))
                cells["ucodes"] = " | ".join(row["ucodes"])
                print(game, variant, *(round(v, 2) if isinstance(v := cells.get(c, ""), float) else v for c in COLUMNS), sep="\t", file=file)
    print(f"{len(rows)} games, {sum(len(r) for r in rows.values())} runs")

    def table(title, lines):
        print(f"\n## {title}: {len(lines)}")
        print("\n".join(lines[: options.most]) or "none")

    for variant in variants:
        base = base_of(options, variants, variant)
        both = {g: (r[base], r[variant]) for g, r in rows.items() if variant in r and base in r and variant != base}
        if not both:
            continue
        table(f"{variant} stops, draws nothing or draws less than {base}", [
            f"{g[:40]:40} {why}" for g, (a, b) in both.items() if (why := behind(a, b, base))])
        table(f"{base} stops, draws nothing or draws less than {variant}", [
            f"{g[:40]:40} {why}" for g, (a, b) in both.items() if (why := behind(b, a, variant))])
        ratio = {g: b.get("instructions", 0) / a["instructions"] for g, (a, b) in both.items() if a.get("instructions")}
        slower = sorted((g for g in ratio if ratio[g] > 1.02), key=lambda g: -ratio[g])
        table(f"{variant} costs more than {base} (user instructions, then cycles, in G)", [
            f"{g[:40]:40} {ratio[g]:5.2f}x  {both[g][0]['instructions'] / 1e9:6.1f} -> {both[g][1]['instructions'] / 1e9:6.1f}"
            f"   cycles {both[g][0].get('cycles', 0) / 1e9:5.1f} -> {both[g][1].get('cycles', 0) / 1e9:5.1f}" for g in slower])
        if ratio:
            print(f"median {sorted(ratio.values())[len(ratio) // 2]:.2f}x over {len(ratio)} games")
        apart = sorted((g for g in both if both[g][1].get("apart", 0) > 1 or both[g][1].get("apart_most", 0) > 8),
                       key=lambda g: -both[g][1]["apart"])
        table(f"{variant} pictures apart from {base} (0-255: median, most, at frame:nearest)", [
            f"{g[:40]:40} {both[g][1]['apart']:5.1f} {both[g][1]['apart_most']:5.1f}  {':'.join(map(str, both[g][1]['apart_at']))}" for g in apart])
        last = sorted((g for g in both if both[g][1].get("last_pixels", 0) > 0.5), key=lambda g: -both[g][1]["last_pixels"])
        same = sum(both[g][1].get("last_apart", 1) == 0 for g in both)
        table(f"{variant} last pictures apart from {base} at full size (mean, % of pixels; {same} of {len(both)} are identical)", [
            f"{g[:40]:40} {both[g][1]['last_apart']:5.1f} {both[g][1]['last_pixels']:5.1f}%" for g in last])
        sounds = {g: b["sound"] for g, (_, b) in both.items() if b.get("sound")}
        wrong = sorted((g for g, (level, match, shape) in sounds.items() if abs(level) > 1.5 or match < 0.9 or shape > 3), key=lambda g: sounds[g][1])
        table(f"{variant} sound apart from {base} (level dB, loudness match, spectrum dB; {len(sounds)} games have sound)", [
            f"{g[:40]:40} {sounds[g][0]:+6.1f} {sounds[g][1]:5.2f} {sounds[g][2]:5.1f}" for g in wrong])
        tasks = {g: b["rsp_hle"] for g, (_, b) in both.items() if b.get("rsp_hle", {}).get("fallback")}
        table(f"{variant} tasks that fall back to the RSP (fallback, and graphics and audio in HLE)", [
            f"{g[:40]:40} {tasks[g]['fallback']:5} {tasks[g]['gfx']:5} {tasks[g]['audio']:5}" for g in sorted(tasks, key=lambda g: -tasks[g]["fallback"])])
    kinds = {}
    for game, each in rows.items():
        for row in each.values():
            for line in row["ucodes"]:
                kinds.setdefault(line, set()).add(game)
    fall = sorted((k for k in kinds if re.search("fallback|unknown", k, re.I)), key=lambda k: -len(kinds[k]))
    table("microcodes that fall back", [f"{len(kinds[k]):3} {k}\n      {', '.join(sorted(kinds[k])[:8])}" for k in fall])
    base = options.base or variants[0]
    whole = {g: r for g, r in rows.items() if base in r}
    heavy = sorted(whole, key=lambda g: -whole[g][base].get("instructions", 0))
    table(f"heaviest in {base} (G user instructions, cycles)", [
        f"{g[:40]:40} {whole[g][base].get('instructions', 0) / 1e9:6.1f} {whole[g][base].get('cycles', 0) / 1e9:6.1f}" for g in heavy][: options.most])


def last_sheet(options):
    """The last pictures: the base's, the variant's, and four times their difference."""
    with open(os.path.join(options.out, "variants.json")) as file:
        base = options.base or json.load(file)[0]
    chosen = [g for g in sorted(os.listdir(os.path.join(options.out, "runs"))) if any(slug(want).lower() in g.lower() for want in options.game)]
    if not chosen:
        sys.exit("no results of such a game")
    made = Image.new("RGB", (1200, 312 * len(chosen)))
    pen = ImageDraw.Draw(made)
    for line, game in enumerate(chosen):
        pen.text((2, 312 * line), f"{game} {base} | {options.last} | difference x 4", fill="white")
        try:
            a, b = (Image.open(os.path.join(options.out, "runs", game, v + ".png")).resize((400, 300)) for v in (base, options.last))
        except OSError:
            continue
        for column, picture in enumerate((a, b, ImageChops.difference(a, b).point(lambda v: min(255, v * 4)))):
            made.paste(picture, (400 * column, 312 * line + 12))
    made.save(options.to)
    print(f"{options.to}: {len(chosen)} games")


def sheet(options):
    """Each game's pictures side by side: the base's and the others' where they are the furthest apart."""
    if options.last:
        return last_sheet(options)
    variants, rows = compare(options)
    base = options.base or variants[0]
    chosen = [g for g in rows if any(slug(want).lower() in g.lower() for want in options.game)]
    others = [v for v in variants if v != base]
    if not chosen:
        sys.exit("no results of such a game")
    width, height = THUMB
    made = Image.new("RGB", (width * 2 * len(others), (height + 12) * len(chosen)))
    pen = ImageDraw.Draw(made)
    for line, game in enumerate(chosen):
        first = load(options.out, game, base)
        for column, variant in enumerate(others):
            found = load(options.out, game, variant)
            at = rows[game].get(variant, {}).get("apart_at")
            if not first or not found or not at:
                continue
            x, y = column * 2 * width, line * (height + 12)
            pen.text((x + 2, y), f"{game[:24]} {base}:{at[1]} | {variant}:{at[0]}", fill="white")
            made.paste(Image.fromarray(first["small"][list(first["frames"]).index(at[1])]), (x, y + 12))
            made.paste(Image.fromarray(found["small"][list(found["frames"]).index(at[0])]), (x + width, y + 12))
    made.save(options.to)
    print(f"{options.to}: {len(chosen)} games")


def main():
    parser = argparse.ArgumentParser(description="Compare modes and builds of n64emu-dev over a list of games")
    commands = parser.add_subparsers(dest="command", required=True)
    sub = commands.add_parser("titles")
    sub.add_argument("folder")
    sub.add_argument("--region", default="USA")
    sub = commands.add_parser("run")
    sub.add_argument("--out", required=True)
    sub.add_argument("--games", required=True, help="the folder of the games, which is only read")
    sub.add_argument("--list", help="a file with one game's file name in each line")
    sub.add_argument("--states", help="begin from the savestates in this folder, which `states` made")
    sub.add_argument("--inputs", default=PLAY)
    sub.add_argument("--build", action="append", required=True, help="n64emu-dev, or NAME=PATH for each of several")
    sub.add_argument("--modes", default="acc,cpu,rsp,hle")
    sub.add_argument("--gpu", default="Arc")
    sub.add_argument("--frames", type=int, default=600)
    sub.add_argument("--seconds", type=int, default=45)
    sub.add_argument("--shots-from", type=int, default=200)
    sub.add_argument("--shots-step", type=int, default=10)
    sub.add_argument("--jobs", type=int, default=2)
    sub.add_argument("--budget", type=float, default=55, help="seconds after which no new run is started")
    sub.add_argument("--option", action="append", default=[], help="one more argument for n64emu-dev, as --option=--no-lead")
    sub = commands.add_parser("quick")
    sub.add_argument("set", help="a set of tools/compare-sets.txt")
    sub.add_argument("--out", required=True)
    sub.add_argument("--games", required=True, help="the folder of the games, which is only read")
    sub.add_argument("--build", required=True)
    sub.add_argument("--against", help="another build: compare the same modes of both, and not with Accurate")
    sub.add_argument("--modes", help="in place of the set's")
    sub.add_argument("--frames", type=int, help="in place of the set's")
    sub.add_argument("--sets", default=SETS)
    sub.add_argument("--gpu", default="Arc")
    sub.add_argument("--jobs", type=int, default=2)
    sub.add_argument("--budget", type=float, default=90)
    sub.add_argument("--window", type=int, default=100)
    sub.add_argument("--most", type=int, default=20)
    sub.set_defaults(seconds=45, shots_from=200, shots_step=10, option=[], states=None, list=None, base=None, tsv=None)
    sub = commands.add_parser("states")
    sub.add_argument("--out", required=True, help="where the savestates go, outside of the repository")
    sub.add_argument("--games", required=True, help="the folder of the games, which is only read")
    sub.add_argument("--build", required=True)
    sub.add_argument("--inputs", default=PLAY)
    sub.add_argument("--gpu", default="Arc")
    sub.add_argument("--seconds", type=int, default=120)
    sub.add_argument("--jobs", type=int, default=2)
    sub.add_argument("only", nargs="*", help="titles, or parts of them")
    for name in ("report", "sheet"):
        sub = commands.add_parser(name)
        sub.add_argument("--out", required=True)
        sub.add_argument("--base", help="the variant that the others are compared with (default: the first)")
        sub.add_argument("--window", type=int, default=100, help="how many frames apart two pictures may be")
        if name == "report":
            sub.add_argument("--by-mode", action="store_true", help="compare each mode of a build with the same mode of the first build")
            sub.add_argument("--tsv", help="where the table of all runs goes (default: runs.tsv in the results)")
            sub.add_argument("--most", type=int, default=40, help="lines in each list")
        else:
            sub.add_argument("--to", required=True)
            sub.add_argument("--last", metavar="VARIANT", help="the last pictures at a larger size, with their difference")
            sub.add_argument("game", nargs="+")
    options = parser.parse_args()
    if options.command == "titles":
        print("\n".join(titles(options.folder, options.region)))
    elif options.command == "run":
        sys.exit(3 if run(options) else 0)
    elif options.command == "quick":
        quick(options)
    elif options.command == "states":
        states(options)
    elif options.command == "report":
        report(options)
    else:
        sheet(options)


if __name__ == "__main__":
    main()
