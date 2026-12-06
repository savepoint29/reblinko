#!/usr/bin/env python3
"""Inventory the bundled frontend; frozen p0 inventory remains unchanged."""
import argparse
import json
import re
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--check', action='store_true')
parser.add_argument('--require-native', action='store_true', help='Reject legacy call sites in the bundled frontend')
args = parser.parse_args()
root = Path(__file__).resolve().parent.parent
calls = []
for path in sorted((root / 'web/src').rglob('*')):
    if path.suffix not in {'.ts', '.tsx'} or path.name == 'generated.ts':
        continue
    for line, text in enumerate(path.read_text().splitlines(), 1):
        for match in re.finditer(r"(?:trpcCall(?:<[^>]+>)?\(['\"]([^'\"]+)|['\"](/(?:v1|api/trpc)/[^'\"]+)|(?:client|nativeClient\(\))\.([A-Za-z]+)\(|api\.([A-Za-z]+)\.([A-Za-z]+)\.(?:query|mutate)\()", text):
            procedure, route, method, domain, facade_method = match.groups()
            calls.append({'file': str(path.relative_to(root)), 'line': line,
                          'kind': 'native-client' if method else 'typed-facade' if domain else 'legacy',
                          'target': method or (domain + '.' + facade_method if domain else None) or route or ('/api/trpc/' + procedure)})
result = {'scope': 'Source call inventory, including preserved dormant modules and rollback shell. Typed facade targets require capability/reachability review; counts do not prove enabled-page parity. Dynamic transport and historical clients require review',
          'baseline': 'p0/frontend-call-map.json (immutable upstream inventory)',
          'calls': calls}
output = root / 'docs/p9/frontend-call-map.json'
rendered = json.dumps(result, indent=2) + '\n'
if args.check:
    if not output.exists() or output.read_text() != rendered:
        raise SystemExit('frontend call map is stale; run scripts/frontend-call-map.py')
else:
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(rendered)
print(f'{len(calls)} call sites; {sum(c["kind"] == "legacy" for c in calls)} legacy')

if args.require_native and any(c['kind'] == 'legacy' for c in calls):
    raise SystemExit('Bundled frontend still has legacy API calls')
