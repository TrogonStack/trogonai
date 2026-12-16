# static_secret_write
#
# The custody writer creates a new static key with options.cas = 0 and
# confirms the active version from metadata. It cannot read or replace data.

path "secret/data/trogonai/+/static-secrets/*" {
  capabilities = ["create"]
}

path "secret/metadata/trogonai/+/static-secrets/*" {
  capabilities = ["read"]
}
