# trogon-connector-control

Native Connector catalog, provider administration, consent and onboarding
control runtime.

## Authority and project roles

Control actions are authorized from live facts (`operator_admission`): the
tenant, the acting person, the project, and the grants the person holds. The
tenant, principal and project readers have no production implementation yet.

`project_roles::KvProjectRoleReader` is the production `RoleReader` for project
scopes. It reads the `PROJECT_MEMBERSHIPS` bucket that the project membership
service maintains ([ADR 0120](../../../../docs/adr/0120-project-membership-is-an-event-sourced-policy-plane-capability.md)).

| Project role    | Grants on the parent project         |
|-----------------|--------------------------------------|
| `administrator` | `ProjectAdmin` and `ProjectAccess`   |
| `member`        | `ProjectAccess`                      |
| none or unknown | nothing                              |

- The grant names the tenant of the caller's namespace and the project of the
  action's parent. The bucket has no tenant: the live authority refuses the
  action before reading roles unless the project fact says the project is live
  and owned by that exact tenant.
- `PlatformOperator` and `CatalogMaintainer` are never derived from a project
  role. Platform and catalog parents give an empty set.
- The reader serves a snapshot refreshed in the background (default every
  second) and answers `Unavailable` once it is older than the maximum age
  (default five seconds) or was never loaded, so authorization fails closed.
- The principal is matched as the subject-form principal id.

`OperatorAdmission::open_project_memberships` opens the existing bucket
through `KvProjectRoleReader` and binds the tenant to the authenticated
subject. The host must supply live tenant, principal and project readers.
A missing bucket fails startup. A project role alone cannot authorize control
of another person's personal connection.
