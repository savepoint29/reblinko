## Summary

<!-- Describe what this PR changes and why. -->

## Changes

- 

## Verification

<!-- List only commands that were actually executed and passed. -->

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --locked --workspace --all-targets -- -D warnings`
- [ ] `cargo test --locked --workspace --all-targets`
- [ ] `npm run check:facade --prefix web && npm run build --prefix web`
- [ ] Additional integration / Docker checks (if applicable):

## Checklist

- [ ] `python3 scripts/check-invariants.py` passes (dependency boundaries, migration lock, SQLite dialect, repo hygiene, generated TS client)
