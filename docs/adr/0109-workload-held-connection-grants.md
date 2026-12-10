---
number: "0109"
slug: workload-held-connection-grants
status: draft
date: 2026-12-10
---

# ADR#0109: A Connection Grant Can Be Held by an Attested Workload for One File Import, Not Only by a Session Attempt

## Context

[ADR#0096](./0096-connection-use-by-agents.md) binds every use of a connection
to a Session execution attempt. The grant names the Session, the attempt, the
AgentRevision and the plan digest; the supervisor holds the confirmation key;
attempt end revokes the grant. That is the right anchor for agent code, whose
authority comes from an admitted plan.

The Files domain of
[ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md) is not
an agent and has no Session. It is a platform workload that must fetch one
provider file through the relay, under the tenant's authority, without seeing
the credential. The current contracts and code cannot express that:

- `ConnectionGrantTerms` (`trogonai.connections.grants.v1alpha1`) carries
  `session_id`, `execution_attempt_id`, `agent_revision_ref` and `plan_digest`
  as required top-level fields. There is no holder that is not a Session.
- The relay's authoritative admission
  (`trogon-connector-relay/src/execution/ingress_admission.rs`, `observe`)
  refuses a grant whose `session_id`, `execution_attempt_id` or `plan_digest`
  is absent.
- A relay process is configured with exactly one tenant, one `ProxyBinding`,
  one `ConnectionGrantRef`, one grant expiry, one confirmation thumbprint and
  one confirmation JWK (`RelayProcessConfig` in `process_config.rs`), and
  refuses to start once that grant has expired. Admission compares every
  request's `ProxyBindingRef` against that single grant.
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
  ADR#0096 Decision 2 applies to this holder.
- `WorkloadHolder`:
  - the attested workload principal of
    [ADR#0098](./0098-attested-workload-identity.md), as the registration that
    authenticated it knows it, never a caller-supplied value;
  - a `purpose`, whose only value is `FILE_IMPORT`;
  - the `file_import_id` the grant serves.

The four flat fields move into `SessionAttemptHolder`. Their field numbers and
names are reserved in `ConnectionGrantTerms`, per
[ADR#0068](./0068-reference-fields-say-they-are-references.md)'s reservation
rule, so old bytes never decode as the new shape. Nothing is deployed, so no
data migrates.

The rest of the terms keep their meaning for both holders: connection
reference and authorization generation, authority ceiling, mode, confirmation
key thumbprint, audience, admitting permit, expiry, proxy binding and resource
parent. A workload grant uses mode `HTTP_PROXY` and the matching audience.

### 2. Connector control issues a workload grant only under an explicit permit for that purpose

Connector control issues a `WorkloadHolder` grant only when all of these hold:

- the requesting workload is authenticated by ADR#0098 attested identity, and
  its registration says it is the Files workload of this tenant, which needs a
  new `WorkloadRole` for Files beside `EgressProxy`, `Agent` and `Supervisor`;
- the tenant's connection permission names that workload as its subject and
  permits the exact connection, or connections under a custody project, for
  the `FILE_IMPORT` purpose;
- the connection is Active, its release allows the bounded download profile of
  [ADR#0110](./0110-bounded-download-relay-transport-profile.md) for the
  binding, and the authorization generation is current.

`PolicySubject` gains a workload variant, and a connection permit gains a set
of workload purposes. A permit whose subject is a workload must name at least
one purpose; a permit whose subject is an agent or node must name none. Absence
is denial, as in ADR#0096 Decision 3: no tenant permission, no grant.
Person-owned connections keep ADR#0093's rule that only the owner's explicit
permit on an exact connection delegates them, so a workload can use a person's
connection only if that person permitted it.

The permission is the tenant's decision that the Files workload may use a
connection to import files. Which files, and on whose behalf, is decided by the
caller of Files (Board) and recorded on the import as `requested_by`.

### 3. A workload grant is narrow and short

| Limit | Value |
| --- | --- |
| Lifetime | At most 5 minutes, not renewable |
| Method | GET only |
| Path | One exact path prefix, at a segment boundary, for the file being fetched |
| Transport profile | `BOUNDED_DOWNLOAD_HTTPS_V1` only |
| Confirmation | Bound to the workload's confirmation key, proved per request with the RFC 9421 relay signature of ADR#0096 Decision 10 |

The path prefix is derived by connector control from the import's provider
reference and the connector's release metadata, not taken from the caller's
location hint. A fetch that needs a second host follows ADR#0110's redirect
rules, which never carry the credential.

A failed fetch does not extend the grant. A retry asks for a new grant.

### 4. The relay admits many grants, loaded from grant state

A relay process stops being configured with one grant. It loads each request's
grant by the `ProxyBindingRef` the request names, from the grant history it
already reads for live checks, and admits the request when:

- the grant is Activated, unexpired, and its holder is one the relay serves;
- the proxy binding in the grant equals one of the bindings the relay is
  configured to serve, and the request's signature verifies under the grant's
  confirmation key thumbprint, with that key obtained from attested service
  state;
- the live permit, connection standing and authorization generation checks of
  ADR#0096 Decision 4 pass.

Its per-process configuration keeps the tenant, the listener, the bindings it
serves and its authority, journal and broker endpoints. Grant, expiry and
confirmation key become per-request data. Tenant isolation of relay processes
([connector security profile](../reference/connector-security-profile.md))
is unchanged: one relay process still serves one tenant.

The relay's audit facts name the holder: a Session holder's use stays
attributed to its agent, and a workload holder's use is attributed to the
attested workload and the `file_import_id`, never to an agent.

### 5. Files never sees a SecretRef

Files requests a grant, signs requests with its confirmation key, and reads
the relay's response. It never names, receives or derives a `SecretRef`, an
access token or a refresh token. Custody resolves the credential for the relay
only, exactly as for a Session grant.

## Alternatives Considered

### Run each Files fetch under a synthetic Session

Rejected. It would invent an AgentRevision and plan digest that describe
nothing, and audit would attribute platform work to an agent that does not
exist.

### Give Files a long-lived grant per connection

Rejected. A grant scoped to a connection rather than a file would let a
compromised worker read anything the connection can reach for as long as it
lives. Per-import grants keep each fetch to one path prefix for five minutes.

### Keep one grant per relay process and start a relay per fetch

Rejected. Process start per fetch makes grant issuance and process scheduling
the throughput limit, and the startup check of a fresh grant leaves almost
nothing of a five-minute lifetime for slow starts.

## Consequences

- Workload grants bypass the Session attempt anchor. Their safety rests on the
  tenant permit, the narrow path, the short life and the confirmation key.
- Grant issuance load grows with attachment volume instead of Session count.
  Files bounds it with a per-tenant concurrency cap of 4.
- The relay becomes a multi-grant server, so its admission path must load grant
  state per request and cache it within ADR#0049's revocation bound.
- `PolicySubject` and the connection permit contract gain workload subjects and
  purposes, which every permit reader must handle.

## References

- [ADR#0049: Revocation Latency Target](./0049-revocation-latency-target.md)
- [ADR#0068: A Reference Field Says It Is a Reference](./0068-reference-fields-say-they-are-references.md)
- [ADR#0093: Connection Ownership and Delegation](./0093-connection-ownership-and-delegation.md)
- [ADR#0096: Connection Use by Agents](./0096-connection-use-by-agents.md)
- [ADR#0098: Attested Workload Identity](./0098-attested-workload-identity.md)
- [ADR#0108: Files Domain](./0108-files-domain-owns-provider-file-import-and-storage.md)
- [ADR#0110: Bounded Download Relay Transport Profile](./0110-bounded-download-relay-transport-profile.md)
- [Connection HTTP Proxy](../reference/connection-http-proxy.md)
- [Connector Security Profile](../reference/connector-security-profile.md)
