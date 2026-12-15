---
number: "0109"
slug: workload-held-connection-grants
status: draft
date: 2026-12-10
---

# ADR#0109: A Connection Grant Can Be Held by an Attested Workload for a Declared Purpose, Not Only by a Session Attempt

## Context

[ADR#0096](./0096-connection-use-by-agents.md) binds every use of a connection to a Session execution attempt. The
grant names the Session, the attempt, the AgentRevision and the plan digest;
the supervisor holds the confirmation key; attempt end revokes the grant. That
is the right anchor for agent code, whose authority comes from an admitted
plan.

The Files domain of [ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md) is not an agent and has no Session. It is a
platform workload that must fetch provider files through the relay, under the
tenant's authority, without seeing the credential. The current contracts and
code cannot express that:

- `ConnectionGrantTerms` (`trogonai.connections.grants.v1alpha1`) carries
  `session_id`, `execution_attempt_id`, `agent_revision_ref` and `plan_digest`
  as required top-level fields. There is no holder that is not a Session.
- The grant's `resource_parent` is the Session's project, and its stream lives
  with the Session ([ADR#0096](./0096-connection-use-by-agents.md), Decision 2; the
  [resource-parent reference](../reference/connector-resource-parents.md)).
  A workload has no Session project.
- The relay's authoritative admission
  (`trogon-connector-relay/src/execution/ingress_admission.rs`, `observe`)
  refuses a grant whose `session_id`, `execution_attempt_id`, `plan_digest` or
  `authority_ceiling` is absent.
- A grant activates only once its execution attempt is Ready, and the proxy
  checks every request against live Session egress policy ([ADR#0096](./0096-connection-use-by-agents.md),
  Decisions 2 and 3). A workload has neither.
- A relay process is configured with exactly one tenant, one `ProxyBinding`,
  one `ConnectionGrantRef`, one grant expiry, one confirmation thumbprint and
  one confirmation JWK (`RelayProcessConfig` in `process_config.rs`), and
  refuses to start once that grant has expired. Admission compares every
  request's `ProxyBindingRef` against that single grant.
- A grant names exactly one `proxy_binding`, and a binding carries exactly one
  upstream host and one transport profile. A provider's file flow spans hosts:
  Slack's API host for `files.info` and its file host for the download; GitHub's
  API host for release assets and anonymous storage hosts for the redirect.
- A `ProxyBinding`'s `credential_role` is absent only for
  `Authentication.none`, in which case custody is never contacted
  (`proxy.proto`), and a release's anonymous entries exist only when it
  explicitly supports `Authentication.none`
  ([connector binding integration](../reference/connector-binding-integration.md)).
  A credentialed connection therefore has no anonymous binding for a storage
  host.
- A connection permit's `PolicySubject` is an `AgentId` or a hierarchy node.
  No subject names a platform workload.
- Attested workload registrations carry a `WorkloadRole` of `EgressProxy`,
  `Agent` or `Supervisor`. No role names the Files workload. The bus principal
  kinds are `agent`, `person` and `service`, so a platform caller on the bus is
  a `service` principal.
- The relay's audit facts attribute every use to the grant's agent
  (`PrincipalId` built from the agent id), which a workload grant does not
  have.

## Decision

### 1. The grant holder is a oneof

`ConnectionGrantTerms` gains a required `holder` oneof:

- `SessionAttemptHolder`: today's `session_id`, `execution_attempt_id`,
  `agent_revision_ref` and `plan_digest`, unchanged in meaning. Every rule of
  [ADR#0096](./0096-connection-use-by-agents.md) Decision 2 applies to this holder.
- `WorkloadHolder`:
  - the attested workload principal of [ADR#0098](./0098-attested-workload-identity.md), as the registration that
    authenticated it knows it, never a caller-supplied value;
  - a `purpose`, whose only value is `FILE_IMPORT`;
  - the `provider_account` connector control checked at issuance (section
    3): the Slack team id or the GitHub App installation id. It is absent only
    on a grant over an anonymous connection (section 4).

The four flat fields move into `SessionAttemptHolder`. Their field numbers and
names are reserved in `ConnectionGrantTerms`, per [ADR#0068](./0068-reference-fields-say-they-are-references.md)'s reservation rule,
so old bytes never decode as the new shape. Nothing is deployed, so no data
migrates.

The rest of the terms keep their meaning for both holders: connection
reference and authorization generation, authority ceiling, mode, confirmation
key thumbprint, audience, admitting permit, expiry and proxy binding. A
workload grant uses mode `HTTP_PROXY` and the matching audience.

For a workload holder, the grant's immutable `resource_parent` is the
connection's custody project, and the grant stream lives in that project, with
the sensitive stream classification of [ADR#0092](./0092-third-party-connection-model.md). The workload has no project of
its own, and the custody project is the one whose administrators govern the
connection and whose permit, or whose owner's permit, admitted the use. The
canonical name keeps its shape, `projects/{project}/connection-grants/{grant}`.

Two Session-only rules of [ADR#0096](./0096-connection-use-by-agents.md) get workload replacements:

- **Activation.** In place of "active only once the execution attempt is
  Ready", a workload grant is Activated by connector control as soon as the
  issuance checks of section 3 pass while the workload's [ADR#0098](./0098-attested-workload-identity.md) registration
  is live. It is revoked when that registration ends or its attestation lapses,
  as well as by the permit, standing and generation checks every grant has.
- **Egress.** In place of the live Session egress policy check, the relay
  checks the logical upstream against the release's FILE_IMPORT hosts for the
  grant's binding (section 4) and the platform egress policy of the Files
  `WorkloadRole`. A workload grant has no Session whose policy could widen or
  narrow that.

### 2. One grant per connection, purpose and binding, renewable while attestation holds

A workload grant is not per file. Files holds at most one live grant for each
(connection, `FILE_IMPORT`, proxy binding) triple and reuses it for every import
through that connection:

- A grant names one `proxy_binding`, so a connection whose FILE_IMPORT rules
  span several bindings (an API host and a file host) receives one grant per
  binding, issued together under the same checks.
- Grants are per worker replica. Each replica generates its own Ed25519
  confirmation key at start and registers the public key alongside its
  attested [ADR#0098](./0098-attested-workload-identity.md) registration. It is not the replica's SVID key: the SVID
  authenticates the replica to the platform, and the confirmation key only
  signs relay requests, so neither key's rotation or exposure moves the other.
  A grant's confirmation thumbprint names exactly one key, so replicas never
  share a confirmation key; a deployment of N replicas holds up to N grants
  per (connection, binding). The holder's workload principal is the replica's
  attested identity.
- Expiry is at most five minutes. The Files worker may renew a grant before it
  expires for as long as its [ADR#0098](./0098-attested-workload-identity.md) attestation holds; each renewal reruns
  every issuance check of section 3 and never extends a grant past the
  workload's credential validity. A fetch that would outlive the grant renews
  first; a transfer in flight never extends it. A `429` whose `Retry-After`
  runs past expiry waits for, and uses, a renewed grant.
- Live connection, permit and generation checks still revoke use within the
  bounded-live rule of [ADR#0096](./0096-connection-use-by-agents.md); a grant's remaining lifetime cannot override
  them.
- A grant names the connection's `ConnectionRef` as it was at issuance.
  `UpgradeConnector` gives the same connection id a new `ConnectionRef`
  ([ADR#0092](./0092-third-party-connection-model.md), section 4), and the relay refuses a grant whose
  `configuration_digest` is no longer current. The Files worker resolves the
  current `ConnectionRef` from the import's recorded `connection` before
  each fetch ([ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md), section 4) and, when it differs from the grant's,
  obtains a new grant for it first.

The `file_import_id` a request serves, and the provider account of that
import's `ProviderFileRef`, travel in the signed `ProxyRequestContext`
(`Trogon-Connection-Context`) of [ADR#0096](./0096-connection-use-by-agents.md) Decision 10, covered by the request
signature, as two new fields beside its `binding_ref` and `invocation_id`.
The grant a request uses is named by the context's existing
`binding_ref.grant_ref` (`ProxyBindingRef` carries a `ConnectionGrantRef` and
a `ProxyBindingId`), not by a binding alone: grants are per replica, so one
binding has several live grants, and only the grant reference says which one
signed the request. For a workload grant, the `ConnectionGrantRef`'s
`resource_parent` is the custody project (section 1).

The relay records the import id and the provider account in its audit facts.
The import id is attribution, not authority: the relay does not check it
against the path. The provider account is checked (section 5).

### 3. Connector control issues a workload grant only under an explicit permit and a provider-account match

Connector control issues or renews a `WorkloadHolder` grant only when all of
these hold:

- the requesting workload is authenticated by [ADR#0098](./0098-attested-workload-identity.md) attested identity, and
  its registration carries the new `Files` `WorkloadRole`, beside `EgressProxy`,
  `Agent` and `Supervisor`, for this tenant;
- the tenant's connection permission names that workload as its subject and
  permits the exact connection, or connections under a custody project, for
  the `FILE_IMPORT` purpose;
- the connection is Active, its authorization generation is current, and its
  release declares FILE_IMPORT rules for the binding;
- the provider account Files names, the Slack team or the GitHub App
  installation from the `ProviderFileRef` it is serving, equals the
  connection's provider account. Connector control refuses a mismatch and
  records the checked account in the grant's `WorkloadHolder` terms.

Because a grant is reused across imports (section 2), the issuance check alone
covers only the import that caused the grant. Two further checks cover every
later use:

- the Files worker compares the grant's recorded provider account with the
  account in the import's `ProviderFileRef` before every use, and refuses a
  mismatch as `CONNECTION_UNAVAILABLE` without a fetch ([ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md), section 6);
- the relay refuses a request whose signed context names a provider account
  other than the one the grant records (section 5).

A correctly behaving worker therefore never fetches a ref through a connection
of another workspace or installation, and a request that names another account
is refused at the relay. A compromised worker that signs a context with the
grant's own account while fetching another ref still reaches only what that
connection's account can read, the residual risk of section 4.

`PolicySubject` gains a workload variant, and a connection permit gains a set
of workload purposes. The workload subject names the Files workload of the
tenant, as its `WorkloadRole`, never an individual replica: one permit covers
every replica attested under that role, and a replica that comes or goes needs
no permit change. A permit whose subject is a workload must name at least
one purpose; a permit whose subject is an agent or node must name none. Absence
is denial, as in [ADR#0096](./0096-connection-use-by-agents.md) Decision 3: no tenant permission, no grant.
Person-owned connections keep [ADR#0093](./0093-connection-ownership-and-delegation.md)'s rule that only the owner's explicit
permit on an exact connection delegates them, so the Files workload uses a
person's connection only if that person named the workload in a permit on that
connection. The workload is then that person's delegate for file import, and
loses the delegation when the owner revokes it or loses access to the custody
project.

The permission is the tenant's decision that the Files workload may use a
connection to import files. Which files, and on whose behalf, is decided by the
caller of Files, which [ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md) limits to Board's service principal, and is
recorded on the import as the requesting Board attachment's `requester_ref`.

### 4. The authority ceiling is fixed by the release's FILE_IMPORT rules

A workload grant's method and path rules live where every grant's do, in
`authority_ceiling.http_requests`, as `HttpRequestRule { host, methods,
path_prefix }` entries. For a workload grant they are not derived from a file:
connector control copies them from the connector release's FILE_IMPORT rules
for the grant's binding, and intersects them with any narrower permit ceiling,
as [ADR#0096](./0096-connection-use-by-agents.md) Decision 3 intersects release, grant and permit sets.

| Provider | Binding | Rules |
| --- | --- | --- |
| Slack | API host, finite profile | GET `/api/files.info` |
| Slack | File host | GET `/files-pri/` |
| GitHub | API host, finite profile | GET `/repos/` (release assets by owner and name), GET `/repositories/` (resolving a renamed repository) |
| GitHub | Anonymous release-asset storage hosts, on the anonymous connection | GET under each approved host's download prefix |

Only GET is ever allowed.

Anonymous hops never use a credentialed connection. A binding without a
credential role exists only on a connection whose authentication is
`Authentication.none` ([ADR#0096](./0096-connection-use-by-agents.md), Decision 2), so the storage host a GitHub
release asset download redirects to is served by a separate anonymous
connection of the same release, in the same custody project, which the release
explicitly supports. It serves release-asset storage redirects only. There is
one anonymous connection per custody project, and Files picks it by resolving
it from the credentialed connection's project when it follows a redirect; the
import records only the credentialed connection, by its resource name. Files receives its own
FILE_IMPORT workload grants on that connection, under a permit that names it,
and custody is never contacted for them. Its ceiling lists only the release's
approved public storage hosts. It has no provider account, so its grants
record none, and the provider-account checks of section 3 apply only to the
credentialed hop, which already decided which repository's asset is
requested. This keeps [ADR#0096](./0096-connection-use-by-agents.md)'s rule that a credential
role is absent only for `Authentication.none`, at the price of a second
connection per GitHub custody project. The download profile is the finite profile in
version 1 and `BOUNDED_DOWNLOAD_HTTPS_V1` once [ADR#0110](./0110-bounded-download-relay-transport-profile.md) ships.

Containment comes from these fixed ceilings, the provider account recorded in
each grant and checked by the worker and the relay on every use, the Board-only
command authorization of [ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md) and the short renewable lifetime, not from
per-file grants.
A FILE_IMPORT ceiling is broader than one file: GitHub's REST paths cannot be
narrowed to release assets by a literal prefix, because the owner and repository
come first. A compromised Files worker could read, by GET within these
prefixes, anything the installation can read while its attestation holds. That
is the accepted cost of not minting a grant per file.

### 5. The relay admits many grants, loaded per request

A relay process stops being configured with one grant. It loads each request's
grant by the `grant_ref` inside the `ProxyBindingRef` of the request's signed
context, from the grant history it already reads for live checks, and admits
the request when:

- the grant is Activated, unexpired, and its holder is one the relay serves;
- the proxy binding in the grant equals the context's `binding_id` and is one
  of the bindings the relay is configured to serve, and the request's
  signature verifies under the grant's
  confirmation key thumbprint, with that key obtained from attested service
  state;
- the request matches the grant's `authority_ceiling.http_requests`;
- for a `WorkloadHolder` grant that records a provider account, the signed
  context names that same account;
- the live permit, connection standing and authorization generation checks of
  [ADR#0096](./0096-connection-use-by-agents.md) Decision 4 pass.

Nonce consumption keeps [ADR#0096](./0096-connection-use-by-agents.md) Decision 10's key, the pair (grant,
`invocation_id`), with the grant taken from that same `grant_ref`, so two
replicas' grants over one binding never share a replay namespace.

The per-process configuration (`RelayProcessConfig` today: `listen`, `tls`,
`owner_fence`, `tenant`, `binding`, `grant`, `authorization_generation`,
`grant_expires_at`, `grant_thumbprint`, `confirmation_jwk`, `profile`,
`restrictions`, `response_policy`) splits by owner:

| Field | Becomes |
| --- | --- |
| `listen`, `tls`, `owner_fence`, `tenant`, `profile` | Per process, unchanged |
| `binding` | Per process, as the set of bindings the relay serves |
| `grant`, `grant_expires_at`, `grant_thumbprint` | Per grant, read from the grant history the request names |
| `authorization_generation` | Per connection, read from connection state and compared with the grant's |
| `restrictions` | Per grant, as its `authority_ceiling.http_requests` intersected with the binding's release rules |
| `response_policy` | Per binding, from the pinned release |
| `confirmation_jwk` | Per grant holder, as below |

The relay reads a workload holder's public confirmation key from attested
service state, the Ed25519 public key registered with the [ADR#0098](./0098-attested-workload-identity.md)
registration of the holder's replica (section 2), never the SVID key, and
checks that its thumbprint equals the grant's. It never takes a key, or a key
URL, from the caller. A Session holder's key comes from the same registration
state for its supervisor.

Admission (`ingress_admission.rs`) accepts either holder: for a
`WorkloadHolder` it requires the workload principal and purpose in place of
`session_id`, `execution_attempt_id` and `plan_digest`, and still requires
`authority_ceiling`. Tenant isolation of relay processes
([connector security profile](../reference/connector-security-profile.md)) is
unchanged: one relay process still serves one tenant.

The relay's audit facts name the holder: a Session holder's use stays
attributed to its agent, and a workload holder's use is attributed to the
attested workload, its purpose and the `file_import_id` from the signed
context, never to an agent. For a person-owned connection the fact also names
the delegating owner, as [ADR#0096](./0096-connection-use-by-agents.md) Decision 9 requires.

### 6. Files never sees a SecretRef

Files requests grants, signs requests with its confirmation key, and reads the
relay's responses. It never names, receives or derives a `SecretRef`, an access
token or a refresh token. Custody resolves the credential for the relay only,
exactly as for a Session grant.

## Alternatives Considered

### Run each Files fetch under a synthetic Session

Rejected. It would invent an AgentRevision and plan digest that describe
nothing, and audit would attribute platform work to an agent that does not
exist.

### Mint a grant per file import

Rejected for version 1. A per-file grant would narrow each grant to one path,
but a grant has one binding while a provider's file flow spans an API host, a
file host and anonymous storage hosts, so each import would need several grants
issued, activated and loaded by the relay, and grant issuance load would grow
with attachment volume. The provider-account check and fixed ceilings give
containment at the connection, which is the unit a tenant already permits.

### Keep one grant per relay process and start a relay per grant

Rejected. Process start per grant makes grant issuance and process scheduling
the throughput limit, and the startup check of a fresh grant leaves little of a
five-minute lifetime for slow starts.

## Consequences

- Workload grants bypass the Session attempt anchor. Their safety rests on the
  tenant permit, the provider account recorded in each grant and checked on
  every use, the fixed FILE_IMPORT ceilings, the short renewable life and the
  per-replica confirmation key.
- Grant issuance load grows with the connections Files uses and their renewals,
  not with attachment volume.
- The relay becomes a multi-grant server, so its admission path must load grant
  state per request and cache it within [ADR#0049](./0049-revocation-latency-target.md)'s revocation bound.
- `PolicySubject`, the connection permit contract and `WorkloadRole` gain
  workload subjects, purposes and a Files role, which every reader must handle.
- Connector releases gain FILE_IMPORT rules per binding.
- A GitHub custody project whose release assets Files imports holds a second,
  anonymous connection for their storage hosts.
- Grants scale with worker replicas as well as connections, since each replica
  holds its own confirmation key, and each replica registers that key with its
  attested registration.

## References

- [ADR#0049: Revocation Latency Target](./0049-revocation-latency-target.md)
- [ADR#0068: A Reference Field Says It Is a Reference](./0068-reference-fields-say-they-are-references.md)
- [ADR#0092: Third-Party Connection Model](./0092-third-party-connection-model.md)
- [ADR#0093: Connection Ownership and Delegation](./0093-connection-ownership-and-delegation.md)
- [ADR#0096: Connection Use by Agents](./0096-connection-use-by-agents.md)
- [ADR#0098: Attested Workload Identity](./0098-attested-workload-identity.md)
- [ADR#0108: Files Domain](./0108-files-domain-owns-provider-file-import-and-storage.md)
- [ADR#0110: Bounded Download Relay Transport Profile](./0110-bounded-download-relay-transport-profile.md)
- [Connection HTTP Proxy](../reference/connection-http-proxy.md)
- [Connector Binding Integration](../reference/connector-binding-integration.md)
- [Connector Resource Parents](../reference/connector-resource-parents.md)
- [Connector Security Profile](../reference/connector-security-profile.md)
