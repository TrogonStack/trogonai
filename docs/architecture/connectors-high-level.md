# Connector platform high-level architecture

This diagram shows the outbound Connector path. Inbound provider webhooks are handled by the gateway and are outside this flow.

The order is easiest to read in these two timelines. The first timeline runs once when a connection is created. The second runs every time an agent uses that connection.

```mermaid
sequenceDiagram
    autonumber
    actor User
    participant Console
    participant Control as Connector control
    participant Provider as Slack, GitHub, Linear, ...
    participant Secrets as Secrets-service
    participant Probe as Identity-probe continuation
    participant Audit as Connection audit
    participant State as Connection state

    User->>Console: Approve a provider connection
    Console->>Control: Start OAuth consent
    Control-->>User: Redirect to provider
    User->>Provider: Approve access
    Provider-->>Control: Temporary authorization code
    Control->>Secrets: Exchange code and stage credential
    Note over Secrets: Token stays inside secrets-service
    Secrets-->>Control: Staging accepted
    Control->>Probe: Continue setup for the staged callback
    Probe->>Secrets: Read staged credential through custody
    Probe->>Audit: Write onboarding audit acceptance
    Probe->>Provider: Call provider identity endpoint
    Provider-->>Probe: Identity result
    Probe->>Audit: Record probe outcome
    Probe->>State: Activate connection or record failure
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
