---
number: "0120"
slug: project-membership-is-an-event-sourced-policy-plane-capability
status: draft
date: 2026-12-20
---

# ADR#0120: Project Membership Is an Event-Sourced Policy-Plane Capability Projected to PROJECT_MEMBERSHIPS

## Context

The Agent Vault service asks, live, whether a principal is an administrator of a
project (ADR 0119). It reads the `PROJECT_MEMBERSHIPS` KV bucket, but nothing
wrote it, so every check answered no. ADR 0066 gives "current access, members,
grants" to the policy plane, not to the projects domain. The projects domain
has only protos: `CreateProject` and `ProjectCreated` carry no creator, and
ADR 0069 (draft) would record the actor in the event envelope instead.

## Decision

- Project membership is an event-sourced capability of the policy plane, in
  the proto package `trogonai.policy.project_memberships.*`, with two crates
  under `rsworkspace/crates/policy/`: `trogon-project-membership-domain` (the
  pure decider) and `trogon-project-membership-service` (NATS endpoint,
  projector and binary). It reuses the projects domain's `ProjectId`.
- One stream per project. Events: `ProjectMembershipEstablished`,
  `ProjectRoleGranted`, `ProjectRoleRevoked`. The roles are `administrator`
  and `member`.
- Commands and rules:
  - `EstablishProjectMembership` names the first administrator. It is accepted
    only from a service principal, once per project.
  - `GrantProjectRole` and `RevokeProjectRole` are accepted only from a person
    who is a current administrator of the project and who is the acting person
    of the request (the principal in the subject, ADR 0082).
  - Revoking, or demoting, the last administrator is refused. Granting the
    role a principal already holds is refused. A grant replaces a different
    role.
- All three commands write with `StreamUnchanged`, so a second establish is
  refused by the domain (`MEMBERSHIP_ALREADY_ESTABLISHED`) and not as a write
  conflict.
- The stream subject token is the lowercase hex of the project id, because a
  project id may contain dots or wildcards.
- A projector keeps `PROJECT_MEMBERSHIPS` in the format the vault reads: key
  `{hex(project)}.{hex(principal)}`, value the role text. A grant or
  establish is a put and a revoke is a delete. It resumes from a checkpoint in
  `PROJECT_MEMBERSHIP_CHECKPOINTS`. A service runs the projector on a tick and
  once after each accepted command, so a command's effect is visible to the
  vault when the reply is sent. A failure of that extra pass is logged, and
  the tick catches up.
- The service creates the bucket (history 5). The vault never does.

## Consequences

- The vault's administrator checks become real once a project's membership is
  established.
- The optional `trogon-project-membership-service follow-projects --tenant <id>
  --events-stream <stream> --subject-prefix <prefix> --service-principal <id>`
  process sends `EstablishProjectMembership` for the person who created each
  project. Run it alongside `serve` only when a trusted project host writes
  the project history. This repository defines the contracts and NATS host
  metadata. A separate project writer must produce the history.
- Restrict publication on the history to that host and restrict each command
  publisher to its own principal subject (ADR 0082). The follower checks
  history retention and subject scope at startup. It cannot verify publisher
  permissions. Give it read access to history, access to its `projects.>`
  checkpoint keys, and permission to send the establish command as its
  service principal. Use one membership account per tenant because membership
  keys have no tenant component.
- The first event on `<prefix>.<hex(tenant)>.<hex(project)>` must be a
  `ProjectCreated` in the matching `ProjectEvent`, with a person in the
  host-stamped `command-actor` envelope field. Missing actors, non-person
  actors and later creation events grant nothing. Invalid creation records
  and command failures leave the checkpoint in place for investigation
  and retry. A replay cannot replace a project's administrator or restore
  a revoked creator because the domain accepts establishment only once.
- For legacy projects and projects without a trusted creator, an operator
  can set the first administrator with
  `trogon-project-membership-service establish --project <id>
  --administrator <principal> --service-principal <id>`. It sends
  `EstablishProjectMembership` on the existing endpoint under the subject
  `project_membership.service.{id}...` and prints the typed outcome
  (`established`, `already established`, or `refused (<reason>)`); a repeat is
  exit 0, a refusal or failure is non-zero. The server derives the principal
  from the subject (ADR 0082), so the credentials in `--nats-creds` must be
  allowed to publish under the service principal's subject and nothing else
  may. `grant` and `revoke` subcommands send the same request path as the
  acting administrator (`--acting-administrator`), whose subject the
  credentials must likewise be allowed to publish under. No secret is printed.
- The Connector control `RoleReader` is a synchronous, tenant-scoped seam. It
  is served from a snapshot (see "Connector control" below).

## Connector control

`trogon-connector-control` reads this bucket through `KvProjectRoleReader`.
Its grant model has platform grants (`PlatformOperator`, `CatalogMaintainer`)
and tenant-and-project grants (`ProjectAdmin`, `ProjectAccess`), while the
bucket knows only a project and a principal. The mapping is deliberately
narrow, and fails closed:

- `administrator` gives `ProjectAdmin` and `ProjectAccess`; `member` gives
  `ProjectAccess`. A missing entry, a deleted key, or a value that is not
  exactly one of the two role texts gives no grant.
- Only the project named by the action's parent is consulted. The grant names
  the tenant of the caller's namespace. The bucket carries no tenant, so
  tenant ownership still comes from the project fact that the live authority
  checks before it reads roles: a membership cannot reach a project of another
  tenant.
- Platform and catalog grants are never derived from project roles.
- The principal is the subject-form principal id of the acting person, so the
  `--administrator` and grant targets must use that form.
- The reader is synchronous, so a background task refreshes a snapshot (default
  every 1s) and the reader answers `Unavailable` when the snapshot is older
  than its maximum age (default 5s) or was never loaded. A revocation takes
  effect within one refresh, and an unreachable bucket stops granting within
  the maximum age.

The key encoding, bucket name and value parsing live in
`trogon-project-membership-domain` and are shared by the projector, the vault
adapter and this reader.
