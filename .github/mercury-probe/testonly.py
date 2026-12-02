#!/usr/bin/env python3
"""List Rust files that are test-only by construction, under SRC:
 - everything in a Cargo integration-test directory crates/*/tests/
 - module files declared only behind #[cfg(test)] (mod x;), and every file
   below such a module's directory (its submodules).
Prints one relative path per line. Production files are never listed: a module
file declared without #[cfg(test)] anywhere is kept."""
import os, re, sys
src = sys.argv[1]
decl = re.compile(r'((?:#\[[^\]]*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;')
def modfile(f, name, attrs):
    m = re.search(r'#\[path\s*=\s*"([^"]+)"\]', attrs)
    d = os.path.dirname(f); stem = os.path.basename(f)[:-3]
    base = d if stem in ('mod', 'lib', 'main') else os.path.join(d, stem)
    if m: return os.path.normpath(os.path.join(d if stem in ('mod','lib','main') else d, m.group(1)))
    for c in (os.path.join(base, name + '.rs'), os.path.join(base, name, 'mod.rs')):
        if os.path.exists(c): return c
    return None
test_only, prod = set(), set()
files = []
for root, ds, fs in os.walk(src):
    ds[:] = [x for x in ds if x not in ('.git', 'target')]
    files += [os.path.join(root, x) for x in fs if x.endswith('.rs')]
for f in files:
    rel = os.path.relpath(f, src).split(os.sep)
    if len(rel) > 2 and rel[0] == 'crates' and rel[2] == 'tests':
        test_only.add(f); continue
    t = open(f, encoding='utf-8', errors='replace').read()
    for m in decl.finditer(t):
        p = modfile(f, m.group(2), m.group(1))
        if not p: continue
        (test_only if re.search(r'#\[cfg\(test\)\]', m.group(1)) else prod).add(p)
# submodules of a test-only module are test-only
changed = True
while changed:
    changed = False
    for f in files:
        if f in test_only: continue
        for t in list(test_only):
            stem = t[:-3]; d = os.path.dirname(t) if os.path.basename(t) == 'mod.rs' else stem
            if f.startswith(d + os.sep):
                test_only.add(f); changed = True; break
test_only -= prod  # declared as production somewhere: keep it
for f in sorted(test_only): print(os.path.relpath(f, src))
