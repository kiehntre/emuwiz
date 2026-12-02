#!/usr/bin/env python3
"""Compare two SARIF files; print COUNTS ONLY (public log: no rule, file or line)."""
import json, sys, re
full, notest, removed_list, src = sys.argv[1:5]
removed = set(open(removed_list).read().split())
def res(p):
    out = set()
    for run in json.load(open(p))['runs']:
        for r in run.get('results', []):
            loc = r['locations'][0]['physicalLocation']
            reg = loc.get('region', {})
            out.add((r.get('ruleId'), loc['artifactLocation']['uri'], reg.get('startLine'), reg.get('startColumn')))
    return out
F, N = res(full), res(notest)
def in_test_module(uri, line):
    try: lines = open(f'{src}/{uri}', encoding='utf-8', errors='replace').read().split('\n')
    except OSError: return False
    for i, l in enumerate(lines[:line]):
        if l.strip() == '#[cfg(test)]' and i + 1 < len(lines) and re.match(r'\s*(pub\s+)?mod\s+\w+\s*\{', lines[i+1]):
            return True
    return False
Fp = {r for r in F if r[1] not in removed}
missing = Fp - N
mt = sum(1 for r in missing if r[2] and in_test_module(r[1], r[2]))
print(f'results full={len(F)} notest={len(N)}')
print(f'full results in removed test files={len(F)-len(Fp)}')
print(f'full results in kept files={len(Fp)}; missing from notest={len(missing)} (inside inline #[cfg(test)] modules: {mt}, elsewhere: {len(missing)-mt})')
print(f'results only in notest={len(N-F)}')
