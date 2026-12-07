#!/usr/bin/env python3
"""Enforce SQLite dialect safety across SQLite adapter modules (replaces SQLITE_DIALECT.md rules)."""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INFRA_SRC = ROOT / "crates/blinko-infra/src"

# Patterns inside SQLite SQL literals that either syntax-error or silently misbehave in SQLite.
FORBIDDEN_SQL = [
    (re.compile(r"\bILIKE\b", re.IGNORECASE), "PostgreSQL-only ILIKE (use lower(x) LIKE lower(y))"),
    (re.compile(r"\bFOR\s+(?:UPDATE|SHARE)\b", re.IGNORECASE), "PostgreSQL-only FOR UPDATE/SHARE (use BEGIN IMMEDIATE)"),
    (re.compile(r"\bNOW\s*\(\s*\)", re.IGNORECASE), "PostgreSQL-only NOW() (bind epoch millis or use CURRENT_TIMESTAMP)"),
    (re.compile(r"\bCAST\s*\([^)]+\bAS\s+jsonb\b", re.IGNORECASE), "Silent SQLite footgun CAST(... AS jsonb)"),
    (re.compile(r"::(?:jsonb|bigint|int|integer|text|uuid|timestamptz)\b", re.IGNORECASE), "Silent SQLite footgun PG ::type cast"),
    (re.compile(r"\bANY\s*\(\s*\$", re.IGNORECASE), "PostgreSQL-only ANY($n) array binding (use json_each or IN)"),
    (re.compile(r"\bpg_advisory_xact_lock\b", re.IGNORECASE), "PostgreSQL-only advisory lock"),
    (re.compile(r"\bJOIN\s+LATERAL\b", re.IGNORECASE), "PostgreSQL-only LATERAL join"),
]

# Extract raw or double-quoted Rust string literals (best-effort, skipping // line comments).
STRING_RE = re.compile(r'r#"(.*?)"#|"(?:\\.|[^"\\])*"', re.DOTALL)
SQL_HINT_RE = re.compile(r"\b(?:SELECT|INSERT|UPDATE|DELETE|CREATE\s+TABLE|CREATE\s+INDEX|ALTER\s+TABLE|WITH)\b", re.IGNORECASE)


def strip_line_comments(text: str) -> str:
    out = []
    for line in text.splitlines():
        stripped = line.lstrip()
        if stripped.startswith("//"):
            out.append("")
        else:
            out.append(line)
    return "\n".join(out)


def sqlite_sources() -> list[tuple[Path, str, int]]:
    """Return (path, body_text, start_line_offset) segments containing SQLite SQL."""
    segments: list[tuple[Path, str, int]] = []
    sqlite_impl_re = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|impl)\b[^\n]*\bSqlite\w*", re.MULTILINE)
    other_impl_re = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|impl)\b[^\n]*\bPostgres\w*", re.MULTILINE)

    for p in sorted(INFRA_SRC.rglob("*.rs")):
        rel = p.relative_to(INFRA_SRC).as_posix()
        cleaned = strip_line_comments(p.read_text(encoding="utf-8"))
        test_idx = cleaned.find("#[cfg(test)]")
        body = cleaned[:test_idx] if test_idx != -1 else cleaned
        if rel.startswith("sqlite/") or "sqlite" in p.name:
            segments.append((p, body, 0))
            continue
        # Dual-backend file (e.g. plugins.rs, two_factor.rs): scan every Sqlite* struct/impl section.
        if "SqlitePool" not in body:
            continue
        for match in sqlite_impl_re.finditer(body):
            start = match.start()
            next_pg = other_impl_re.search(body, match.end())
            end = next_pg.start() if next_pg else len(body)
            line_offset = body.count("\n", 0, start)
            segments.append((p, body[start:end], line_offset))
    return segments


def main() -> int:
    violations: list[str] = []
    sources = sqlite_sources()
    checked_files = {p for p, _, _ in sources}
    for path, body, line_offset in sources:
        for match in STRING_RE.finditer(body):
            lit = match.group(1) if match.group(1) is not None else match.group(0)[1:-1]
            if not SQL_HINT_RE.search(lit):
                continue
            line_no = line_offset + body.count("\n", 0, match.start()) + 1
            for pattern, reason in FORBIDDEN_SQL:
                if pattern.search(lit):
                    rel = path.relative_to(ROOT)
                    violations.append(f"{rel}:{line_no}: {reason}")
    if violations:
        for v in violations:
            print(f"check-sqlite-dialect: {v}", file=sys.stderr)
        return 1
    print(f"sqlite dialect: ok ({len(checked_files)} files checked)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
