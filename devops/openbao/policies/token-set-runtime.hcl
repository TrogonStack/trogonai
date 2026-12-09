# token_set_runtime
#
# Backs the secrets service's live OAuth token-set writes and the staged
# bundles of ADR#0095 Decisions 6 and 12. Bound to the secrets-service
# identity, on the sibling subtree of the credential records.
#
# Live:   trogonai/{owner_id}/token-sets/{secret_ref}
# Staged: trogonai/{owner_id}/token-sets/staged/{attempt_id}
#
# The trailing `*` covers both shapes. `control_plane_write` and
# `gateway_read` grant nothing here, so this is the only runtime role that can
# write or read token-set values. The runtime writes with compare-and-set and
# destroys superseded versions; reversing a deletion stays a break-glass
# action.

path "secret/data/trogonai/+/token-sets/*" {
  capabilities = ["create", "update", "read"]
}

path "secret/metadata/trogonai/+/token-sets/*" {
  capabilities = ["create", "read", "update"]
}

path "secret/destroy/trogonai/+/token-sets/*" {
  capabilities = ["update"]
}

path "secret/undelete/trogonai/+/token-sets/*" {
  capabilities = ["deny"]
}
