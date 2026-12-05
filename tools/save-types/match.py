#!/usr/bin/env python3
"""Matches a save list's names to the library's No-Intro titles, and gives each game code's first three letters a type.

    match.py LIST HEADERS OUT

LIST has sections [eeprom4k], [eeprom16k], [sram] and [flash], with a game's name on each line (the list that
crates/n64-cart/data/save-types.tsv names, which is not in this repository). HEADERS is what headers.py prints for the
owner's folder of No-Intro ZIPs. OUT gets the table, without its header of comments.
"""
import re, sys, collections
LIST, HEADERS, OUT = sys.argv[1:4]
def norm(s):
    s = re.sub(r'\([^)]*\)', '', s).lower().replace('&', ' and ').replace("'", '')
    s = re.sub(r'\b(the|a|featuring|starring|in|of|and)\b', ' ', s)
    return re.sub(r'[^a-z0-9]', '', s)
lists = {}; kind = None
for line in open(LIST, encoding='utf-8'):
    line = line.strip()
    if not line or line.startswith('#'): continue
    if line.startswith('['): kind = line[1:-1]; continue
    lists[norm(line)] = (kind, line)
games = []
for line in open(HEADERS, encoding='utf-8', errors='replace'):
    parts = line.rstrip('\n').split('\t')
    if len(parts) < 3 or 'ERROR' in parts[1]: continue
    name, code = parts[0][:-4], parts[1]
    if re.search(r'\((Beta|Proto|Demo|Kiosk|Unl|Pirate|Debug|Sample|LodgeNet|Aftermarket)', name): continue
    games.append((name, code))
found = collections.defaultdict(set); matched = set()
for name, code in games:
    title = name.split(' (')[0]
    keys = {norm(title)}
    if ' - ' in title: keys.add(norm(title.replace(' - ', ' ')))
    # No-Intro puts "The" at the end: "Legend of Zelda, The - ..."
    keys.add(norm(re.sub(r', The\b', '', title)))
    for k in keys:
        if k in lists:
            found[code[:3]].add(lists[k][0]); matched.add(k)
missing = [lists[k][1] for k in lists if k not in matched]
print('codes with a type:', len(found), ' conflicts:', {c: t for c, t in found.items() if len(t) > 1})
print('list names not matched:', len(missing)); print('  ' + '\n  '.join(missing))
with open(OUT, 'w') as f:
    for c in sorted(found):
        if len(found[c]) == 1: f.write(f'{c}\t{next(iter(found[c]))}\n')
# Names that the list spells otherwise than No-Intro, matched by hand from the library's file names (the type is the list's)
extra = {'NFH': 'eeprom4k', 'NDU': 'eeprom4k', 'NMR': 'eeprom4k', 'NNA': 'eeprom4k', 'NSC': 'eeprom4k', 'NWR': 'eeprom4k',
         'NRZ': 'eeprom16k', 'NEP': 'eeprom16k', 'CPS': 'sram'}
with open(OUT, 'a') as f:
    for c, t in extra.items():
        if c not in found: f.write(f'{c}\t{t}\n')
# No-Intro names the first Japanese one (code CPS) "Pokemon Stadium" too; the list's "Pocket Monsters Stadium (JPN)" is SRAM
rows = [l for l in open(OUT) if not l.startswith('CPS\t')] + ['CPS\tsram\n']
open(OUT, 'w').writelines(sorted(rows))
