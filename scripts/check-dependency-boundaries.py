#!/usr/bin/env python3
"""Enforce crate dependency boundaries and unsafe_code=forbid across the workspace."""
from pathlib import Path
import sys
import tomllib

RULES = {
    "crates/blinko-core/Cargo.toml": {
        "blinko-contract",
        "blinko-infra",
        "blinko-compat",
        "blinko-native",
        "reqwest",
        "axum",
        "sqlx",
        "object_store",
        "rusqlite",
        "libsqlite3-sys",
    },
    "crates/blinko-contract/Cargo.toml": {
        "blinko-core",
        "blinko-infra",
        "blinko-compat",
        "blinko-native",
        "sqlx",
        "axum",
        "reqwest",
    },
    "crates/blinko-infra/Cargo.toml": {
        "blinko-compat",
        "blinko-native",
    },
    "crates/blinko-compat/Cargo.toml": {
        "blinko-infra",
        "blinko-native",
        "sqlx",
        "axum",
        "reqwest",
        "object_store",
    },
}

violations = []
workspace = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))
workspace_dependencies = workspace.get("workspace", {}).get("dependencies", {})

unsafe_lint = (
    workspace.get("workspace", {})
    .get("lints", {})
    .get("rust", {})
    .get("unsafe_code")
)
if unsafe_lint != "forbid":
    violations.append('Cargo.toml: [workspace.lints.rust] unsafe_code must be "forbid"')

for manifest_name, forbidden in RULES.items():
    manifest = tomllib.loads(Path(manifest_name).read_text(encoding="utf-8"))
    dependencies = {}
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        dependencies.update(manifest.get(section, {}))
    package_names = set(dependencies)
    for name, spec in dependencies.items():
        if isinstance(spec, dict):
            if spec.get("workspace"):
                spec = workspace_dependencies.get(name, spec)
            if not isinstance(spec, dict):
                continue
            package_names.add(spec.get("package", name))
    found = sorted(forbidden.intersection(package_names))
    if found:
        violations.append(f"{manifest_name}: forbidden dependencies: {', '.join(found)}")

if violations:
    print("\n".join(violations), file=sys.stderr)
    raise SystemExit(1)

print("dependency boundaries: ok")
