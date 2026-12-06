#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
npm ci --prefix web --no-audit --no-fund
npm run build --prefix web
cargo build --locked --release -p blinko-native --features embedded-web
