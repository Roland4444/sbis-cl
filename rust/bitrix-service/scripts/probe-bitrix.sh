#!/usr/bin/env bash
# Read-only probe; never creates categories, records or workflows.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
set -a
source .env
set +a
: "${BITRIX_WEBHOOK:?Set BITRIX_WEBHOOK in .env}"
base=${BITRIX_WEBHOOK%/}
if [[ ! "$base" =~ ^https://[A-Za-z0-9.-]+(:[0-9]+)?/rest/[0-9]+/[A-Za-z0-9_-]+$ ]]; then
  echo 'Invalid webhook URL format' >&2; exit 1
fi
mkdir -p probe
call() {
  local method=$1 payload=$2 output=$3
  # URL is not passed as an argv parameter; never enable shell tracing.
  printf 'url = "%s/%s.json"\n' "$base" "$method" | curl --config - -fsS --connect-timeout 15 --max-time 60 -H 'Content-Type: application/json' --data "$payload" > "$output"
  jq -e 'if has("error") then error(.error) else has("result") end' "$output" >/dev/null
}
call crm.category.list '{"entityTypeId":1134}' probe/categories-1134.json
call crm.item.fields '{"entityTypeId":1134}' probe/fields-1134.json
jq '.result.categories[] | {id,name}' probe/categories-1134.json
if [[ ${1:-72} =~ ^[0-9]+$ ]]; then
  call crm.status.list "{\"filter\":{\"ENTITY_ID\":\"DYNAMIC_1134_STAGE_${1:-72}\"}}" probe/stages-1134-test.json
  jq '.result[] | {STATUS_ID,NAME}' probe/stages-1134-test.json
fi
printf '\nSaved read-only probe files in probe/\n'
