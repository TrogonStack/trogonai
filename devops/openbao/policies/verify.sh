#!/usr/bin/env bash
#
# Applies every policy in this directory to a throwaway dev OpenBao and asserts
# what each role can and cannot do, using the exact paths OpenBaoSecretStore
# builds. Run it after editing any .hcl here.
#
#   ./verify.sh
#
set -euo pipefail

IMAGE=openbao/openbao:2.5.5
TOKEN=dev-only-token
CONTAINER="bao-policy-verify-$$-${RANDOM}"
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

cleanup() { docker rm -f "$CONTAINER" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker run -d --rm --name "$CONTAINER" -p 127.0.0.1::8200 "$IMAGE" \
  server -dev "-dev-root-token-id=${TOKEN}" -dev-listen-address=0.0.0.0:8200 >/dev/null

ready=0
for _ in $(seq 1 60); do
  if docker exec "$CONTAINER" bao status -address=http://127.0.0.1:8200 >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 0.5
done
if [[ "$ready" -ne 1 ]]; then
  echo "OpenBao did not become ready" >&2
  exit 1
fi

PORT="$(docker port "$CONTAINER" 8200 | awk -F: 'NR == 1 {print $NF}')"
ADDR="http://127.0.0.1:${PORT}"

for f in "$DIR"/*.hcl; do
  name="$(basename "$f" .hcl)"
  docker cp "$f" "$CONTAINER:/tmp/policy.hcl" >/dev/null
  docker exec -e BAO_ADDR=http://127.0.0.1:8200 -e BAO_TOKEN="$TOKEN" "$CONTAINER" \
    bao policy write "${name//-/_}" /tmp/policy.hcl >/dev/null
done

mktok() {
  docker exec -e BAO_ADDR=http://127.0.0.1:8200 -e BAO_TOKEN="$TOKEN" "$CONTAINER" \
    bao token create -policy="$1" -field=token -ttl=30m
}
CPW=$(mktok control_plane_write)
GWR=$(mktok gateway_read)
AUD=$(mktok audit_read)
LWC=$(mktok lifecycle_worker_cleanup)
BGA=$(mktok break_glass_admin)
TSR=$(mktok token_set_runtime)
SSW=$(mktok static_secret_write)
SSR=$(mktok secrets_service_release_read)
SSL=$(mktok secrets_service_login)

# A credential id is a canonical UUID, which encode_path_segment leaves as is.
CRED='6f9619ff-8b86-4011-b42d-00c04fc964ff'
BASE="${ADDR}/v1/secret"
P="trogonai/tenant-2/credentials/${CRED}"
fails=0

chk() {
  local label="$1" want="$2"
  shift 2
  local got
  got=$(curl -s -o /dev/null -w '%{http_code}' "$@")
  if [[ "$got" == "$want" ]]; then
    printf '%-30s want %-3s  PASS\n' "$label" "$want"
  else
    printf '%-30s want %-3s  FAIL (got %s)\n' "$label" "$want" "$got"
    fails=$((fails + 1))
  fi
}

chk_eq() {
  local label="$1" want="$2" got="$3"
  if [[ "$got" == "$want" ]]; then
    printf '%-30s want %-8s PASS\n' "$label" "$want"
  else
    printf '%-30s want %-8s FAIL (got %s)\n' "$label" "$want" "$got"
    fails=$((fails + 1))
  fi
}

echo "--- credential roles ---"
chk "cpw POST data" 200 -X POST -H "X-Vault-Token: $CPW" -d '{"data":{"value":"s3cr3t"}}' "$BASE/data/$P"
chk "cpw POST metadata" 204 -X POST -H "X-Vault-Token: $CPW" -d '{"custom_metadata":{"owner_id":"tenant-2"}}' "$BASE/metadata/$P"
chk "cpw GET data" 403 -H "X-Vault-Token: $CPW" "$BASE/data/$P"
chk "gwr GET metadata" 200 -H "X-Vault-Token: $GWR" "$BASE/metadata/$P"
chk "gwr GET data v1" 200 -H "X-Vault-Token: $GWR" "$BASE/data/$P?version=1"
chk "gwr POST data" 403 -X POST -H "X-Vault-Token: $GWR" -d '{"data":{"value":"x"}}' "$BASE/data/$P"
chk "gwr LIST metadata" 403 -X LIST -H "X-Vault-Token: $GWR" "$BASE/metadata/trogonai/tenant-2/credentials"
chk "aud GET metadata" 200 -H "X-Vault-Token: $AUD" "$BASE/metadata/$P"
chk "aud GET data" 403 -H "X-Vault-Token: $AUD" "$BASE/data/$P"
chk "aud LIST creds" 200 -X LIST -H "X-Vault-Token: $AUD" "$BASE/metadata/trogonai/tenant-2/credentials"
chk "lwc GET data" 403 -H "X-Vault-Token: $LWC" "$BASE/data/$P"
chk "lwc GET metadata" 200 -H "X-Vault-Token: $LWC" "$BASE/metadata/$P"
chk "lwc LIST creds" 200 -X LIST -H "X-Vault-Token: $LWC" "$BASE/metadata/trogonai/tenant-2/credentials"
chk "lwc POST delete" 204 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "$BASE/delete/$P"
chk "lwc POST undelete" 403 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "$BASE/undelete/$P"
chk "bga POST undelete" 204 -X POST -H "X-Vault-Token: $BGA" -d '{"versions":[1]}' "$BASE/undelete/$P"
chk "lwc POST destroy" 204 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "$BASE/destroy/$P"

echo "--- static secret custody ---"
STATIC="trogonai/tenant-2/static-secrets/${CRED}"
CREATE_STATIC='{"data":{"value":"fixture"},"options":{"cas":0}}'
chk "ssw create static" 200 -X POST -H "X-Vault-Token: $SSW" -d "$CREATE_STATIC" "$BASE/data/$STATIC"
chk "ssw confirm static version" 200 -H "X-Vault-Token: $SSW" "$BASE/metadata/$STATIC"
chk "ssw replace static" 403 -X POST -H "X-Vault-Token: $SSW" -d '{"data":{"value":"fixture"}}' "$BASE/data/$STATIC"
chk "ssw change metadata" 403 -X POST -H "X-Vault-Token: $SSW" -d '{"max_versions":1}' "$BASE/metadata/$STATIC"
chk "ssw read static" 403 -H "X-Vault-Token: $SSW" "$BASE/data/$STATIC"
chk "ssw delete static" 403 -X DELETE -H "X-Vault-Token: $SSW" "$BASE/data/$STATIC"
chk "ssw destroy static" 403 -X POST -H "X-Vault-Token: $SSW" -d '{"versions":[1]}' "$BASE/destroy/$STATIC"
chk "ssw create credential" 403 -X POST -H "X-Vault-Token: $SSW" -d "$CREATE_STATIC" "$BASE/data/$P-new"
chk "ssw read credential metadata" 403 -H "X-Vault-Token: $SSW" "$BASE/metadata/$P"
chk "ssw create token set" 403 -X POST -H "X-Vault-Token: $SSW" -d "$CREATE_STATIC" "$BASE/data/trogonai/tenant-2/token-sets/$CRED"
chk "ssr read static metadata" 200 -H "X-Vault-Token: $SSR" "$BASE/metadata/$STATIC"
chk "ssr read static data" 200 -H "X-Vault-Token: $SSR" "$BASE/data/$STATIC"
chk "ssr create static" 403 -X POST -H "X-Vault-Token: $SSR" -d "$CREATE_STATIC" "$BASE/data/$STATIC-new"
chk "ssr replace static" 403 -X POST -H "X-Vault-Token: $SSR" -d '{"data":{"value":"fixture"}}' "$BASE/data/$STATIC"
chk "ssr write metadata" 403 -X POST -H "X-Vault-Token: $SSR" -d '{"max_versions":1}' "$BASE/metadata/$STATIC"
chk "ssl read static metadata" 403 -H "X-Vault-Token: $SSL" "$BASE/metadata/$STATIC"
chk "ssl read static data" 403 -H "X-Vault-Token: $SSL" "$BASE/data/$STATIC"
chk "gwr read static data" 403 -H "X-Vault-Token: $GWR" "$BASE/data/$STATIC"
chk "gwr read static metadata" 403 -H "X-Vault-Token: $GWR" "$BASE/metadata/$STATIC"
chk "cpw create static" 403 -X POST -H "X-Vault-Token: $CPW" -d "$CREATE_STATIC" "$BASE/data/$STATIC-new"
chk "cpw read static metadata" 403 -H "X-Vault-Token: $CPW" "$BASE/metadata/$STATIC"
chk "tsr read static data" 403 -H "X-Vault-Token: $TSR" "$BASE/data/$STATIC"

echo "--- token-set CAS metadata and conflict ---"
TS_ID='0c4f7a2e-6b1d-4c3a-8f5e-2d9a7b1c4e60'
TS_BASE="trogonai/tenant-2/token-sets"
T="${TS_BASE}/${TS_ID}"
chk "tsr POST metadata" 204 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"max_versions":2,"cas_required":true,"custom_metadata":{"owner_id":"tenant-2"}}' \
  "$BASE/metadata/$T"
meta=$(curl -s -H "X-Vault-Token: $TSR" "$BASE/metadata/$T")
chk_eq "tsr metadata cas_required" "true" "$(jq -r '.data.cas_required' <<<"$meta")"
chk_eq "tsr metadata max_versions" "2" "$(jq -r '.data.max_versions' <<<"$meta")"
chk "tsr POST v1 cas0" 200 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"v1"},"options":{"cas":0}}' "$BASE/data/$T"
chk "tsr POST v2 cas1" 200 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"v2"},"options":{"cas":1}}' "$BASE/data/$T"
chk "tsr GET v1 before trim" 200 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=1"
chk "tsr GET v2 before trim" 200 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=2"
chk "tsr stale CAS" 400 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"stale"},"options":{"cas":1}}' "$BASE/data/$T"
chk "tsr unconditional CAS" 400 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"unconditional"}}' "$BASE/data/$T"
chk "tsr POST v3 cas2" 200 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"v3"},"options":{"cas":2}}' "$BASE/data/$T"
meta=$(curl -s -H "X-Vault-Token: $TSR" "$BASE/metadata/$T")
chk_eq "tsr current version" "3" "$(jq -r '.data.current_version' <<<"$meta")"
chk_eq "tsr retained live versions" "2,3" "$(jq -r '.data.versions | keys | sort | join(",")' <<<"$meta")"
chk "tsr GET trimmed v1" 404 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=1"
chk "tsr GET retained v2" 200 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=2"
chk "tsr GET retained v3" 200 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=3"
chk "tsr destroy v2" 204 -X POST -H "X-Vault-Token: $TSR" -d '{"versions":[2]}' "$BASE/destroy/$T"
chk "tsr GET destroyed v2" 404 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=2"

echo "--- token-set read and cleanup isolation ---"
chk "cpw POST token-set data" 403 -X POST -H "X-Vault-Token: $CPW" \
  -d '{"data":{"value":"x"},"options":{"cas":0}}' "$BASE/data/$T"
chk "cpw POST token-set meta" 403 -X POST -H "X-Vault-Token: $CPW" \
  -d '{"custom_metadata":{"owner_id":"tenant-2"}}' "$BASE/metadata/$T"
chk "gwr GET token-set data" 403 -H "X-Vault-Token: $GWR" "$BASE/data/$T"
chk "gwr GET token-set meta" 403 -H "X-Vault-Token: $GWR" "$BASE/metadata/$T"
chk "gwr LIST token-set meta" 403 -X LIST -H "X-Vault-Token: $GWR" "$BASE/metadata/$TS_BASE"
chk "tsr GET credential data" 403 -H "X-Vault-Token: $TSR" "$BASE/data/$P"
chk "tsr GET credential meta" 403 -H "X-Vault-Token: $TSR" "$BASE/metadata/$P"
chk "tsr POST credential data" 403 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"x"}}' "$BASE/data/$P"
chk "aud GET token-set meta" 200 -H "X-Vault-Token: $AUD" "$BASE/metadata/$T"
chk "aud GET token-set data" 403 -H "X-Vault-Token: $AUD" "$BASE/data/$T"
chk "aud LIST token-set meta" 200 -X LIST -H "X-Vault-Token: $AUD" "$BASE/metadata/$TS_BASE"
chk "lwc GET token-set meta" 200 -H "X-Vault-Token: $LWC" "$BASE/metadata/$T"
chk "lwc GET token-set data" 403 -H "X-Vault-Token: $LWC" "$BASE/data/$T"
chk "lwc LIST token-set meta" 200 -X LIST -H "X-Vault-Token: $LWC" "$BASE/metadata/$TS_BASE"
chk "lwc POST token-set delete" 204 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[3]}' "$BASE/delete/$T"
chk "tsr GET deleted token-set" 404 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=3"
chk "tsr POST undelete" 403 -X POST -H "X-Vault-Token: $TSR" -d '{"versions":[3]}' "$BASE/undelete/$T"
chk "lwc POST token-set undelete" 403 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[3]}' "$BASE/undelete/$T"
chk "bga POST token-set undelete" 204 -X POST -H "X-Vault-Token: $BGA" -d '{"versions":[3]}' "$BASE/undelete/$T"
chk "tsr GET undeleted token-set" 200 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=3"
chk "lwc POST token-set destroy" 204 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[3]}' "$BASE/destroy/$T"
chk "tsr GET cleanup destroyed" 404 -H "X-Vault-Token: $TSR" "$BASE/data/$T?version=3"

echo "--- staged token-set path ---"
ATTEMPT='7d8a2f51-3c64-4b9e-a1d7-8e2c5f0b9a13'
S="${TS_BASE}/staged/${ATTEMPT}"
chk "tsr POST stage metadata" 204 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"max_versions":1}' "$BASE/metadata/$S"
meta=$(curl -s -H "X-Vault-Token: $TSR" "$BASE/metadata/$S")
chk_eq "tsr stage max_versions" "1" "$(jq -r '.data.max_versions' <<<"$meta")"
chk "tsr POST stage cas0" 200 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"staged"},"options":{"cas":0}}' "$BASE/data/$S"
chk "tsr POST stage again cas0" 400 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"data":{"value":"overwrite"},"options":{"cas":0}}' "$BASE/data/$S"
chk "tsr GET stage" 200 -H "X-Vault-Token: $TSR" "$BASE/data/$S"
chk "cpw POST stage data" 403 -X POST -H "X-Vault-Token: $CPW" \
  -d '{"data":{"value":"x"},"options":{"cas":0}}' "$BASE/data/$S"
chk "gwr GET stage data" 403 -H "X-Vault-Token: $GWR" "$BASE/data/$S"
chk "aud GET stage metadata" 200 -H "X-Vault-Token: $AUD" "$BASE/metadata/$S"
chk "aud GET stage data" 403 -H "X-Vault-Token: $AUD" "$BASE/data/$S"
chk "lwc GET stage metadata" 200 -H "X-Vault-Token: $LWC" "$BASE/metadata/$S"
chk "lwc GET stage data" 403 -H "X-Vault-Token: $LWC" "$BASE/data/$S"
chk "lwc POST stage delete" 204 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "$BASE/delete/$S"
chk "lwc POST stage undelete" 403 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "$BASE/undelete/$S"
chk "bga POST stage undelete" 204 -X POST -H "X-Vault-Token: $BGA" -d '{"versions":[1]}' "$BASE/undelete/$S"
chk "lwc POST stage destroy" 204 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "$BASE/destroy/$S"

echo "--- break-glass token-set control ---"
B="${TS_BASE}/break-glass-recovery"
chk "bga POST token-set metadata" 204 -X POST -H "X-Vault-Token: $BGA" \
  -d '{"max_versions":2}' "$BASE/metadata/$B"
chk "bga POST token-set data" 200 -X POST -H "X-Vault-Token: $BGA" \
  -d '{"data":{"value":"recovery"}}' "$BASE/data/$B"
chk "bga GET token-set data" 200 -H "X-Vault-Token: $BGA" "$BASE/data/$B"
chk "bga POST token-set delete" 204 -X POST -H "X-Vault-Token: $BGA" -d '{"versions":[1]}' "$BASE/delete/$B"
chk "bga POST token-set undelete" 204 -X POST -H "X-Vault-Token: $BGA" -d '{"versions":[1]}' "$BASE/undelete/$B"
chk "bga POST token-set destroy" 204 -X POST -H "X-Vault-Token: $BGA" -d '{"versions":[1]}' "$BASE/destroy/$B"

echo "--- escape checks ---"
chk "gwr other subtree" 403 -H "X-Vault-Token: $GWR" "${ADDR}/v1/secret/data/elsewhere/x"
chk "bga sys/policies" 403 -H "X-Vault-Token: $BGA" "${ADDR}/v1/sys/policies/acl/gateway_read"
chk "cpw outside creds" 403 -X POST -H "X-Vault-Token: $CPW" -d '{"data":{"value":"x"}}' "${ADDR}/v1/secret/data/trogonai/tenant-2/other/x"
chk "lwc outside creds" 403 -X POST -H "X-Vault-Token: $LWC" -d '{"versions":[1]}' "${ADDR}/v1/secret/delete/trogonai/tenant-2/other/x"

echo "--- upload and auth-role boundaries ---"
chk "tsr policy upload" 403 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"policy":"path \"secret/data/trogonai/+/token-sets/*\" { capabilities = [\"read\"] }"}' \
  "${ADDR}/v1/sys/policies/acl/token_set_runtime"
chk "tsr token role registration" 403 -X POST -H "X-Vault-Token: $TSR" \
  -d '{"allowed_policies":"token_set_runtime"}' "${ADDR}/v1/auth/token/roles/token_set_runtime"

echo
if [[ "$fails" -eq 0 ]]; then
  echo "all checks passed"
else
  echo "${fails} check(s) failed"
  exit 1
fi
