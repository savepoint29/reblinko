#!/usr/bin/env bash
# Compile the shared parsers once; retain no generated source in the checkout.
set -euo pipefail
cd "$(dirname "$0")/.."
parser_output=$(mktemp -d /tmp/blinko-ai-streams-XXXXXX)
trap 'rm -rf "$parser_output"' EXIT
web/node_modules/.bin/tsc --target ES2022 --module commonjs --lib ES2022,DOM --skipLibCheck --outDir "$parser_output" web/src/agent-stream.ts web/src/conversation-stream.ts web/src/ai-stream.ts
node scripts/test-agent-stream.cjs "$parser_output"
node scripts/test-conversation-stream.cjs "$parser_output"
node scripts/test-ai-stream.cjs "$parser_output/clients/typescript/src"
