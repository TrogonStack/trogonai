# OpenBao Credential Policies

The credential platform roles, written against the path convention
`OpenBaoSecretStore` actually uses.

The local compose stack runs OpenBao in `-dev` mode with a root token. The
secrets service's release path is the one consumer bound to an identity so far:
it logs in with an AppRole and reads through per-request child tokens, as
described under [Secrets Service Release Reads](#secrets-service-release-reads).
The other roles still wait on the auth-method decision for their identity half.
The OAuth token-set role is written for the same secrets-service identity, but
its auth-role binding is also still a deployment dependency.

## Path Convention

`OpenBaoSecretStore::credential_path` builds:

```text
trogonai/{owner_id}/credentials/{credential_id}
```

Both variables are percent-encoded by `encode_path_segment` before the URL is
built, but **OpenBao decodes them again before routing, storage, and policy
matching**. That was verified, not assumed: writing to
`.../credentials/a%3Ab%2Fc` stores a key that lists as `a:b/` containing `c`.
The encoding is therefore transport-level only and buys no path containment.

Two consequences drive the rules below:

1. **The credential position is one segment.** The credential id is a
   canonical UUID, which never contains a `/`. The policies glob that position
   with a trailing `*`, which is sufficient because only one segment is used.
2. **The owner position is also exactly one segment**, so `+` is correct
   there and owner subtrees cannot be crossed. That holds because
   `CredentialOwnerId` admits only alphanumerics, `-`, `_`, `.`, and `:`, and
   `SourceIntegrationId` rejects path separators. Containment comes from those
   validators, not from the encoding. Phase 5's "external callers must never
   provide arbitrary OpenBao paths" rests on the same validators.

Dot segments do not traverse: an owner position of `..` is answered with a 301
by the router rather than resolving upward.

The mount is configurable (`OpenBaoMount`, default `secret`). These files
hardcode `secret/`; change the prefix if the deployment mounts elsewhere.

## Static Secret Paths

A static secret has its own collection, even if an ingress credential uses
the same owner and credential id.

```text
trogonai/{owner_id}/static-secrets/{credential_id}
```

Bind a dedicated custody writer AppRole to `static_secret_write` with the
default policy disabled. The writer creates the key with `options.cas = 0`
and checks the active version through metadata. It cannot read the value,
overwrite the key, change metadata, or delete versions. A denied retry or
a lost write acknowledgement cannot establish which material was stored.

For a release, the `secrets_service_release_read` child checks the active
version in metadata, then reads the latest data without a version selector.
The version accompanying the data must match the requested version too.
A replacement between those reads invalidates the release. The gateway
reader and ingress writer have no permissions on this collection.

## Token-Set Paths

[ADR#0095](../../../docs/adr/0095-connection-credential-custody-and-refresh.md)
Decision 6 puts OAuth token sets on a sibling subtree of credentials:

```text
trogonai/{owner_id}/token-sets/{secret_ref}
trogonai/{owner_id}/token-sets/staged/{attempt_id}
```

The trailing `*` spans path separators, so the live glob also covers the staged
path two levels below. `+` keeps the owner to one segment.
The live key is provisioned with `max_versions = 2` and `cas_required = true`,
then first written with `options.cas = 0`. The staged key is provisioned with
`max_versions = 1` and first written with `options.cas = 0`. `token_set_runtime`
is the only runtime role with token-set values; `control_plane_write` and
`gateway_read` have no token-set grant at all.

## Endpoints Per Store Trait

The role split follows the segregated store traits, which is why extraction to
the secrets service does not reshuffle these policies.

| Trait                  | OpenBao calls                                        | Role                       |
| ---------------------- | ---------------------------------------------------- | -------------------------- |
| `StaticSecretStore`    | `POST data` with `options.cas = 0`, `GET metadata`    | `static_secret_write`      |
| `StaticSecretRead`     | `GET metadata`, `GET data`                            | `secrets_service_release_read` |
| `SecretStorePut`       | `POST data`, `POST metadata`                          | `control_plane_write`      |
| `SecretStoreRotate`    | `GET metadata`, `POST data`, `POST metadata`          | `control_plane_write`      |
| `SecretStoreGet`       | `GET metadata`, `GET data?version=N`                  | `gateway_read`             |
| `SecretStoreMetadata`  | `GET metadata`                                        | all reading roles          |
| `SecretStoreRevoke`    | `GET metadata`, `POST delete`                         | `lifecycle_worker_cleanup` |
| `SecretStoreDestroy`   | `POST destroy`                                        | `lifecycle_worker_cleanup` |
| token-set CAS writes   | `GET/POST metadata`, `POST data` with `options.cas`, `POST destroy` | `token_set_runtime` |

`get` and `rotate` both read metadata before touching data, so a read grant on
`metadata/` is load-bearing for those roles rather than a convenience.

## Token-Set Roles

Every row applies to both live and staged token-set paths.

| Role                       | Token-set access                                                  |
| -------------------------- | ----------------------------------------------------------------- |
| `token_set_runtime`        | data create, read, update; metadata create, read, update; destroy; undelete denied |
| `control_plane_write`      | none                                                              |
| `gateway_read`             | none                                                              |
| `lifecycle_worker_cleanup` | metadata read and list, delete, destroy; data read and undelete denied |
| `audit_read`               | metadata read and list; data and subkeys denied                   |
| `break_glass_admin`        | full control, including undelete                                  |

The runtime role may write the metadata that enforces CAS, but a policy cannot
provision that metadata. A live key is CAS-only only after its metadata carries
`cas_required = true`; without that, the grant permits an unconditional write.
The runtime must also set `max_versions = 2` so the current version and its
predecessor survive a refresh. A staged key sets `max_versions = 1` and relies
on `options.cas = 0` being create-only.

## Acceptance Criteria Status

Against the authorization matrix in CREDENTIAL_PLATFORM_SPEC.md:

Each claim below is asserted by `verify.sh`, not argued from the file contents.

- **Control plane can write credential material.** Covered, and it cannot read
  values back.
- **Cleanup worker can revoke or destroy only scoped paths.** Covered; the
  wildcards cannot escape `trogonai/+/credentials/`, and undelete is denied so
  reversing a revocation stays a break-glass action.
- **Audit roles cannot read raw secret values.** Covered, and denied explicitly
  rather than merely ungranted, for credentials and token sets.
- **OpenBao paths are deterministic and reconcilable.** Covered by the
  convention above plus list capability for the orphan-scan direction.
- **Token-set writes are compare-and-set and bounded.** Covered: `verify.sh`
  asserts `cas_required`, two retained live versions, stale-CAS refusal, and
  unconditional-write refusal.
- **Token-set values are isolated from ordinary control-plane and gateway
  roles.** Covered for live and staged paths. Cleanup and audit reach metadata
  without data read, and the runtime role cannot reach the credential subtree.
- **Gateway can read only active refs it is authorized to resolve.** *Partly.*
  A path policy scopes *which* credentials a role can reach; it cannot express
  *active*, because activeness lives in the aggregate, not the path. Fail-closed
  on revoked and destroyed versions comes from `SecretStoreGet::get` checking
  metadata status before reading data. The "authorized to resolve" half needs
  either per-owner identity templating (commented in `gateway-read.hcl`) or the
  secrets-service resolve authorization from [ADR#0023](../../../docs/adr/0023-secret-management-and-key-custody-direction.md), and neither exists yet.

## Secrets Service Release Reads

`OpenBaoReleaseReader` never reads a credential with its login token. The login
token carries `secrets_service_login`, which grants no credential path at all:
only minting through the `secrets_service_release` token role, `renew-self`, and
`lookup-self`. Each release read mints its own child through that role, carrying
`secrets_service_release_read` alone, good for the metadata read and the data
read it makes, and stamped with the release's correlation id in its metadata.
The child is not an orphan, so revoking the login token severs every child it
minted.

The setup the reader expects, with `bao` pointed at the server:

```sh
bao auth enable approle

bao write auth/token/roles/secrets_service_release \
  allowed_policies=secrets_service_release_read \
  orphan=false renewable=false token_no_default_policy=true \
  token_explicit_max_ttl=30s

bao write auth/approle/role/secrets-service \
  token_policies=secrets_service_login token_no_default_policy=true \
  token_ttl=60s token_max_ttl=120s

bao write sys/config/auditing/request-headers/x-trogon-correlation-id hmac=false
```

The last line makes OpenBao write the `x-trogon-correlation-id` header each
release call sends into its audit log in plaintext. The child token's metadata
carries the same id under `auth.metadata.correlation_id` whether or not the
header is registered. Audit devices themselves are declared in the server
configuration; OpenBao 2.5 no longer enables them through the API.

The secret id reaches the service as a file, so no standing OpenBao credential
lives in a config file, per
[ADR#0023](../../../docs/adr/0023-secret-management-and-key-custody-direction.md).
The service checks the file at startup and reads it again at every login, so
the platform can rotate the secret id in place: issue a new one, write it to
the file, then destroy the old one. A login that finds the file missing or
blank fails naming only the path, and the service retries it.

The `OpenBaoReleaseReader` container tests in `trogon-secret-store` load both
`secrets-service-*.hcl` files as written here and assert that the login token
reads nothing, that the child has a two-use limit, and that the audit entry
for a read carries the correlation id. The child policy allows reads under
`trogonai/+/credentials/` and `trogonai/+/static-secrets/`.

## Deployment Dependencies

These files are policies, not a deployment. The deployed Linear acceptance path
still needs:

- An auth role bound to the secrets-service identity with `token_set_runtime`,
  separate from the login/release-read roles and from any ProviderApp
  registration role. Policy upload and auth-role registration are operator
  actions; `verify.sh` uses the dev root token for them and registers no auth
  role.
- Runtime metadata provisioning for every live key (`cas_required = true`,
  `max_versions = 2`) before its first `options.cas = 0` write, and for every
  staged key (`max_versions = 1`). The policy permits that metadata write but
  does not perform it.
- A separately reviewed path and role for ProviderApp registration material
  (`client_secret` and `registration_access_token`). `token_set_runtime` does
  not cover that material, and no such path is asserted here.

## Applying

```sh
for policy in *.hcl; do
  name="${policy%.hcl}"
  bao policy write "${name//-/_}" "$policy"
done
```

Filenames are hyphenated; the policy names themselves are underscored. The
substitution above is what reconciles the two.

## Verifying

```sh
./verify.sh
```

Starts a uniquely named throwaway dev OpenBao on an ephemeral loopback port,
applies every policy here, mints one token per role, and asserts the allow/deny
outcomes against the real percent-encoded paths, including escape checks
(other subtree, `sys/`, and outside `credentials/` for both the control plane
and the cleanup worker). It checks that the static writer can create a key
and confirm its version, that the release policy can read it, and that
ingress roles cannot reach it. It provisions the live and staged CAS metadata, checks
stale and unconditional writes, confirms the two-version retention, and covers
live/staged read and cleanup isolation plus the policy-upload and auth-role
boundaries. The container is removed on exit and token values are never printed.
Needs Docker and `jq`. Run it after editing any `.hcl` in this directory: the
first draft of these policies parsed and uploaded cleanly while denying every
single legitimate request, and only an end-to-end request caught it.
