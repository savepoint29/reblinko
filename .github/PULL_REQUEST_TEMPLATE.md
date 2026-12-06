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

- [ ] No new dependencies from `blinko-core` to `blinko-infra` or `blinko-compat`
- [ ] Additive SQL migrations (PostgreSQL + SQLite) & snapshot table classification updated (if schema changed)
- [ ] `openapi.json` and generated TypeScript clients updated (if `/api/v2/*` contract changed)
