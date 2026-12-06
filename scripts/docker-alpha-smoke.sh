#!/usr/bin/env bash
set -euo pipefail

BASE_URL="${BLINKO_SMOKE_BASE_URL:-http://127.0.0.1:${BLINKO_PORT:-3000}}"
ADMIN_NAME="${BLINKO_SMOKE_ADMIN_NAME:-docker-alpha-admin}"
ADMIN_PASSWORD="${BLINKO_SMOKE_ADMIN_PASSWORD:-docker-alpha-password}"

wait_ready() {
  for _ in $(seq 1 90); do
    if curl -fsS "${BASE_URL}/readyz" >/dev/null 2>&1; then
      return 0
    fi
    sleep 2
  done
  echo "Blinko did not become ready" >&2
  docker compose ps >&2 || true
  docker compose logs --no-color >&2 || true
  return 1
}

json_field() {
  local field="$1"
  python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$field"
}

status_code() {
  curl -sS -o /tmp/blinko-smoke-response -w '%{http_code}' "$@"
}

wait_ready

echo "smoke: setup status"
status_json="$(curl --fail-with-body -sS "${BASE_URL}/api/v2/setup/status")"
needs_setup="$(printf '%s' "$status_json" | json_field needs_setup)"
test "$needs_setup" = "True"

setup_body="$(python3 - "${ADMIN_NAME}" "${ADMIN_PASSWORD}" <<'PY'
import json
import sys
print(json.dumps({"name": sys.argv[1], "password": sys.argv[2]}))
PY
)"
echo "smoke: initialize first admin"
setup_json="$(curl --fail-with-body -sS -X POST "${BASE_URL}/api/v2/setup/initialize" \
  -H 'content-type: application/json' \
  --data "${setup_body}")"
token="$(printf '%s' "$setup_json" | json_field token)"
test -n "$token"

echo "smoke: reject repeated setup"
repeat_status="$(status_code -X POST "${BASE_URL}/api/v2/setup/initialize" \
  -H 'content-type: application/json' \
  --data '{"name":"second-admin","password":"second-admin-password"}')"
test "$repeat_status" = "403"

echo "smoke: create note"
note_json="$(curl --fail-with-body -sS -X POST "${BASE_URL}/api/v2/notes"   -H "authorization: Bearer ${token}"   -H 'content-type: application/json'   --data '{"content":"docker alpha persistence","note_type":0}')"
note_id="$(printf '%s' "$note_json" | json_field id)"

echo "smoke: upload resource"
resource_json="$(printf 'docker alpha bytes' | curl --fail-with-body -sS -X POST   "${BASE_URL}/api/v2/resources?name=alpha.txt&type=text%2Fplain&note_id=${note_id}"   -H "authorization: Bearer ${token}"   -H 'content-type: application/octet-stream'   --data-binary @-)"
resource_id="$(printf '%s' "$resource_json" | json_field id)"
resource_path="$(printf '%s' "$resource_json" | json_field path)"

echo "smoke: read resource"
curl --fail-with-body -sS "${BASE_URL}/api/v2/resources/${resource_id}/content"   -H "authorization: Bearer ${token}" > /tmp/blinko-alpha-download
test "$(cat /tmp/blinko-alpha-download)" = "docker alpha bytes"

echo "smoke: reject oversized upload"
oversize_status="$(python3 - <<'PY' | curl -sS -o /tmp/blinko-oversize -w '%{http_code}' -X POST   "${BASE_URL}/api/v2/resources?name=oversize.bin&type=application%2Foctet-stream"   -H "authorization: Bearer ${token}"   -H 'content-type: application/octet-stream'   --data-binary @-
import os
limit = int(os.environ.get("BLINKO_STORAGE_MAX_BYTES", "104857600"))
print("x" * (limit + 1), end="")
PY
)"
test "$oversize_status" = "400"

echo "smoke: reject traversal path"
traversal_status="$(curl --path-as-is -sS -o /tmp/blinko-traversal -w '%{http_code}'   "${BASE_URL}/api/file/../blocked"   -H "authorization: Bearer ${token}")"
test "$traversal_status" = "400"

echo "smoke: recreate containers while preserving volumes"
docker compose down
docker compose up -d
wait_ready

echo "smoke: login after container recreation"
login_json="$(curl --fail-with-body -sS -X POST "${BASE_URL}/api/v2/auth/login" \
  -H 'content-type: application/json' \
  --data "${setup_body}")"
token="$(printf '%s' "$login_json" | json_field token)"

echo "smoke: verify database persistence"
curl --fail-with-body -sS "${BASE_URL}/api/v2/notes/${note_id}"   -H "authorization: Bearer ${token}" >/tmp/blinko-note-after-recreate
grep -q 'docker alpha persistence' /tmp/blinko-note-after-recreate

echo "smoke: verify file-volume persistence"
curl --fail-with-body -sS "${BASE_URL}/api/v2/resources/${resource_id}/content"   -H "authorization: Bearer ${token}" >/tmp/blinko-file-after-recreate
test "$(cat /tmp/blinko-file-after-recreate)" = "docker alpha bytes"

echo "smoke: logical resource delete"
delete_status="$(status_code -X DELETE "${BASE_URL}/api/v2/resources/${resource_id}"   -H "authorization: Bearer ${token}")"
test "$delete_status" = "204"

metadata_after_delete="$(status_code "${BASE_URL}/api/v2/resources/${resource_id}"   -H "authorization: Bearer ${token}")"
test "$metadata_after_delete" = "404"

legacy_after_delete="$(status_code "${BASE_URL}${resource_path}"   -H "authorization: Bearer ${token}")"
test "$legacy_after_delete" = "404"

echo "Docker Alpha smoke test passed"
