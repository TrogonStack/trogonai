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

The existing Peer JetStream adapter demonstrates scoped event appends and
expected-position checks. Its resolver and retention settings belong to
Peer. Selecting and qualifying a Team database adapter requires independent
tests for isolation, conflicting writers, outage recovery and restoration
on a fresh host. The domain contract leaves the engine open.

## Consequences

A single membership stream serializes concurrent edits to the same team.
An editor whose change conflicts must reload before submitting a new
decision. A membership change never requires a new Agent revision.

The first implementation covers membership decisions, event encoding and
replay. A service still needs to enforce admission, persist the stream,
bind Sessions to Peers and invalidate access when members leave. The
[Console preview](../product/agent-teams.md#explore-the-dashboard) uses
sample data until those paths exist.
