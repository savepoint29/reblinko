# Contributing to Reblinko

Thank you for your interest in contributing to **Reblinko**!

## Development Prerequisites

- **Rust**: pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`rustfmt` and `clippy` components installed)
- **Node.js & npm**: Node.js 22+ (CI pins Node 24 / npm 11)
- **Python 3**: used by contract, client generation, and integration test scripts
- **Docker** *(optional, for full PostgreSQL/pgvector and container tests)*

## Fast Local Development Loop

### Backend + Frontend HMR

1. Start the backend locally with SQLite (zero external dependencies) or a loopback-bound PostgreSQL container:

   ```bash
   # Option A: SQLite
   BLINKO_BIND=127.0.0.1:3000 \
   BLINKO_DATABASE_URL=sqlite:./dev.sqlite \
   BLINKO_STORAGE_ROOT=./data/files \
   BLINKO_OPERATIONS_ROOT=./data/operations \
   cargo run -p blinko-native -- all

   # Option B: PostgreSQL (publishes only to 127.0.0.1:5432 with matching credentials)
   docker run -d --name blinko-dev-pg -p 127.0.0.1:5432:5432 \
     -e POSTGRES_USER=blinko -e POSTGRES_PASSWORD=dev-password -e POSTGRES_DB=blinko \
     pgvector/pgvector:pg14
   BLINKO_BIND=127.0.0.1:3000 \
   BLINKO_DATABASE_URL=postgresql://blinko:dev-password@127.0.0.1:5432/blinko \
   BLINKO_STORAGE_ROOT=./data/files \
   BLINKO_OPERATIONS_ROOT=./data/operations \
   cargo run -p blinko-native -- all
   ```

2. Run the Vite frontend dev server (proxies API requests to `127.0.0.1:3000`):

   ```bash
   npm ci --prefix web
   npm run dev --prefix web
   ```

   Open `http://127.0.0.1:1111`.

### Testing a Production Frontend Bundle Against Docker

First ensure `.env` is configured (with `POSTGRES_PASSWORD`) and the app image has been built once:

```bash
cp .env.example .env   # then set POSTGRES_PASSWORD
docker compose build app
```

Then rebuild `web/dist` and mount it directly into the existing container without recompiling Rust:

```bash
npm run build --prefix web
docker compose -f compose.yaml -f compose.dev.yaml up -d --no-build app
```

---

## Architecture Rules

Please keep the workspace boundaries intact:

1. **Pure Core (`crates/blinko-core`)**: Domain types and application services must not depend on `blinko-infra`, `blinko-compat`, SQLx, or HTTP frameworks. Verified automatically by `python3 scripts/check-dependency-boundaries.py`.
2. **Dual-Engine Parity**: Features targeting both PostgreSQL and SQLite must add additive migrations in both `crates/blinko-infra/migrations/` (PostgreSQL) and `crates/blinko-infra/src/sqlite/schema.rs` (SQLite), and classify every new table in `crates/blinko-infra/src/platform_snapshot/mod.rs`. Never edit an already-published migration.
3. **Contract-First TypeScript Client**: When changing `/api/v2/*` routes or DTOs in `crates/blinko-contract`, update `crates/blinko-contract/src/openapi.json` (preserving existing key order) and regenerate clients:

   ```bash
   python3 scripts/generate-ts-client.py
   ```

4. **Frontend Native API Only**: Frontend code must call the generated native client (`/api/v2/*`) rather than legacy tRPC endpoints. Verify with `python3 scripts/frontend-call-map.py --check --require-native`.
5. **Legacy Compatibility**: Keep any legacy Blinko route adapters isolated inside `crates/blinko-compat` with accompanying integration tests.

---

## Running Local Checks Before Opening a PR

### Rust & Contract Gates

```bash
python3 scripts/check-dependency-boundaries.py
python3 scripts/check-dockerfile-parity.py
python3 scripts/generate-ts-client.py --check
python3 scripts/test-generated-client.py
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
```

### Frontend Checks & Production Build

```bash
python3 scripts/frontend-call-map.py --check --require-native
npm run check:facade --prefix web
node scripts/test-front-capabilities.cjs
node scripts/test-plugin-host.cjs
node scripts/test-plugin-themes.cjs
npm run build --prefix web
```

### Docker Smoke Tests

- **SQLite container lifecycle**: `python3 scripts/test-docker-sqlite.py`
- **PostgreSQL Compose smoke** (isolated project, env inherited by internal `down`/`up`):

  ```bash
  (
    export COMPOSE_PROJECT_NAME=blinko-smoke
    export POSTGRES_PASSWORD=test-pass
    export BLINKO_STORAGE_MAX_BYTES=64
    trap 'docker compose down -v --remove-orphans' EXIT
    docker compose up -d --build
    bash scripts/docker-alpha-smoke.sh
  )
  ```

## Pull Request Guidelines

- Keep pull requests focused on a single vertical slice (backend + storage + contract + frontend + tests where applicable).
- Never commit secrets, `.env` files, or local database/storage artifacts.
- List the exact verification commands you executed in the PR description.
