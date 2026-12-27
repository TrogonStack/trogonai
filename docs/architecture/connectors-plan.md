# Outbound Connector platform plan

This plan covers outbound connections where an agent uses a provider account
through TrogonAI. Inbound provider webhooks under
`rsworkspace/crates/platform/trogon-gateway/src/source/` are a separate system.

## High-level architecture

```mermaid
flowchart LR
    User[User in Console]
    Console[Console or provider gateway\nOAuth start and callback edge\n`trogon-provider-gateway`]
    Control[Connector control host\nconsent, callback handoff, grants\n`trogon-connector-control`]
    Work[Durable continuation worker\n`trogon-identity-probe-executor`]
    Probe[Identity probe\n`trogon-identity-probe-executor`]
    Secrets[Token custody and broker\n`trogon-secrets-service`]
    Relay[Agent HTTP relay\n`trogon-connector-relay`]
    Audit[Connection audit\n`trogon-connection-audit`]
    Provider[Slack, GitHub, Linear, and other provider APIs]
    NATS[(NATS JetStream\nstreams, KV, subjects)]

    User --> Console
    Console -->|sealed callback handoff| Control
    Control -->|exchange and stage request| Secrets
    Control -->|attempt and staging facts| NATS
    NATS --> Work
    Work --> Probe
    Probe -->|sealed credential request| Secrets
    Probe -->|identity call| Provider
    Probe -->|connection state and audit facts| NATS
    User -->|agent action| Relay
    Relay -->|audit before dispatch| Audit
    Relay -->|sealed credential request| Secrets
    Relay -->|generic HTTP| Provider
    Relay -->|journal and audit| NATS
    Secrets --> NATS
```

`trogon-connector-control` and `trogon-connection-audit` never receive provider
tokens. `trogon-secrets-service` owns token custody. The trusted
`trogon-identity-probe-executor` and `trogon-connector-relay` may briefly open a
sealed credential reply in their isolated execution paths to make the provider
request. The identity probe must never send that bearer to control, audit, logs,
or the agent.

## Work completed or currently represented by PRs

| Step | Result | Main crates | PR |
| --- | --- | --- | --- |
| 1. Generic provider release and response policy | Linear-specific relay policy and identity profile are represented by reviewed provider data. | `trogon-connector-relay`, `trogon-identity-probe-executor`, `trogon-connector-control` | #3167, #3342 |
| 2. Onboarding audit acceptance | A durable audit fact is written before the identity request, without inventing a later configuration digest. | `trogon-connector-control`, `trogon-connection-audit`, `trogon-identity-probe-executor` | #3348 |
| 3. OAuth exchange, staging, and continuation | Callback handoff, code exchange, staged credential custody, and continuation contracts are composed. | `trogon-connector-control`, `trogon-secrets-service`, `trogon-identity-probe-executor` | #3350, #3864, #3866 |
| 4. Durable continuation recovery | JetStream consumer naming and redelivery resume staged onboarding after a process restart. | `trogon-identity-probe-executor`, `trogon-connector-control` | #4060 |
| 5. Connector host lifecycle | The control API and callback handoff have a shared shutdown boundary and callback ingress hook. | `trogon-connector-control` | #3996 |

These PRs provide library behavior and tested compositions. They do not by
themselves make a deployable production process until the next step wires real
configuration, NATS clients, authority readers, and the worker into a running
binary.

## Remaining PR-sized steps

### 6. Production startup composition

Construct the real `ConnectorHost`, `ConsentRuntime`, `NatsOnboardingContinuation`,
and `NatsOnboardingContinuationWorker` from deployment configuration. Start the
NATS routes, custody clients, callback keys, and worker under one shutdown
boundary. Keep token custody inside `trogon-secrets-service` and keep
`trogon-connector-control` independent of it. This step also needs live tenant,
principal, project, and project-role readers for `OperatorAdmission`.

Main crates: `trogon-secrets-service`, `trogon-connector-control`,
`trogon-identity-probe-executor`, `trogon-connection-audit`.

Current blocker: the repository has the `TenantReader`, `PrincipalReader`, and
`ProjectReader` ports and test doubles, but no production implementations for
the first two. We must connect those ports to the authoritative identity
source, or add a separately owned adapter, before claiming that a production
control host is runnable. A placeholder that treats missing facts as empty or
active would weaken authorization and is not acceptable.

### 7. Local end-to-end QA

Run the real local processes and verify one complete scenario. The test must
cover consent, provider callback, code exchange, staging, durable continuation,
identity probe, activation, relay token acquisition, provider HTTP response,
and audit facts. It must assert that no token appears in control, audit, worker
logs, errors, or test output.

Main crates: all five outbound Connector crates plus the local NATS and provider
test fixture.

### 8. Project-owned Console connection screen

The existing `trogon-provider-gateway` personal OAuth screen already supports
connect, reconnect, status, and disconnect for person-owned accounts. It cannot
be reused unchanged for phase-one project-owned connections because its
authorization and browser proof require `Owner::Person`. Add a connector-specific
project route that uses project authorization, release metadata, and the sealed
callback edge. It must not read or proxy tokens.

Main crates: `trogon-provider-gateway`, `trogon-connector-control`, and the
Console frontend.

### 9. Provider descriptions

Add Slack and GitHub as immutable `ConnectorRelease` data. Each description
contains authorization and token endpoints, allowed hosts, scopes, response
policy, and identity query. New releases are pinned by digest. Existing
connections keep their old release until an explicit reconnect or upgrade.

Main crates: provider-release data consumed by
`trogon-connector-control`, `trogon-secrets-service`,
`trogon-identity-probe-executor`, and `trogon-connector-relay`.

### 10. Disconnect cleanup

Complete the deferred disconnect operation with provider revocation, credential
material destruction, connection state transition, and retry-safe cleanup.

Main crates: `trogon-connector-control`, `trogon-secrets-service`,
`trogon-connection-audit`.

### 11. Later capabilities

Add MCP through the relay, production file-import fetching, and the remaining
workload-grant flows after the core OAuth-to-relay path is proven.

Main crates: `trogon-connector-relay`, `trogon-files-service`,
`trogon-connector-control`, `trogon-secrets-service`.

## Release and rollout rule

Provider descriptions are immutable releases identified by a digest. If Slack's
token URL changes, publish a new release. Bob's existing connection continues
using the old release until an explicit reconnect or upgrade. Deploy readers
that understand both versions first, switch new or upgraded connections to the
new release, then remove old support only after no active connection references
it.

