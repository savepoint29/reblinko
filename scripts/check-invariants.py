#!/usr/bin/env python3
"""Run all fast executable architecture, migration, dialect, contract, and hygiene invariants."""
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

CHECKS = [
    ["python3", "scripts/check-dependency-boundaries.py"],
    ["python3", "scripts/check-migrations.py"],
    ["python3", "scripts/check-sqlite-dialect.py"],
    ["python3", "scripts/check-repo-hygiene.py"],
    ["python3", "scripts/check-dockerfile-parity.py"],
    ["python3", "scripts/generate-ts-client.py", "--check"],
    ["python3", "scripts/frontend-call-map.py", "--check", "--require-native"],
]


def main() -> int:
    for cmd in CHECKS:
        res = subprocess.run(cmd, cwd=ROOT)
        if res.returncode != 0:
            print(f"check-invariants: FAILED on {' '.join(cmd)}", file=sys.stderr)
            return res.returncode
    print("check-invariants: all 7 checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
