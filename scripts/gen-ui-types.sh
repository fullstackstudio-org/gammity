#!/usr/bin/env bash
# Regenerates schema/gammity-api.schema.json from the API types in gammity-api and, from that,
# the TypeScript types in ui/src/lib/api-types.ts (scripts/schema-to-ts.mjs, no dependencies).
# Run it after changing crates/gammity-api/src/dto.rs and commit both outputs.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo run -q -p gammity-api --example api_schema > schema/gammity-api.schema.json
node scripts/schema-to-ts.mjs schema/gammity-api.schema.json ui/src/lib/api-types.ts
echo "geschreven: schema/gammity-api.schema.json, ui/src/lib/api-types.ts"
