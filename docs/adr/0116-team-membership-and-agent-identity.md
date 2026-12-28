---
number: "0116"
slug: team-membership-and-agent-identity
status: draft
date: 2026-12-15
---

# ADR#0116: A Team owns membership and refers to Agents by identity

## Context

In the [Checkout example](../product/agent-teams.md), Sol reviews a change
and later takes over verification. The code under review is at revision
`r17`. Sol can run several Sessions and each can use a different revision
of the same Agent. Neither a new code revision nor a new Session changes
who belongs to Checkout.

A peer enrollment records a caller, an installation, a native session and a
`collaboration_ref`. A connector supplies that reference and its display
name. Neither proves which managed Agent is running or who authorized it
to join a team. A roster also loses live entries when a lease expires.
Using it as the membership list would remove a member on disconnect.

## Decision

### One membership history per team

A Team belongs to a Project in a tenant. The Team Decider owns the set of
member Agent IDs. The service **MUST** derive the tenant from authenticated
context, check the Project against the hierarchy, and authorize the caller
before reading or changing the team. A scoped ID in a request is a selector.
The [command authorizer](./0026-command-authorization-principal.md) and
[store scope](./0027-decider-multi-tenancy-primitive.md) enforce access.

The stream key contains the tenant node ID, Project ID and Team ID as
separate opaque values. Equal Team IDs in different scopes **MUST** resolve
to independent histories. Storage adapters **MUST** preserve those boundaries
even when an identifier contains punctuation used by the transport.

| Command | Required state | Event |
| --- | --- | --- |
| `CreateTeam` | No stream | `TeamCreated` establishes an empty team at revision 1. |
| `AddMember` | Observed Team revision is current and the Agent is absent | `MemberAdded` records the Agent ID. |
| `RemoveMember` | Observed Team revision is current and the Agent is present | `MemberRemoved` records the Agent ID. |

Each event carries the full scope and resulting Team revision. The service
**MUST** resolve an Agent before admission and check that the caller can add
it to this Project. Removing a member must remain possible after the Agent
is archived. The pure Decider takes the scoped command and prior history
as input. It performs no directory lookups.

A membership change increments the Team revision by one. The database
**MUST** append only if the stream position observed during replay still
holds. A store position can have gaps and is distinct from the logical Team
revision. A retry **MUST** preserve the caller's observed revision.

For example, Sol joins at revision 2, leaves at 3 and rejoins at 4. A
delayed removal based on revision 2 must fail at revision 4 even though Sol
is present again. A caller that wants to revoke the new membership must
read the current team and issue a new command.

### Admission of a managed peer

1. Resolve `collaboration_ref` through the trusted team directory within the
   authenticated tenant and Project. The directory **MUST** return exactly
   one Team. Reject a missing, ambiguous or out-of-scope mapping.
1. Verify the caller and current attachment against the managed Session
   binding. Read the Session's [pinned execution plan](./0031-agent-implementation-and-session-plan.md)
   to identify the Project and exact Agent revision. A native session ID
   alone cannot establish this binding.
1. Check the stable Agent ID against current membership. Apply the
   [Agent's interface and limits](./0070-agent-offered-interface-and-throughput-limits.md),
   team route policy and current authorization. A role can narrow the
   permitted work. It cannot grant a capability by itself.
1. Recheck access on subsequent reads, deliveries and claims. A stale
   roster, cached grant or previous attachment **MUST NOT** restore access
   after removal. A new Agent revision leaves active Session pins intact.

This rule covers managed team access. Existing standalone peer enrollment
does not automatically confer team access. Admission of external peers
without a managed Session remains an open policy decision.

### Keep independent decisions separate

Following the [stream placement rule](./0024-agent-platform-stream-topology.md),
the ordering needed for membership belongs in the Team stream. Other owners
retain their histories.

| Owner | Responsibility |
| --- | --- |
| Agent | Definition, revisions, capabilities and lifecycle. |
| Session | Execution plan, exact revision pin and turn history. |
| Peer | Connector attachment, lease, durable inbox and receipts. |
| Team | Membership and the authority to configure team routes. |
| Workflow or task owner | Dependencies, claims and results. Losing team membership does not rewrite past results. |

ACP controls a Session and A2A exposes calls to an Agent. Neither protocol
establishes Team membership. A channel reader's position and a tester's
claim can change independently of Team membership.

### Persistence and recovery

The service **MUST** persist events through the Decider database adapter.
The Console and connectors use commands and authorized queries. No
application-managed files, shared directories or local checkpoints may
supply state or act as a fallback on a failed write.

A snapshot represents one scoped history prefix. Replay **MUST** reject a
scope change, an invalid revision sequence or an unrecognized membership
event. Skipping an unknown revocation could incorrectly retain access.
A projection can help find a team but cannot independently authorize it.

`TeamJetStreamStore` uses a protected JetStream event stream per tenant.
The subject encodes the tenant, Project and Team IDs separately in hex.
The store checks the retention settings when it opens and again when it
resolves a history. At capacity it refuses new writes to preserve earlier
decisions. The service replays the events for `GetTeam` and membership
edits. It never authorizes a read from the snapshot bucket.

### Serving a roster

The Rust `serve_team_rpc` registration supports a shared NATS account with
[caller-specific grants](./0082-bus-principal-from-subject-and-edge-proof-of-possession.md). Each client may publish
only on its own `{tenant}.teams.v1.{kind}.{id}.TeamService.{method}` subjects
and subscribe only to its own `_INBOX.{tenant}.{kind}.{id}.{connection}.*`.
The service rejects a mismatched reply address before dispatch. Only trusted
services may access the underlying histories and role projection.

The host supplies live Project and Agent placement through `TeamHierarchy`.
`ProjectTeamPolicy` checks the Project and reads the caller's role from the
tenant's [membership projection](./0120-project-membership-is-an-event-sourced-policy-plane-capability.md)
on each request. A person with the member or administrator role can read
the roster. Only an administrator can create a team or edit membership.
For additions the policy checks current Agent placement and the directory
checks the Agent's latest lifecycle. The parent recorded at provisioning
cannot establish current placement after a move.

If a reply is lost, read `GetTeam` before deciding whether to try again.
Repeating an accepted creation returns `ALREADY_EXISTS`. Repeating an edit
with an outdated revision returns `ABORTED` when admission still succeeds.
Never substitute a newer revision automatically.

## Consequences

A single membership stream serializes concurrent edits to the same team.
An editor whose change conflicts must reload before submitting a new
decision. A membership change never requires a new Agent revision.

The [Team host](../how-to/serve-team-rosters.md) binds one Project per
tenant account. The NATS subscription identifies the tenant and caller
but carries no Project ID. Two hosts for different Projects in that
account could answer the same request.
[Team collaboration ownership](../reference/team-collaboration.md)
separates Decider histories, vaults and rebuildable presence.

The hosted Console exposes `GetTeam` to Project members. With managed
delivery enabled it also exposes `GetActivity` and `ControlHandoff` to
Project administrators. The host verifies the signed
credential and derives the same person principal used for NATS admission.
The local [Checkout preview](../product/agent-teams.md#explore-the-dashboard)
uses sample data.

Integration tests replace the service against the same database, read
the same revision from a second authenticated client and change the
hierarchy in JetStream. Deployment still needs an external hierarchy
publisher, broker grants and a fresh-host recovery test.

The managed host reads Session bindings from a protected projection and
rechecks Team membership, Agent placement and lifecycle for delivery.
The Session owner must keep the projection current. The Peer Decider owns
private delivery evidence. The operator decision history records the
administrator, reason and handoff revision. A pause can hold queued work,
and a cancellation must settle the pending obligation before later work can
advance. Neither action can recall a body already released to a Session.

For this deployment use one active host per account. The host serializes
preparation with operator decisions locally. The database retains the
decisions and pending deliveries across host replacement. Concurrent
active hosts would require a shared ordering boundary for preparation
and intervention.
