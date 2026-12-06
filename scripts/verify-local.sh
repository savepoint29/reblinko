#!/usr/bin/env bash
# Full delivery gate. Database fixtures require CREATE/DROP DATABASE privileges.
set -euo pipefail
cd "$(dirname "$0")/.."
# P10 requires real S3-compatible contracts in addition to PostgreSQL.
# Start the isolated server with scripts/start-test-s3.sh before this gate.
curl -fsS http://127.0.0.1:9000/minio/health/ready >/dev/null
export BLINKO_STORAGE_RESTORE_PROFILES='[{"id":"legacy","endpoint":"http://127.0.0.1:9000","bucket":"blinko-p10-restore","region":"us-east-1","access_key_id":"minioadmin","secret_access_key":"minioadmin","r2":false}]'
python3 scripts/check-dependency-boundaries.py
python3 scripts/check-dockerfile-parity.py
python3 scripts/generate-ts-client.py --check
python3 scripts/test-generated-client.py
python3 scripts/test-postgres-runner.py
python3 scripts/frontend-call-map.py --check --require-native
cargo fmt --all -- --check
cargo check --locked --release --workspace --all-targets
cargo clippy --locked --release --workspace --all-targets -- -D warnings
cargo test --locked --release --workspace --all-targets
python3 scripts/test-postgres.py
npm ci --prefix web --no-audit --no-fund
npm run check:facade --prefix web
bash scripts/test-ai-streams.sh
node scripts/test-front-capabilities.cjs
node scripts/test-upstream-facade.cjs
node scripts/test-upstream-save.cjs
node scripts/test-p95-mcp-facade.cjs
node scripts/test-p95-data-operations.cjs
node scripts/test-p95-note-dates.cjs
node scripts/test-p95-resource-paths.cjs
node scripts/test-resource-resolver.cjs
node scripts/test-resource-download.cjs
node scripts/test-catalog-hast.cjs
node scripts/test-media-pool.cjs
node scripts/test-media-lifecycle.cjs
node scripts/test-renewable-media.cjs
node scripts/test-p95-shared-note-actions.cjs
node scripts/test-plugin-host.cjs
node scripts/test-plugin-themes.cjs
npm run build --prefix web
