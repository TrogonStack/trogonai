# Workload Authorization Grant issuer

Signs [Workload Authorization Grants](https://datatracker.ietf.org/doc/draft-carleton-workload-authz-grant/)
for one tenant's agents, and builds the issuer's discovery document and key
set. It implements the issuer of
[ADR#0106](../../../../docs/adr/0106-workload-authorization-grants-roles.md)
Decision 3, which fixes the grant's shape and the rotation rules. The values
and their reasons are in `src/constants.rs`.

- The key's private half stays in custody. `WagIssuer` signs through the
  `SignJws` and `ReadVerificationKeys` ports of `trogon-key-management`, and
  checks every signature against the published key before the grant leaves.
- An agent names a resource that `GrantPolicy` allows it. The grant's
  audience is the authorization server pinned for that resource, never one the
  agent chooses.
- `documents` returns the discovery document, the key set and their
  `Cache-Control` value. Serving them over HTTP, the broker's signing RPC and
  storage for grant targets belong elsewhere.

## Local verification

```sh
mise exec -- cargo nextest run -p trogon-wag-issuer
mise exec -- cargo clippy -p trogon-wag-issuer --all-targets -- -D warnings
```

The integration tests verify issued grants with `jsonwebtoken` against the
issuer's own key set, as an independent receiver would.
