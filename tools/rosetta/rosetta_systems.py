"""Per-system differences for the ROSETTA research engine: where the games are, which emulator wrapper runs them, how RAM is addressed,
and the wording the model sees. The engine (local_researcher.py, local_experiment.py, rosetta_job.py) is the same for every system;
adding a system means adding a profile here, a disassembler and an emulator wrapper with the md.py interface (run, image, cheat, r8/w8, ram dump).
The Mega Drive profile carries exactly the values the engine always used."""
import copy, json, os, re

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))   # the research folder this file sits in (tools/..)

PROFILES = {
    'megadrive': dict(id='megadrive', name='Mega Drive', games_dir=None, exts=('.md',), rom_name='game.md',
                      out_dir='megadrive', emu='md', ram_mask=0xFFFF, scan='mdscan.py', cpu='68000', has_auto_leads=True),
    'snes': dict(id='snes', name='Super Nintendo (SNES)', games_dir=None, exts=('.sfc', '.smc'), rom_name='game.sfc',
                 out_dir='snes', emu='snes', ram_mask=0x1FFFF, scan='snesscan.py', cpu='65816', has_auto_leads=False),
}


# Systems that are planned but have no research tools yet (shown as "not supported yet" with the reason).
PLANNED = {'nes': 'not yet', 'mastersystem': 'not yet', 'pcengine': 'not yet', 'amiga': 'not yet', 'psx': 'not yet', 'n64': 'its tools exist separately and are not wired into the Research Centre yet'}


def supported():
    """{system id: (supported, reason)} for the Research Centre. One table: adding a system here (plus its disassembler and emulator wrapper) is all
    the bridge needs; raise BRIDGE_VERSION in rosetta_bridge.py when this table changes."""
    out = {k: (True, '') for k in PROFILES}
    out.update({k: (False, v) for k, v in PLANNED.items() if k not in PROFILES})
    return out


def games_dir(system):
    """Folder holding this system's game files, from research/game-folders.json ({"snes": "/path"}); None when not set. Bare game names are looked
    up there; a game given as an absolute path (from Blue's library) needs no folder."""
    try: return json.load(open(os.path.join(ROOT, 'research', 'game-folders.json'))).get(system) or None
    except (OSError, ValueError): return None


def profile(system):
    p = dict(PROFILES[system]); p['games_dir'] = games_dir(system)
    return p


_SNES_PROMPT = """You are a careful game archaeologist investigating one Super Nintendo ROM for developer menus, debug modes, level selects,
unused content and leftover test code. There is no automatic branch testing for this system yet: you do the reading and the testing.
How this machine works: the CPU is a 65816. REP/SEP change the accumulator and index width, so after REP #$20 a LDA #imm is 16-bit; pass
m16 or x16 to disassemble when a routine starts in 16-bit mode. ROM is mapped at bank:8000-FFFF (LoROM; the tool tells you the layout),
work RAM is 7E0000-7FFFFF and 0000-1FFF mirrors its first 8 KB, hardware registers are 2100-21FF and 4200-43FF. disassemble takes a CPU
ADDRESS; hexdump, search_text and rom_patches use FILE OFFSETS; search results and references show both.
Techniques that worked on real games (any system):
1. Debug flags: code reads a RAM byte and branches around a debug menu or level select. Find the byte with find_references on the RAM address
   the code loads, write it with ram_writes on the title screen, then press start.
2. Level and room selects: a level-number variable is written by the title or password code; write it in RAM, or change the immediate that sets it.
3. Orphan routines: a routine nothing calls. Point an existing JSR/JSL at it with rom_patches, or write the variables it reads.
4. Button-sequence cheats and passwords compare a short byte table with input; find the table and the comparison, press the buttons.
5. Unused text: strings no pointer reaches. Many SNES games store text in a custom tile order, so search_text may find nothing; then follow
   references and use the picture.
Standard codes can be tested on the untouched ROM: pass Pro Action Replay codes such as 7E0DBE:63 in cheats.
Prove with experiment (same inputs, untouched versus changed; it reports screen difference and memory). A frozen or black screen is not a
result. Disassemble one routine at a time, state a hypothesis (which flag or branch gates the feature), then test it. Never repeat a call.
Hex addresses are copied exactly as printed. A string existing is not a finding; record only what you have seen work, or a lead someone
could follow, and say which."""


def prompt(system, md_prompt):
    return md_prompt if system == 'megadrive' else _SNES_PROMPT


def specs(system, base):
    """The tool list the model sees. Mega Drive: unchanged. Others: same tools, system-specific descriptions and arguments."""
    if system == 'megadrive': return base
    out = copy.deepcopy(base)
    A = {'type': 'string', 'description': 'hexadecimal, e.g. 008000'}
    for t in out:
        f = t['function']
        if f['name'] == 'disassemble':
            f['description'] = '65816 disassembly from a CPU ADDRESS (bank and offset, six hex digits such as 008000). m16/x16 = start in 16-bit accumulator/index mode.'
            f['parameters'] = {'type': 'object', 'properties': {'address': A, 'count': {'type': 'integer'}, 'm16': {'type': 'boolean'}, 'x16': {'type': 'boolean'}},
                               'required': ['address']}
        elif f['name'] == 'find_references':
            f['description'] = ('For a RAM address (7E0000-7FFFFF or 0000-1FFF): code that reads or writes it. For a ROM CPU address: calls, jumps and pointers '
                                'to it. Hits show file offset and CPU address.')
        elif f['name'] == 'hexdump': f['description'] = 'Show ROM bytes at a FILE OFFSET.'
        elif f['name'] == 'search_text': f['description'] = 'Search readable strings in the ROM (regex, case-insensitive). Hits show file offset and CPU address.'
        elif f['name'] == 'experiment':
            f['description'] = ('Run the emulator twice with the same inputs: untouched, then with your changes; compare screens. '
                                'script tokens: w600 (wait 600 frames, 60 per second), start, select, a, b, x, y, l, r, up+a (press), right*60 (hold 60 frames), '
                                'shot (capture; max 4 kept). rom_patches offsets are FILE OFFSETS, hex is the new bytes (EA = NOP). cheats are Pro Action Replay '
                                'codes like 7E0DBE:63. All addresses and RAM values are hexadecimal text; work RAM is 7E0000-7FFFFF.')
    return out


def digest(g):
    """A short, mechanical orientation for systems without an automatic lead finder: header, layout and keyword strings with addresses."""
    import re, snes_dis
    mp = g.map
    lines = [f'ROM layout: {mp["kind"]}{", copier header 512 bytes" if mp["header"] else ""}; internal title {mp["title"]!r}; header checksum {"consistent" if mp["checksum_ok"] else "NOT consistent"}.']
    try:
        reset = int.from_bytes(g.rom[mp['header'] + (0x7FFC if mp['kind'] == 'lorom' else 0xFFFC):][:2], 'little')
        lines.append(f'Reset vector: 00:{reset:04X} (start disassembling the boot code there with disassemble address=00{reset:04X}).')
    except Exception: pass
    key = re.compile(r'debug|test|cheat|level|stage|select|sound|secret|hidden|password|option|mode|map|round|world|area', re.I)
    hits = [f'{o:06X} (cpu {snes_dis.to_cpu(o, mp):06X}) {t[:60]}' for o, t in g.strings if len(t) >= 5 and key.search(t)]
    lines.append(f'{len(hits)} keyword strings' + (':' if hits else '.'))
    lines += hits[:25]
    return '\n'.join(lines)


def _base(name):
    """A game's name without its file extension and without (region)/[tag] groups, lower case: 'Fixture Quest (USA).md' and 'Fixture Quest' compare equal."""
    n = str(name or '').strip()
    base, dot, ext = n.rpartition('.')
    if dot and 1 <= len(ext) <= 4 and ' ' not in ext: n = base
    n = re.sub(r'[\(\[][^\)\]]*[\)\]]', ' ', n)
    return ' '.join(n.lower().split())


def _catalogue_notes(system, title, file_name):
    """What the collection already holds for this game: {'exact': [...], 'same_game': [...]}. A note counts as 'exact' only when it lists
    this very file name; a note that only names the same game is kept apart and is never presented as true for this file."""
    out = {'exact': [], 'same_game': []}
    folder = os.path.join(ROOT, 'discoveries', 'catalogue', system or '_')
    try: names = sorted(os.listdir(folder))
    except OSError: return out
    for n in names[:2000]:
        if not n.endswith('.json'): continue
        try:
            with open(os.path.join(folder, n)) as f: d = json.load(f)
        except Exception: continue
        if not isinstance(d, dict) or not d.get('discoveries'): continue
        files = [x.get('name') for x in d.get('files', []) if isinstance(x, dict)]
        for item in d['discoveries'][:20]:
            if not isinstance(item, dict): continue
            line = '%s [%s]' % (str(item.get('title') or item.get('name') or 'finding')[:120], str(item.get('status') or 'not verified')[:40])
            if file_name and file_name in files: out['exact'].append(line)
            elif title and _base(d.get('game', '')) and _base(d.get('game', '')) == _base(title): out['same_game'].append(line)
    return out


def grounding(game):
    """The facts a question about one game is answered from, and a plain summary of them for the window.
    game: {title, platform, file_name, system (research id or ''), size, verified (bool)} from EmuWiz. Nothing is read from the game file itself."""
    title, plat, fname = game.get('title', ''), game.get('platform', ''), game.get('file_name', '')
    system = game.get('system') or ''
    lines = ['Game: %s' % title, 'System: %s' % (plat or 'unknown'), 'File: %s' % (fname or 'unknown')]
    if game.get('size'): lines.append('File size: %s bytes' % game['size'])
    lines.append('Identity: %s' % ('verified against a catalogue (exact file match)' if game.get('verified') else 'not verified against a catalogue; treat the title as a label only'))
    notes = _catalogue_notes(system, title, fname)
    if notes['exact']: lines.append('Findings recorded for this exact file:\n- ' + '\n- '.join(notes['exact']))
    else: lines.append('Findings recorded for this exact file: none.')
    if notes['same_game']: lines.append('Findings recorded for the same game name but NOT shown to apply to this file (unverified here):\n- ' + '\n- '.join(notes['same_game']))
    emu = None
    if system in PROFILES:
        pr = PROFILES[system]
        emu = 'Research tools exist for this system: %s CPU, run in a disposable emulator session on a copy of the file.' % pr['cpu']
    else:
        emu = 'No research tools are wired in for this system yet, so nothing can be tested in an emulator here.'
    lines.append(emu)
    return {'text': '\n'.join(lines), 'exact': len(notes['exact']), 'same_game': len(notes['same_game']), 'emulator': system in PROFILES,
            'verified': bool(game.get('verified'))}
