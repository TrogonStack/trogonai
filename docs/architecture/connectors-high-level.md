# Connector platform high-level architecture

This diagram shows the outbound Connector path. Inbound provider webhooks are handled by the gateway and are outside this flow.

```mermaid
flowchart LR
    user[User] --> console[Console]
    agent[Agent] --> relay[Connector relay\nplain HTTP]

    console -->|start consent| control[Connector control\nOAuth and connection APIs]
    control -->|redirect| provider[Provider\nSlack, GitHub, Linear, ...]
    provider -->|authorization code| callback[OAuth callback handoff]
    callback --> control

    control -->|exchange code and stage credential| secrets[Secrets-service\ncredential broker]
    secrets -. sealed NATS reply .-> control
    control -->|staged callback continuation| continuation[NatsOnboardingContinuation\nidentity-probe executor]
    continuation -->|identity request| secrets
    continuation -->|provider HTTP probe| provider
    continuation --> audit[Connection audit\nappend-only facts]
    continuation -->|activate or reject| state[Connection state\nJetStream history and snapshots]

    relay -->|admission and audit acceptance| relayAudit[Relay audit]
    relay -->|token acquisition over NATS| secrets
    secrets -. sealed token reply .-> relay
    relay -->|generic HTTP egress| provider
    relay -->|request journal| journal[Relay journal]

    nats[(NATS JetStream)] --- control
    nats --- secrets
    nats --- continuation
    nats --- audit
    nats --- state
    nats --- journal

    classDef secret fill:#fee2e2,stroke:#b91c1c,color:#111827;
    classDef boundary fill:#dcfce7,stroke:#15803d,color:#111827;
    class secrets secret;
    class control,relay,continuation boundary;
```

## What the arrows mean

1. The user approves a provider connection in the console.
2. The provider returns a temporary authorization code through the callback.
3. Secrets-service exchanges the code and stages the credential. The token stays inside credential custody.
4. The continuation verifies the callback, runs the identity probe, writes the audit fact, and activates the connection.
5. Later, an agent sends an HTTP request to the relay. The relay audits before dispatch, obtains a sealed credential reply, calls the provider, journals the result, and returns the provider response.

Connector-control and connection-audit never receive provider tokens. The relay and secrets-service are the only parts allowed to depend on token custody.

## Storage choice

The Rust code does not use EventStoreDB. It uses NATS JetStream through Rust traits and stores.

- JetStream streams hold durable event histories.
- JetStream KV buckets hold snapshots, projections, and idempotency state.
- NATS subjects carry service requests and sealed credential replies.

The code may call an abstraction an `event_store`, but that means a TrogonAI storage interface backed by JetStream in this system.

## Current implementation boundary

The host lifecycle and callback continuation hook are in PR #3996. The production composition root still needs to construct `NatsOnboardingContinuation` with the real secrets-service and identity-probe dependencies before the complete OAuth-to-relay flow can run in production.
