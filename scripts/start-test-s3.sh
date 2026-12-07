#!/usr/bin/env bash
# Loopback-only MinIO, pinned official Go source; no production destinations.
set -euo pipefail
test_tools=${BLINKO_TEST_TOOLS_ROOT:-/tmp/blinko-p10-test-tools}
test_go=${GO_BIN:-go}
mkdir -p "$test_tools/bin" "$test_tools/data"
if ! curl -fsS http://127.0.0.1:9000/minio/health/ready >/dev/null 2>&1; then
  "$test_go" version
  if [[ ! -x "$test_tools/bin/minio" ]]; then
    GOPATH="$test_tools/go" GOMODCACHE="$test_tools/go/pkg/mod" GOCACHE="$test_tools/go/build" GOBIN="$test_tools/bin" GOFLAGS=-p=4 "$test_go" install github.com/minio/minio@RELEASE.2025-04-22T22-12-26Z
  fi
  MINIO_ROOT_USER=minioadmin MINIO_ROOT_PASSWORD=minioadmin nohup "$test_tools/bin/minio" server "$test_tools/data" --address 127.0.0.1:9000 --console-address 127.0.0.1:9001 </dev/null > "$test_tools/minio.log" 2>&1 &
  echo $! > "$test_tools/minio.pid"
  for attempt in {1..60}; do
    if curl -fsS http://127.0.0.1:9000/minio/health/ready >/dev/null 2>&1; then break; fi
    sleep 1
  done
  curl -fsS http://127.0.0.1:9000/minio/health/ready >/dev/null
fi
if [[ ! -x "$test_tools/python/bin/python" ]]; then python3 -m venv "$test_tools/python"; fi
if ! "$test_tools/python/bin/python" -c "import boto3" >/dev/null 2>&1; then
  "$test_tools/python/bin/python" -m pip install boto3==1.43.111 --disable-pip-version-check
fi
"$test_tools/python/bin/python" - <<'PY'
import os,boto3
for key in ('AWS_PROFILE','AWS_DEFAULT_PROFILE'):os.environ.pop(key,None)
s=boto3.client('s3',endpoint_url='http://127.0.0.1:9000',aws_access_key_id='minioadmin',aws_secret_access_key='minioadmin',region_name='us-east-1')
for bucket in ('blinko-p10-contract','blinko-p10-restore'):
    try:s.create_bucket(Bucket=bucket)
    except s.exceptions.BucketAlreadyOwnedByYou:pass
print('Isolated S3 test prerequisites available; no objects deleted')
PY
