# Reblinko

**Reblinko** is a high-performance, self-hosted Rust backend reimplementation of [Blinko](https://github.com/blinko-space/blinko), pairing a single-binary Axum/SQLx runtime (with embedded React web UI, background worker, and durable scheduler) with both **PostgreSQL** and **SQLite** support.

[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0--only-blue.svg)](LICENSE)

## Highlights

- **Single-Binary Runtime & Embedded UI**: Serves the web app, native `/api/v2/*` REST/SSE API, legacy Blinko compatibility routes, durable job worker, and scheduler in one process (`blinko-native`).
- **Dual Database Backends**:
  - **PostgreSQL 14+ (recommended for full features)**: Full feature set including `pgvector` semantic RAG, multi-instance concurrency, S3/R2 storage profiles, direct browser uploads, and ZIP exports.
  - **SQLite (single-container / single-binary)**: Zero-external-database personal deployment (`compose.sqlite.yaml`) with WAL mode, online SQLite backups, and logical snapshot migration to/from PostgreSQL (exports core accounts/notes/tags/comments/attachments metadata/plugins while excluding `portable_transfer_namespace`, `portable_note_sources`, and `config` by default—use full volume/online backups for exact instance recovery).
- **Security Hardened**:
  - One-time first-run administrator initialization (`/api/v2/setup/initialize`), permanently locked once an account exists.
  - RFC 6238 SHA-1 **Two-Factor Authentication (TOTP)** with atomic single-use challenges, monotonic time-step anti-replay, `authVersion` revocation binding, and peer/trusted-proxy IP rate limiting (`BLINKO_TRUSTED_PROXIES`).
  - OAuth 2.0 / OIDC login ([`docs/OAUTH.md`](docs/OAUTH.md)).
  - Sandboxed attachment delivery (`X-Content-Type-Options: nosniff`, `Content-Security-Policy: sandbox`, forced `Content-Disposition: attachment` for active MIME types) and strict Mermaid rendering.
- **AI, RAG & MCP**:
  - OpenAI-compatible streaming chat, writing actions, summarization, model routing, and interactive note-range insights.
  - Durable `pgvector` embeddings & owner-scoped RAG with source citations (PostgreSQL).
  - Authenticated MCP Server and allowlisted per-account remote MCP Client (`BLINKO_MCP_ALLOWED_ORIGINS`).
- **Plugin System v1 & Declarative Themes**:
  - Capability-scoped built-in plugin host (`Quick Note Templates`, `Word Count & Reading Time`) backed by per-account `/api/v2/plugins/*` storage.
  - Safe declarative JSON/CSS theme presets (`Default`, `Nord Frost`, `Warm Paper`, `Emerald Ink`) plus validated custom theme import—no arbitrary remote script execution ([`docs/PLUGIN_DEVELOPMENT.md`](docs/PLUGIN_DEVELOPMENT.md)).
- **Portable Data & Backups**:
  - Atomic note saves with revision history, tags, references, and public/internal sharing.
  - Markdown/JSON/ZIP note transfers ([`docs/PORTABLE_TRANSFERS.md`](docs/PORTABLE_TRANSFERS.md)), online backup operations, and cross-engine SQLite ↔ PostgreSQL snapshot tooling (`tools/migrate-blinko`).

---

## Quick Start

### Option 1: Docker Compose with PostgreSQL (Full Features)

1. Copy the example environment file and set a strong URL-safe `POSTGRES_PASSWORD`:

   ```bash
   cp .env.example .env
   ```

2. Build and start PostgreSQL + Reblinko:

   ```bash
   docker compose up -d --build
   ```

   > Once a release image is published to GHCR, set `BLINKO_IMAGE=ghcr.io/savepoint29/reblinko:latest` (or a pinned version tag such as `:0.1.0`) in `.env` and run `docker compose pull && docker compose up -d`.

3. Verify readiness and open `http://127.0.0.1:3000`:

   ```bash
   curl -fsS http://127.0.0.1:3000/readyz
   ```

4. Complete first-run setup in the browser (or once via `POST /api/v2/setup/initialize`).

> **First-run safety**: Compose binds to `127.0.0.1:3000` by default while the one-time setup endpoint is open. Only set `BLINKO_HOST=0.0.0.0` behind HTTPS / a reverse proxy after creating the administrator account.

### Option 2: Docker Compose with SQLite (Single Container)

For lightweight single-user / single-instance self-hosting without PostgreSQL:

```bash
docker compose -f compose.sqlite.yaml up -d --build
```

Data (database, WAL files, attachments, and backups) lives in a single named volume (`blinko_data` mounted at `/data/blinko`). See [`docs/deployment/SQLITE.md`](docs/deployment/SQLITE.md) for backup, WAL shutdown, and engine boundaries.

### Option 3: Native Single Binary

Prerequisites: Rust toolchain (see `rust-toolchain.toml`), Node.js 22+ / npm.

```bash
npm ci --prefix web
npm run build --prefix web
cargo build --locked --release -p blinko-native --features embedded-web

# Run with SQLite (bind loopback first while one-time setup is open)
BLINKO_BIND=127.0.0.1:3000 \
BLINKO_DATABASE_URL=sqlite:./blinko.sqlite \
BLINKO_STORAGE_ROOT=./data/files \
BLINKO_OPERATIONS_ROOT=./data/operations \
./target/release/blinko-native all
```

See [`docs/deployment/NATIVE.md`](docs/deployment/NATIVE.md) for native Linux/macOS/Windows setups.

---

## Architecture

Reblinko follows a strict ports-and-adapters workspace layout:

| Path | Role |
|---|---|
| `crates/blinko-core` | Pure domain models, validation, TOTP, and application services (no DB, HTTP, or compat dependencies) |
| `crates/blinko-contract` | Public `/api/v2/*` DTOs, OpenAPI 3.1 schema (`openapi.json`), and job/event contracts |
| `crates/blinko-infra` | PostgreSQL & SQLite repositories, migrations, local/S3 object storage, jobs, AI/RAG, webhooks, MCP, and snapshot engine |
| `crates/blinko-compat` | Isolated legacy Blinko API/auth/storage compatibility adapters |
| `runtimes/native` | Axum HTTP server, embedded web asset serving, worker, scheduler, and dependency composition |
| `tools/migrate-blinko` | Preflight, migration, and SQLite ↔ PostgreSQL snapshot CLI |
| `clients/typescript` | Generated typed TypeScript client from `openapi.json` |
| `web` | React + Vite frontend consuming the generated native TypeScript client |

---

## Configuration Reference

All common settings are documented in [`.env.example`](.env.example). Key variables:

| Variable | Default | Description |
|---|---|---|
| `BLINKO_DATABASE_URL` | *(required)* | `postgresql://...` or `sqlite:/path/to/blinko.sqlite` |
| `BLINKO_BIND` | `0.0.0.0:3000` | Listen address (`PORT` is respected on PaaS runtimes) |
| `BLINKO_MODE` | `all` | Runtime mode: `all`, `server`, `worker`, or `scheduler` |
| `BLINKO_STORAGE_ROOT` | `/data/blinko/files` | Local attachment directory |
| `BLINKO_OPERATIONS_ROOT` | `/data/blinko/operations` | Separate private directory for backup/export artifacts |
| `BLINKO_STORAGE_MAX_BYTES` | `104857600` (100 MiB) | Maximum upload size per attachment |
| `BLINKO_PUBLIC_URL` | *(empty)* | Trusted public origin (e.g. `https://notes.example.com`), required for OAuth/OIDC |
| `BLINKO_TRUSTED_PROXIES` | *(empty)* | Comma-separated trusted reverse-proxy IPs/CIDRs for `X-Forwarded-For` 2FA rate limiting |
| `BLINKO_MCP_ALLOWED_ORIGINS` | *(empty)* | Comma-separated allowlisted origins for remote MCP servers |
| `BLINKO_AI_ENABLED` | `false` | First-run AI bootstrap flag (superadmins can manage providers in the UI) |

---

## Documentation

- [Plugin & Theme Development](docs/PLUGIN_DEVELOPMENT.md) — Built-in capability-scoped plugins and custom declarative themes
- [SQLite Deployment](docs/deployment/SQLITE.md) — Single-container SQLite setup, WAL behavior, and snapshot migration
- [Native Deployment](docs/deployment/NATIVE.md) — Running the single binary directly on Linux/macOS/Windows
- [Operations & Backup/Restore](docs/OPERATIONS.md) — Backup, offline restore, upgrades, and reverse-proxy notes
- [OAuth / OIDC](docs/OAUTH.md) — Connecting external identity providers
- [Portable Transfers](docs/PORTABLE_TRANSFERS.md) — Markdown, JSON, and ZIP import/export formats
- [Security Policy](SECURITY.md) — Vulnerability reporting and security architecture
- [Contributing Guide](CONTRIBUTING.md) — Development workflow, architecture rules, and test commands

---

## Acknowledgements

Reblinko builds upon the frontend UX, data model concepts, and open-source spirit of [Blinko](https://github.com/blinko-space/blinko).

## License

Licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE) for details.
