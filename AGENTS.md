# Checks

Run before finishing:
- `python3 scripts/check-invariants.py`
- `cargo fmt --all -- --check`
- `cargo test --locked -p blinko-core -p blinko-infra -p blinko-native`

Never report unrun tests as passed.
