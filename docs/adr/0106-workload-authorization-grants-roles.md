---
number: "0106"
slug: workload-authorization-grants-roles
status: draft
date: 2026-12-09
---

# ADR#0106: Trogon IdP Is the Only Workload Authorization Grant Receiver, the Harness Asks a Platform Program for Each Grant, and the Platform Signs Grants Outside SPIRE

## Context

The Workload Authorization Grant (WAG,
[draft-carleton-workload-authz-grant-02](https://datatracker.ietf.org/doc/html/draft-carleton-workload-authz-grant-02))
lets an agent obtain an OAuth access token under its own identity, with no
person signing in and no OAuth client provisioned per agent. Three parties
take part:

- **The issuer**, the agent's platform. It signs a short-lived JWT
  (`typ: oauth-wag+jwt`, `iss`, `sub` naming the agent, `aud` naming one
  authorization server, `exp`, `iat`, `jti`, optional `scope`) and publishes
  its keys through `{issuer}/.well-known/openid-configuration`.
- **The client**, the agent's runtime. It finds the authorization server from
  the resource's RFC 9728 metadata, asks the issuer for a grant, and spends it
  in one RFC 7523 `jwt-bearer` request with `resource` and no client
  authentication. No refresh token comes back.
- **The receiver**, the authorization server. It trusts registered issuers,
  verifies the grant, applies local resource and scope policy, and issues an
  access token bound to the resource.

Anthropic ships two issuers: Claude Managed Agents and Claude Tag. The
[MCP workload identity federation extension](https://github.com/modelcontextprotocol/ext-auth/blob/main/specification/experimental/workload-identity-federation.mdx)
names WAG as the way an MCP client gets a token without a browser.

A spike on 2026-12-08 built all three roles in this repository: an issuer, a
verifier, a small receiver and a harness client. It ran them against each
other, against Anthropic's sample gateway verifier, and against a live coding
model using a WAG-protected MCP server through the harness CLI. It found:

1. **Real grants differ from the draft.** Managed Agents sends `aud` as a
   one-element array, and a string-only claim type refused every real grant.
   Claude Tag uses one issuer, `https://identity.anthropic.com/agents`, for
   every organization. A receiver that trusts by issuer alone accepted another
   organization's token. Tag grants carry no `scope` claim and do not
   document `typ`.
2. **The existing credential broker already spends a grant.**
   `ProviderGrantEffects::jwt_bearer` in `trogon-secrets-service` exchanged a
   WAG with no code change, and refused a replay as `InvalidGrant`.
3. **The harness client needed four changes.**
   - It required `authorization_endpoint` in authorization server metadata.
     RFC 8414 requires that only when the authorization code flow exists, and
     a receiver that only accepts grants has none.
   - It needed a way to get a grant without holding the key.
   - When a refusal came, it told the model to sign in with a browser. The
     model then tried to run that command in its shell.
   - With no refresh token, an expired access token failed the server instead
     of leading to a fresh grant.

Since the spike, Trogon IdP has shipped a production receiver (idp_umbrella
#548). It supports generic `wag`, `managed_agents` and `claude_tag`
registrations, and it handles every point in item 1:

- `aud` may be a string or a one-element array.
- A shared issuer is pinned by `tenant_claim`/`tenant_value`, and a Tag
  subject must match its tenant.
- Each registration gets its own `typ` rule.
- An omitted scope falls back to the registration's defaults.
- Each `jti` is consumed once.
- Lifetimes are capped at 45 seconds for Managed Agents and 600 seconds
  otherwise.
- Exchanges are audited.

The generic `wag` profile requires `typ: oauth-wag+jwt` and a non-empty `jti`.

[ADR#0053](./0053-external-oidc-federation-surface.md) already plans a
separate external issuer with OIDC discovery over HTTPS. The
[JWT-SVID issuer spike](../research/workload-identity/jwt-svid-issuer-spike.md)
recommends SPIRE's native JWT-SVID signing as its key-holding substrate.
That recommendation comes with a stated trigger for revisiting it: a target
that "requires a claim SPIRE cannot add (for example `jti`, …)". A JWT-SVID
carries header `typ: JWT` and only `aud`, `exp`, `iat`, `iss` and `sub`, so
Trogon IdP's generic `wag` profile refuses it.

[ADR#0017](./0017-aauth-agent-authentication.md) authenticates agents at this
platform's own HTTP edge with per-request proof of possession. WAG is a
bearer grant to someone else's OAuth authorization server. The two do not
compete.

## Decision

### 1. Trogon IdP is the only WAG receiver

A service on this platform that accepts calls from external agents protects
itself with Trogon IdP access tokens. It publishes RFC 9728 metadata naming
Trogon IdP, and it never verifies a WAG itself. This repository carries no
WAG authorization server or WAG verifier in production code. The spike's
`trogon-wag` crate is not merged. Its interop findings are recorded above and
in Trogon IdP's tests.

### 2. The harness client gets each grant from a program the platform provides

An MCP server entry may set `oauth.workload_grant_command`: a program, plus
its arguments, that prints one grant to standard output. The harness runs it
with the authorization server's issuer identifier in `WAG_AUDIENCE`, through
the host's process spawner, with a timeout and with cancellation. The
harness:

- never holds the signing key, and never caches or logs a grant;
- sends a grant only to a token endpoint whose metadata lists
  `urn:ietf:params:oauth:grant-type:jwt-bearer`, and always sends `resource`;
- asks for the configured scopes, otherwise the scope the challenge named,
  otherwise none;
- files the access token like any other credential, with no client
  authentication and no refresh token;
- answers the next `401` after expiry with a fresh grant, not a failure;
- reports a refused grant as the platform's or the server administrator's
  problem, never as a reason to sign in.

The program is the seam. A local issuer, the broker, or Claude Managed
Agents' own credential surface can each sit behind it without the harness
changing.

### 3. This platform signs its agents' grants with a key it governs, not with JWT-SVIDs

When this platform's agents need grants for third-party authorization
servers, the platform signs them as the [ADR#0053](./0053-external-oidc-federation-surface.md) external issuer, with a key
that custody holds. Only the broker asks custody to sign. The grant carries
`typ: oauth-wag+jwt`, a fresh `jti`, `nbf`, a lifetime of at most five
minutes, and the agent's stable identifier as `sub`. Its `aud` is exactly
the audience the harness passed, and only if the agent's grant policy allows
that receiver.

This is the "separately governed assertion issuer" the JWT-SVID spike
anticipated: WAG requires `jti` and its own `typ`, and SPIRE cannot add
either. SPIRE stays the substrate for workload attestation under
[ADR#0098](./0098-attested-workload-identity.md). The broker checks that
attestation before it asks custody to sign.

Nothing under this decision is built until a third-party receiver this
platform's agents must call accepts WAG. Until then, the grant command points
at whatever issuer the deployment already trusts.

## Alternatives Rejected

### Keeping a WAG authorization server in this repository

The spike's receiver was enough for tests. Trogon IdP's receiver adds what
production needs: registrations through a management API, policy revisions,
entities created on first exchange, audit events, and per-profile rules. Two
receivers would drift on exactly the details item 1 shows are fragile.

### Giving the harness the signing key

The harness runs the model's tool calls in the same process tree. A key in
its environment is a key the model can print. A program the platform
provides can hold the key elsewhere, or hold none and ask the broker.

### Signing WAGs with SPIRE JWT-SVIDs

Trogon IdP's generic profile refuses them (no `jti`, `typ: JWT`). Relaxing
that profile for this platform's own issuer would weaken replay protection
for the one issuer this platform controls.

### An OAuth client per agent with client credentials

It works with any authorization server today, but it is the per-agent
provisioning and secret custody that WAG exists to remove.

## Consequences

- An MCP server protected by Trogon IdP, Claude Managed Agents' receivers, or
  any other WAG receiver is usable by the harness with no person present,
  once the deployment provides a grant command.
- Every interop rule for receiving grants lives in Trogon IdP. A fix for a
  new issuer's quirk lands there once.
- The harness gains a process-spawning dependency in its authorizer. A host
  that cannot run programs refuses WAG servers with a typed error, not a
  sign-in prompt.
- Decision 3 adds a signing path to custody. It inherits [ADR#0053](./0053-external-oidc-federation-surface.md)'s open
  questions about the external issuer's origin, its algorithm and
  revocation latency.

## Open Questions

- Should Trogon IdP itself offer a grant command, so a deployment's agents
  can get grants from the IdP's issuer without the broker?
- Which algorithm does the external issuer sign with, given [ADR#0053](./0053-external-oidc-federation-surface.md)'s
  RSA-only constraint for one provider and ES256 everywhere else?
- How does an agent's grant policy name allowed receivers: by authorization
  server issuer, by resource, or both?
- Live verification against Claude Managed Agents and Claude Tag needs a
  beta-enabled organization and a public HTTPS resource, for this platform as
  a client as well as for Trogon IdP as a receiver.

## References

- [ADR#0017: AAuth Agent Authentication over a Trogon NATS PoP Binding](./0017-aauth-agent-authentication.md)
- [ADR#0053: External OIDC Federation Surface for Agent Identity](./0053-external-oidc-federation-surface.md)
- [ADR#0094: The Platform Authorizes Third-Party Connections as an OAuth Client](./0094-oauth-authorization-protocol.md)
- [ADR#0098: Workload Identity Requires Attested Issuance](./0098-attested-workload-identity.md)
- [JWT-SVID issuance and discovery compatibility spike](../research/workload-identity/jwt-svid-issuer-spike.md)
- [draft-carleton-workload-authz-grant-02](https://datatracker.ietf.org/doc/html/draft-carleton-workload-authz-grant-02)
- [MCP workload identity federation extension](https://github.com/modelcontextprotocol/ext-auth/blob/main/specification/experimental/workload-identity-federation.mdx)
- [Claude Managed Agents: accept workload authorization grants](https://platform.claude.com/docs/en/managed-agents/accept-workload-authorization-grants)
- [Claude Tag token reference](https://claude.com/docs/claude-tag/admins/federated-access/token-reference)
- RFC 7523, RFC 8414, RFC 8707, RFC 9068, RFC 9728
