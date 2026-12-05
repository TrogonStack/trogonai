# lifecycle_worker_cleanup
#
# Backs SecretStoreRevoke, SecretStoreDestroy, and the reconciliation jobs.
#
# revoke  -> GET {mount}/metadata/... then POST {mount}/delete/...  (soft, all versions)
# destroy -> POST {mount}/destroy/...                               (permanent, one version)
#
# No `read` on the data endpoint: cleanup decides from metadata and never needs
# plaintext. List capability on the metadata tree is what OpenBao -> DB orphan
# reconciliation walks; without it that job cannot enumerate managed paths.

path "secret/delete/trogonai/+/credentials/*" {
  capabilities = ["update"]
}

path "secret/destroy/trogonai/+/credentials/*" {
  capabilities = ["update"]
}

path "secret/metadata/trogonai/+/credentials/*" {
  capabilities = ["read", "list"]
}

path "secret/metadata/trogonai/" {
  capabilities = ["list"]
}

path "secret/metadata/trogonai/+/" {
  capabilities = ["list"]
}

path "secret/metadata/trogonai/+/credentials/" {
  capabilities = ["list"]
}

# Undelete is not granted. Reversing a revocation is a break-glass action, not
# something a cleanup worker should be able to do unattended.
path "secret/undelete/trogonai/+/credentials/*" {
  capabilities = ["deny"]
}

# OAuth token sets, including abandoned staged bundles (ADR#0095 Decision 6).
# Metadata read and list let reconciliation find those stages; delete and
# destroy remove them. There is no data read, and undelete stays denied.

path "secret/delete/trogonai/+/token-sets/*" {
  capabilities = ["update"]
}

path "secret/destroy/trogonai/+/token-sets/*" {
  capabilities = ["update"]
}

path "secret/metadata/trogonai/+/token-sets/*" {
  capabilities = ["read", "list"]
}

path "secret/metadata/trogonai/+/token-sets/" {
  capabilities = ["list"]
}

path "secret/undelete/trogonai/+/token-sets/*" {
  capabilities = ["deny"]
}
