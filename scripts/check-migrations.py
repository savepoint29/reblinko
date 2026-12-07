#!/usr/bin/env python3
"""Enforce migration immutability (PostgreSQL) and monotonic numbering (PG + SQLite)."""
import hashlib
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PG_DIR = ROOT / "crates/blinko-infra/migrations"
LOCKFILE = ROOT / "scripts/published-migrations.sha256"
SQLITE_SCHEMA = ROOT / "crates/blinko-infra/src/sqlite/schema.rs"

PG_NAME_RE = re.compile(r"^(\d{4})_[a-z0-9_]+\.sql$")


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_postgres(errors: list[str]) -> None:
    if not LOCKFILE.exists():
        errors.append(f"missing lockfile: {LOCKFILE.relative_to(ROOT)}")
        return

    expected: dict[str, str] = {}
    for line in LOCKFILE.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        digest, rel = line.split(None, 1)
        expected[rel.strip()] = digest.strip()

    for rel, digest in sorted(expected.items()):
        p = ROOT / rel
        if not p.exists():
            errors.append(f"published migration deleted: {rel}")
            continue
        actual = sha256(p)
        if actual != digest:
            errors.append(
                f"published migration modified (forbidden): {rel} "
                f"(expected {digest[:12]}, got {actual[:12]})"
            )

    sql_files = sorted(PG_DIR.glob("*.sql"))
    nums: list[int] = []
    for p in sql_files:
        m = PG_NAME_RE.match(p.name)
        if not m:
            errors.append(f"invalid PG migration filename: {p.relative_to(ROOT)}")
            continue
        nums.append(int(m.group(1)))

    if nums != list(range(1, len(nums) + 1)):
        errors.append(
            f"PG migration numbers must be contiguous 1..={len(nums)}, got {nums}"
        )


def check_sqlite(errors: list[str]) -> None:
    text = SQLITE_SCHEMA.read_text(encoding="utf-8")
    start = text.find("pub const MIGRATIONS")
    if start == -1:
        errors.append("sqlite/schema.rs: could not locate pub const MIGRATIONS")
        return
    end = text.find("];", start)
    block = text[start:end]
    versions = [int(v) for v in re.findall(r"version:\s*(\d+)", block)]
    names = re.findall(r'name:\s*"([^"]+)"', block)
    if versions != list(range(1, len(versions) + 1)):
        errors.append(
            f"SQLite MIGRATIONS versions must be contiguous 1..={len(versions)}, got {versions}"
        )
    if len(set(names)) != len(names):
        errors.append(f"SQLite MIGRATIONS contains duplicate names: {names}")


def main() -> int:
    errors: list[str] = []
    check_postgres(errors)
    check_sqlite(errors)
    if errors:
        for err in errors:
            print(f"check-migrations: {err}", file=sys.stderr)
        return 1
    print("migrations: ok (published PG immutable; PG + SQLite monotonic)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
