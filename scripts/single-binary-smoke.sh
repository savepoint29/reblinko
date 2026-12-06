#!/usr/bin/env bash
set -euo pipefail

BASE_URL="${BLINKO_SINGLE_BINARY_URL:-http://127.0.0.1:3000}"

echo "[single-binary] checking readiness"
curl -fsS "${BASE_URL}/readyz" | grep -q '"status"'

echo "[single-binary] checking embedded root"
curl -fsS "${BASE_URL}/" | grep -q 'Blinko Rust'

echo "[single-binary] checking SPA fallback"
curl -fsS "${BASE_URL}/share/p5.6c-smoke" | grep -q 'Blinko Rust'

echo "[single-binary] checking API paths do not fall through to SPA"
status="$(curl -sS -o /tmp/blinko-single-binary-api-miss -w '%{http_code}' "${BASE_URL}/api/p5.6c-does-not-exist")"
if [[ "${status}" != "404" ]]; then
  echo "expected /api miss to return 404, got ${status}" >&2
  cat /tmp/blinko-single-binary-api-miss >&2 || true
  exit 1
fi

echo "[single-binary] PASS"
