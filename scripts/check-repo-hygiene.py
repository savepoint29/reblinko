#!/usr/bin/env python3
"""Enforce repo hygiene invariants mechanically:
- Zero compile-time sqlx::query! macros (no DB needed at build time).
- Zero legacy systemjs usage in web/.
- Zero hardcoded personal/workspace paths in code or scripts.
- Dockerfile has no sub-path VOLUME shadowing /data/blinko, and compose files forward security env vars.
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> int:
    errors: list[str] = []

    # 1. Zero compile-time sqlx::query! macros across Rust crates
    macro_re = re.compile(r"\bsqlx::query(?:_as|_scalar)?!")
    for base in (ROOT / "crates", ROOT / "runtimes", ROOT / "tools"):
        for p in sorted(base.rglob("*.rs")):
            text = p.read_text(encoding="utf-8")
            for idx, line in enumerate(text.splitlines(), 1):
                if line.lstrip().startswith("//"):
                    continue
                if macro_re.search(line):
                    errors.append(
                        f"{p.relative_to(ROOT)}:{idx}: compile-time sqlx macro forbidden (use runtime sqlx::query)"
                    )

    # 2. Zero systemjs in web/package.json or web/src
    pkg = json.loads((ROOT / "web/package.json").read_text(encoding="utf-8"))
    for section in ("dependencies", "devDependencies"):
        for dep in pkg.get(section, {}):
            if "systemjs" in dep.lower():
                errors.append(f"web/package.json: forbidden legacy dependency {dep}")
    for p in sorted((ROOT / "web/src").rglob("*")):
        if p.is_file() and p.suffix in {".ts", ".tsx", ".js", ".jsx"}:
            if "systemjs" in p.read_text(encoding="utf-8").lower():
                errors.append(f"{p.relative_to(ROOT)}: forbidden systemjs reference")

    # 3. Zero hardcoded machine/workspace paths in code & scripts
    bad_path_re = re.compile(r"/workspace/blinko-rust|/home/antigravity|F:/AICode")
    for base in (ROOT / "crates", ROOT / "runtimes", ROOT / "tools", ROOT / "web/src"):
        for p in sorted(base.rglob("*")):
            if not p.is_file() or p.suffix not in {".rs", ".ts", ".tsx", ".js", ".cjs", ".mjs"}:
                continue
            for idx, line in enumerate(p.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
                if bad_path_re.search(line):
                    errors.append(f"{p.relative_to(ROOT)}:{idx}: hardcoded machine path")

    # 4. Dockerfile must not declare sub-path VOLUME shadowing /data/blinko
    dockerfile = (ROOT / "Dockerfile").read_text(encoding="utf-8")
    if re.search(r"^\s*VOLUME\s+.*(?:/data/blinko/files|/data/blinko/operations)", dockerfile, re.MULTILINE):
        errors.append("Dockerfile: sub-path VOLUME shadows compose.sqlite.yaml /data/blinko mount")

    # 5. Compose files must forward security-critical environment variables
    required_env = ("BLINKO_TRUSTED_PROXIES", "BLINKO_PUBLIC_URL", "BLINKO_MCP_ALLOWED_ORIGINS")
    for compose_name in ("compose.yaml", "compose.sqlite.yaml"):
        ctext = (ROOT / compose_name).read_text(encoding="utf-8")
        for var in required_env:
            if f"{var}:" not in ctext:
                errors.append(f"{compose_name}: missing forwarded security env var {var}")

    # 6. Tracked markdown docs: zero private Notion URLs and zero broken relative links
    import subprocess
    md_files = subprocess.check_output(
        ["git", "-C", str(ROOT), "ls-files", "*.md"], text=True
    ).splitlines()
    link_re = re.compile(r"\[[^\]]+\]\(([^)#]+)\)")
    for rel_md in md_files:
        p = ROOT / rel_md
        if not p.exists():
            continue
        text = p.read_text(encoding="utf-8", errors="ignore")
        for idx, line in enumerate(text.splitlines(), 1):
            if "app.notion.com" in line:
                errors.append(f"{rel_md}:{idx}: forbidden private Notion URL")
            for match in link_re.finditer(line):
                target = match.group(1).strip()
                if target.startswith(("http://", "https://", "mailto:", "#")):
                    continue
                if not (p.parent / target).resolve().exists():
                    errors.append(f"{rel_md}:{idx}: broken relative link -> {target}")

    if errors:
        for err in errors:
            print(f"check-repo-hygiene: {err}", file=sys.stderr)
        return 1
    print("repo hygiene: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
