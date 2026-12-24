# Connector platform high-level architecture

This diagram shows the outbound Connector path. Inbound provider webhooks are handled by the gateway and are outside this flow.

The order is easiest to read in these two timelines. The first timeline runs once when a connection is created. The second runs every time an agent uses that connection. The continuation is durable work, so a callback process may stop after staging and another worker can resume it.

```mermaid
sequenceDiagram
    autonumber
    actor User
    participant Console
    participant Gateway as Console callback gateway
    participant Control as Connector control host
    participant Provider as Slack, GitHub, Linear, ...
    participant Secrets as Secrets-service
    participant Work as Durable continuation work
    participant Probe as Identity-probe worker
    participant Audit as Connection audit
    participant State as Attempt and connection history

    User->>Console: Approve a provider connection
    Console->>Control: Start OAuth consent
    Control-->>User: Redirect to provider
    User->>Provider: Approve access
    Provider-->>Gateway: Temporary authorization code
    Gateway->>Control: Sealed callback handoff
    Control->>Control: Verify session, state, PKCE binding, and claim once
    Control->>Secrets: Exchange code and stage credential
    Note over Secrets: Token stays inside secrets-service
    Secrets-->>Control: Staging accepted, with no token
    Control->>Work: Publish durable staged-continuation work
    Work->>Probe: Deliver or redeliver the exact attempt
    Probe->>Audit: Write onboarding acceptance
    Note over Audit: Release digest is recorded. Connection configuration digest does not exist yet.
    Probe->>Secrets: Read staged credential through sealed custody reply
    Probe->>Provider: Call provider identity endpoint
    Provider-->>Probe: Identity result
    Probe->>Secrets: Store or verify the account fingerprint
    Probe->>State: Activate connection and compute configuration digest
    Probe->>State: Record terminal success or failure
    Work-->>Probe: Retry after an unavailable dependency
```

```mermaid
sequenceDiagram
    autonumber
    actor Agent
    participant Relay as Connector relay
    participant Audit as Relay audit
    participant Secrets as Secrets-service
    participant Provider as Provider
    participant Journal as Relay journal

    Agent->>Relay: Send HTTP request
    Relay->>Audit: Record acceptance before dispatch
    Relay->>Secrets: Request token for this grant
    Secrets-->>Relay: Sealed token reply
    Relay->>Provider: Make generic HTTP call
    Provider-->>Relay: Provider response
    Relay->>Journal: Record the completed request
    Relay-->>Agent: Return provider result
```

## What the arrows mean

1. The user approves a provider connection in the console.
2. The provider returns a temporary authorization code to the console callback gateway. The gateway forwards it to the connector-control host through a sealed NATS handoff.
3. Connector-control verifies the session and single-use OAuth state, claims the attempt, and asks secrets-service to exchange and stage the credential. No token crosses back to connector-control.
4. A durable continuation item starts the identity-probe worker. Redelivery or startup recovery can resume the same attempt after a process failure.
5. The worker writes the onboarding acceptance before asking custody for the staged token. The acceptance uses the attempt, connection, principal, worker, release, and correlation identifiers. It does not invent a connection configuration digest.
6. The worker receives a sealed credential reply, makes the release-reviewed identity call, and sends the identity fingerprint back to custody.
7. Connector-control activates the connection only after the identity and custody checks succeed. It then stores the exact configuration bytes and their SHA-256 digest. Attempt and connection history record the terminal result.
8. Later, an agent sends an HTTP request to the relay. The relay audits before dispatch, obtains a sealed credential reply, calls the provider, journals the result, and returns the provider response.

Connector-control and connection-audit never receive provider tokens. The relay and secrets-service are the only parts allowed to depend on token custody.

## Storage choice

The Rust code does not use EventStoreDB. It uses NATS JetStream through Rust traits and stores.

- JetStream streams hold durable event histories.
- JetStream KV buckets hold snapshots, projections, and idempotency state.
- NATS subjects carry service requests and sealed credential replies.

The code may call an abstraction an `event_store`, but that means a TrogonAI storage interface backed by JetStream in this system.

## Release changes and rollout

A provider description is an immutable `ConnectorRelease` identified by its release id and definition digest. A change to Slack's token endpoint creates a new release. Bob's existing connection keeps the old release until an explicit upgrade or reconnect. If the old endpoint stops working, custody or the relay records a reconnect-required outcome rather than silently changing the endpoint.

```mermaid
flowchart LR
    Old[Existing connections\nrelease v1] --> Keep[Keep using v1]
    New[Publish reviewed release v2\nnew digest and token URL] --> Switch[Use v2 for new connections\nor explicit upgrades]
    Keep --> Contract[Remove v1 only after\nno active references remain]
    Switch --> Contract
```

Rollout order is expand, switch, contract. First deploy readers that understand the old and new release shapes. Then publish or select the new release. Remove old release support only after active connections no longer reference it. A rollback to an older binary must fail closed on an unknown release rather than silently using a different endpoint.

## Current implementation boundary

PR #3996 adds the host lifecycle and callback continuation hook. The production composition still needs to construct the host with the real secrets-service authorities, start the durable continuation worker, and use the real broker ports. Until those pieces exist, the complete OAuth-to-relay flow cannot run in production.
