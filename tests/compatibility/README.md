# Compatibility tests

Black-box and adapter-level comparison against the frozen Node Blinko baseline.

- Sanitize and stabilize fixtures.
- Normalize only documented nondeterministic fields.
- Treat error codes, authorization decisions, request translation, and state transitions as strict unless deliberately changed.
- Classify every difference as compatible, deliberate change, or bug.
- Never update snapshots only to hide regression.

## P2 Auth + Notes differential layer

`fixtures/compat/p2-node-rust.json` freezes source-derived Blinko 1.8.8 Node behavior for the P2 Auth/Notes boundary. `crates/blinko-compat/tests/p2_differential.rs` executes the Rust adapters and compares their normalized outputs with those frozen Node-side expectations.

The P2 CI test is deterministic and does not boot the full historical Node application. Full live Node-vs-Rust black-box execution remains a release/migration validation step once the legacy facade can run end-to-end.
