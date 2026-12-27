# Outbound Connectors, explained one level at a time

This document is for someone starting with no Connector background. It covers
outbound connections, where an agent acts through a user's provider account.
Inbound webhooks under
`rsworkspace/crates/platform/trogon-gateway/src/source/` are a different feature.

## Level 1: the problem this feature solves

The Connector feature (lets an agent use a provider account through TrogonAI)
lets Bob ask an agent to do something in Slack without giving the agent Bob's
Slack token. TrogonAI stores and uses the token in trusted services, checks that
the connection is allowed, and sends the provider request through a relay
(the service that forwards approved agent requests). Every important action is
recorded in an audit (a durable record of who did what and when). The design is
being built so Slack, GitHub, Linear, and later providers are descriptions and
data, instead of a new Rust implementation for every provider.

## Level 2: vocabulary

| Name | What it does | Why it exists |
| --- | --- | --- |
| Connector | An outbound provider connection used by an agent. | Gives agents a controlled way to act for a user. |
| Crate | A Rust package that groups code with one public responsibility. | Keeps token custody, control, relay, probing, and audit boundaries separate. |
| Provider | The outside system, such as Slack, GitHub, or Linear. | Receives the final API request. |
| API | A program interface that accepts structured requests and returns structured responses. | Gives TrogonAI a defined way to call a provider. |
| HTTP | The request protocol used by the relay and most provider APIs. | Carries the method, URL, headers, and body of a provider call. |
| JSON | A text format used by provider APIs for structured data. | Carries provider requests and responses without provider-specific Rust code. |
| Provider account | The provider identity Bob approved. | Keeps one person's Slack identity separate from another person's identity. |
| OAuth | The provider sign-in protocol used to grant access. | Lets Bob approve access without giving TrogonAI his provider password. |
| Authorization code | A short-lived code returned after Bob approves OAuth. | Is exchanged server-to-server for tokens and is unsafe to reuse. |
| Access token | The temporary credential accepted by a provider API. | Authorizes one provider request. |
| Refresh token | A longer-lived credential used to obtain a new access token. | Keeps a connection working after an access token expires. |
| Token custody | The rule and service boundary that keeps token material controlled. | Prevents control APIs and agents from receiving raw tokens. |
| `trogon-secrets-service` | The Rust crate and binary that exchange, store, refresh, and release credentials. | Keeps token custody in one trusted service. |
| `trogon-connector-control` | The Rust crate that owns consent, connection state, grants, and callback handling. | Makes authorization decisions without reading provider tokens. |
| `trogon-connector-relay` | The Rust crate and binary that accepts an agent HTTP request and calls the provider. | Gives agents one controlled HTTP entry point. |
| `trogon-identity-probe-executor` | The trusted Rust worker that makes one reviewed identity request during setup. | Confirms which provider account the token belongs to. |
| `trogon-connection-audit` | The Rust crate that reads and verifies connection audit facts. | Makes sensitive actions traceable and reviewable. |
| NATS | The message system used for service requests and replies. | Keeps services separated while allowing controlled communication. |
| JetStream | NATS's durable stream and key-value storage feature. | Keeps attempts, connections, audit facts, and worker messages after restarts. |
| Consent | Bob's explicit approval to connect a provider account. | Establishes the human intent behind a connection. |
| PKCE | An OAuth protection that binds the callback to the original browser request. | Stops an intercepted authorization code from being attached to another request. |
| Callback handoff | The sealed message carrying the provider callback from the gateway to control. | Keeps the browser callback separate from token custody. |
| Staged credential | A token kept temporarily while identity setup is still running. | Allows recovery before the connection becomes active. |
| Durable continuation | A JetStream worker message that can be retried after a crash. | Prevents a successful OAuth callback from being lost. |
| Identity probe | One provider API call that returns the account identity. | Binds the token to the connection's provider account. |
| ConnectorRelease | An immutable provider definition selected by an identifier and digest. | Makes endpoint, scope, host, and policy changes reviewable and reproducible. |
| SHA-256 | A one-way algorithm that creates a fixed-length fingerprint of bytes. | Lets a digest describe exact configuration content. |
| Digest | The SHA-256 fingerprint of exact configuration bytes. | Detects a changed provider definition or connection configuration. |
| Response policy | Rules for which provider response fields may be returned. | Prevents sensitive provider fields from reaching an agent. |
| Grant | A durable permission saying which caller may use which connection. | Stops an agent from using another project or person's connection. |
| Sealed reply | A response encrypted for the trusted caller's key. | Lets a service receive a credential result without exposing it to other services. |
| Relay journal | Durable records of completed relay requests. | Supports recovery and later audit correlation. |
| Project-owned connection | A connection owned by a TrogonAI project rather than one person. | Matches phase-one Connector ownership in ADR 0093 (architecture decision record 0093). |
| ADR | An architecture decision record that explains a durable design choice. | Keeps implementation and rollout decisions reviewable. |
| `NatsOnboardingContinuationWorker` | The durable worker type in `trogon-identity-probe-executor`. | Resumes staged OAuth setup and starts the identity probe. |
| `ConnectorHost` | The lifecycle host in `trogon-connector-control`. | Starts the control API and callback handoff under one shutdown boundary. |
| `StagePromotionContextSource` | The secrets-service port that supplies verified staged-to-live promotion context. | Prevents a staged token from being promoted to the wrong project or connection. |

## Level 3: main pieces

```mermaid
flowchart LR
    User["User: approves a provider connection"]
    Console["Console gateway: starts OAuth and receives the browser callback"]
    Control["trogon-connector-control: checks consent, state, grants, and connection history"]
    Secrets["trogon-secrets-service: exchanges, stores, refreshes, and releases token material"]
    Nats["NATS JetStream: stores durable facts and delivers retryable work"]
    Worker["trogon-identity-probe-executor worker: resumes staged onboarding"]
    Probe["trogon-identity-probe-executor probe: makes one reviewed identity call"]
    Relay["trogon-connector-relay: accepts an agent request and forwards approved HTTP"]
    Audit["trogon-connection-audit: verifies durable connection audit facts"]
    Provider["Provider API: Slack, GitHub, Linear, or another outside service"]
    Agent["Agent: requests an operation without seeing the token"]

    User --> Console
    Console -->|sealed callback handoff| Control
    Control -->|exchange and stage request| Secrets
    Control -->|attempt and staging facts| Nats
    Nats --> Worker
    Worker --> Probe
    Probe -->|sealed staged credential| Secrets
    Probe -->|reviewed identity request| Provider
    Probe -->|activation and result facts| Nats
    Agent --> Relay
    Relay -->|audit before dispatch| Audit
    Relay -->|sealed credential request| Secrets
    Relay -->|generic provider HTTP| Provider
    Relay -->|journal and audit facts| Nats
```

## Level 4: one concrete example, an agent calls Slack

This example assumes Bob already completed setup and the connection is active.
The agent sends `GET /users/@me` through the relay. The relay uses the stored
connection grant (the durable permission for this caller and connection), asks
secrets-service (the token custody service) for a sealed reply (an encrypted
credential response), calls Slack, journals the result, and returns only the
approved response fields.

```mermaid
sequenceDiagram
    participant Agent as Agent: sends a tool request
    participant Relay as trogon-connector-relay: checks and forwards HTTP
    participant Audit as trogon-connection-audit: records acceptance
    participant Secrets as trogon-secrets-service: releases a sealed token
    participant Slack as Slack API: returns the provider response
    participant NATS as NATS JetStream: stores audit and journal facts

    Agent->>Relay: signed request for GET /users/@me
    Relay->>NATS: read grant and ConnectorRelease digest
    Relay->>Audit: append acceptance before dispatch
    Audit->>NATS: store accepted audit fact
    Relay->>Secrets: request token for the exact grant
    Secrets-->>Relay: sealed access token reply
    Relay->>Slack: GET /users/@me with token in trusted memory
    Slack-->>Relay: JSON identity response
    Relay->>NATS: append relay journal and completed audit facts
    Relay-->>Agent: filtered Slack response, without token
```

The code path is organized as follows.

1. `trogon-connector-relay/src/execution/http_startup/production.rs` (the
   production relay startup) builds the listener, signed-request admission,
   journal, broker client, and generic HTTP egress. The request carries a
   connection reference, caller identity, method, URL, and body. It must not
   carry a provider token.
2. `trogon-connector-relay/src/execution/protected_audit.rs` (the relay's
   audit adapter) writes the acceptance fact before provider dispatch. The fact
   contains the caller, connection, release, policy, and correlation identifiers.
3. The relay's broker client asks `trogon-secrets-service` (the token custody
   service) for the credential matching that grant. The reply is sealed to the
   relay's key and contains no token in the audit path.
4. `trogon-connector-relay/src/execution/http_transport.rs` (the generic HTTP
   transport) sends the approved method, URL, headers, and body to Slack. Host
   admission comes from the selected `ConnectorRelease` (the immutable provider
   definition), not from a Linear-only branch.
5. `trogon-connector-relay/src/execution/journaled_http.rs` (the durable HTTP
   journal wrapper) records the provider result and correlation data in NATS
   JetStream (the durable NATS storage feature).
6. The relay applies the selected `ResponsePolicy` (the rule that filters the
   provider response) before returning data to the agent. The token is never
   returned to the agent, control, or connection audit.

During setup, the callback path is similar but starts in
`trogon-provider-gateway` (the browser-facing gateway). Its callback edge sends
only the verified session binding and authorization code to
`ConnectorHost` (the control lifecycle host). `ConsentRuntime` (the control
composition of attempt and connection histories) claims the OAuth attempt,
then asks secrets-service to exchange and stage the credential. The durable
`NatsOnboardingContinuationWorker` (the retryable setup worker) later starts
the identity probe. That trusted probe opens a sealed short-lived bearer in
zeroized memory for its one reviewed provider call, then drops it. The probe
does not send the bearer to control, audit, or the agent.

## Level 5: key design decisions and work plan

### Why these boundaries exist

1. **Token custody is isolated.** `trogon-secrets-service` (the service that
   owns token material) is the only place that exchanges and stores provider
   credentials. `trogon-connector-control` (the control plane) and
   `trogon-connection-audit` (the audit reader) never depend on that crate and
   never receive a raw token. The trusted identity probe and relay may briefly
   open sealed credentials for their single provider call.
2. **The audit happens before dispatch.** An audit acceptance (a durable record
   that a request was allowed) must exist before a provider call. If the audit
   write fails, the provider call does not happen.
3. **OAuth setup is durable.** A staged credential (a temporary setup token)
   and continuation item (retryable setup work) survive a callback process
   restart. A callback that succeeds but crashes before the probe can be
   resumed by another worker.
4. **Provider definitions are immutable.** A `ConnectorRelease` (a pinned
   provider definition) gets a new digest when an endpoint, scope, host, or
   response policy changes. Bob's existing connection keeps its old release
   until reconnect or explicit upgrade.
5. **NATS JetStream is the store.** NATS JetStream (durable NATS streams and
   key-value buckets) stores facts, projections, idempotency records, and work.
   The code does not use EventStoreDB (a separate database product).

### Alternatives rejected

| Alternative | Why it was rejected |
| --- | --- |
| Give the token to `trogon-connector-control` | Control would become a token-handling service and violate the crate split. |
| Let the agent call Slack directly | The agent could bypass grant checks, audit-before-dispatch, response filtering, and token custody. |
| Change Bob's release immediately when Slack's token URL changes | A running connection could silently switch behavior and use a URL that was not part of Bob's approved setup. |
| Keep changing provider behavior behind the old digest | The digest would stop describing the behavior that actually ran. |
| Treat missing authority data as empty or active | Empty data would make every request fail unpredictably. Active defaults would create an authorization bypass. |
| Reuse the existing personal provider-settings screen | That screen manages language-model access and is unrelated to project-owned Connector connections. |
| Reuse the existing person-owned OAuth route for project ownership | It hardcodes `Owner::Person` and its browser proof, so it does not enforce ADR 0093 (architecture decision record 0093) project ownership. |
| Add Slack and GitHub as JSON only | The current runtime still has Linear-specific identity-field and response-policy assumptions. GitHub App installation is also a separate ADR 0097 (architecture decision record 0097) flow. |

### Work status and PR-sized steps

| Step | Main crates | Status |
| --- | --- | --- |
| Generic reviewed relay policies and HTTP identity profiles | `trogon-connector-relay`, `trogon-identity-probe-executor` | PRs #3167 and #3342, refreshed onto current main |
| Onboarding audit acceptance before identity dispatch | `trogon-connection-audit`, `trogon-connector-control`, `trogon-identity-probe-executor` | PR #3348, refreshed onto current main |
| Protected stage timestamp and callback continuation | `trogon-secrets-service`, `trogon-connector-control`, `trogon-identity-probe-executor` | PRs #3864, #3866, and #3867, refreshed onto current main |
| Connector control host lifecycle | `trogon-connector-control` | PR #3996, refreshed onto current main |
| Durable staged-OAuth continuation | `trogon-identity-probe-executor`, `trogon-connector-control` | PR #4060, refreshed on top of #3996 |

The remaining production work is split into these PR-sized steps.

1. **Authority adapters.** Add production `TenantReader` (reads live tenant
   facts), `PrincipalReader` (reads live principal facts), and `ProjectReader`
   (reads live project facts), plus a production `StagePromotionContextSource`
   (verifies staged-to-live promotion context). They must fail closed when their
   source is stale or unavailable.
2. **Production composition.** Add the real startup composition for
   `ConnectorHost`, `ConsentRuntime`, `NatsOnboardingContinuation`, and
   `NatsOnboardingContinuationWorker` (the four runtime objects that connect
   control, custody, callback, and identity work). Start them with real NATS
   routes, callback keys, custody clients, and shutdown handling.
3. **Local end-to-end QA.** Run the real local processes through consent,
   callback, code exchange, staging, continuation, identity probe, activation,
   relay request, provider response, and audit verification. Assert that tokens
   never appear in control, audit, agent output, logs, errors, or test output.
4. **Project-owned Connector UI and API bridge.** Add project connect,
   reconnect, status, and disconnect routes and a dedicated Console feature.
   Do not extend the LLM provider settings screen.
5. **Provider data and runtime generalization.** Make identity fields and
   response policies data-driven by release id and digest. Add Slack first, then
   GitHub OAuth where its identity shape fits. Handle GitHub App installation as
   its own flow under ADR 0097 (architecture decision record 0097).
6. **Disconnect cleanup.** Add a durable offboarding worker that revokes the
   provider credential, records a settled result or cleanup debt, destroys
   material only after the revoke outcome, and reports status without exposing
   tokens.
7. **MCP and file import.** Wire MCP (the tool protocol exposed through the
   relay) into relay startup with audit-before-acquire. Replace the file-import
   fake fetcher with a bounded production fetcher that preserves size, digest,
   media-type, redirect, timeout, and retry checks.

