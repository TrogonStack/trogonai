# Model Access

An administrator makes a Bedrock connection available to a project. A signed-in
person can use it from an authorized Session without receiving the API key.

## Ownership

| Responsibility | Owner |
|---|---|
| Connection configuration, catalog binding, validation, activation, revocation and dispatch | Model Access |
| Approved key enrollment, protected material, scoped release and audit | Secrets service and its custody adapters |
| User identity and the signed-in operation requested | Console relay |
| Ready attempt, approved plan, host lease and durable conversation | Session owner and Harness host |
| Receiving webhooks and other inbound source events | [Ingress gateway](../../platform/trogon-gateway/README.md) |

The [Model Access contracts](../../../../proto/trogonai/model_access) define
provider behavior. The existing `trogon-provider-gateway` binary supplies the
operator and Console adapters. It depends on this library. The ingress
gateway can be absent throughout the flow. Never model an outbound provider
as an ingress source or share gateway credential history with Model Access.

Two existing names can cause confusion. The `GatewayAuthentication` message
describes how to call an upstream model proxy. The Harness
`HostProviderBackend` interface lives in `trogonai-harness-gateway` and lets
the Wasm guest request a completion from its host. Both are independent of
webhook ingress.

## One Bedrock request

```mermaid
sequenceDiagram
    participant Admin
    participant Custody as Secrets service
    participant Access as Model Access
    participant Host as Ready Session host
    participant Bedrock
    Admin->>Custody: Approve project, endpoint and key reference
    Custody->>Custody: ProviderCredentialWriteRequested
    Custody->>Custody: Create once in OpenBao and confirm version
    Custody->>Custody: ProviderCredentialActivated
    Custody-->>Access: Publish reference and scope to inventory
    Admin->>Access: Register connection
    Access->>Access: ProviderConnectionRegistered
    Access->>Custody: Request scoped release for validation
    Access->>Bedrock: Validate Nova Micro through Converse
    Access->>Access: Record validation receipt
    Admin->>Access: Activate using receipt and expected revision
    Access->>Access: ProviderConnectionActivated
    Host->>Access: Authorized turn with pinned connection
    Access->>Custody: Require the validated version
    Access->>Bedrock: Dispatch once
    Bedrock-->>Host: Assistant text through Model Access
    Host->>Host: Record sealed completion
```

The custody writer records the two credential events in
`MODEL_ACCESS_CREDENTIALS` on
`model-access.events.credentials.<base64url-owner>.<credential-id>`.
The identifier binds tenant, project, provider, endpoint and opaque reference.
Only identifiers and the confirmed version enter history. A pending write
cannot release a key. An uncertain write requires recovery, and another
submission cannot overwrite it. Inventory publication can be retried for a
confirmed activation.

Connection events use a separate stream. Registering a connection references
existing custody. Activation permits selection of the validated binding.
Each Session still needs independent approval. A change to the stored version
blocks the pinned release. `ProviderConnectionRevoked` stops further use of
that connection while leaving the credential available to other authorized
bindings. An uncertain provider response must never trigger an automatic resend.

## Running the flow

Follow the [Amazon Bedrock setup](../trogon-provider-gateway/README.md#set-up-amazon-bedrock-in-provider-settings)
and [Session host setup](../trogon-provider-gateway/README.md#serve-a-signed-in-session-from-the-host).
The local integration suite uses a loopback provider. Hosted acceptance needs
the deployed Console, a signed-in person, approved custody and a Ready host
that records a real Bedrock completion and denies an unauthorized caller.

## Personal OAuth and credential refresh

Provider Settings currently admits administrator-managed static credentials.
A personal OAuth grant belongs to Connections. The authoring contract can
[pin a Connection reference](../../../../proto/trogonai/model_access/provider_management/v1alpha1/authentication.proto).
That reference identifies a configuration. Using it requires an authorized
Session grant and a trusted executor with the matching destination and scope.
The Model Access runtime does not yet admit personal OAuth connections.

For an admitted stored OAuth grant, the [credential broker](../../credential/trogon-secrets-service/src/broker_material/dispatch/refresh_manager.rs)
coordinates refreshes inside the secrets service. Suppose two authorized
requests find the same access token expired.

1. One request drives the refresh. Custody records
   `CredentialRefreshDispatched` before contacting the provider. It seals
   the replacement token set, writes it with compare-and-set and records
   `CredentialRefreshCommitted`.
1. A concurrent waiter on that broker receives the committed generation
   number. Each request rechecks its own binding, key policy and recipient
   before custody seals the access credential to that recipient.
1. If the provider returns `invalid_grant`, custody records
   `CredentialRefreshRejected` and `CredentialInvalidated`. The owner needs
   to reconnect. If the outcome is uncertain, recovery checks durable
   evidence. A waiter never retries the provider call on the sender's behalf.

The on-demand limit is eight refreshes per provider app per broker replica.
A tenant can use up to four slots on a shared platform app. A rate limit
pauses new refreshes for that app for the provider's retry interval, or
30 seconds without a positive interval. Requests over budget receive a
temporary failure. The [credential journal](../../credential/trogon-secrets-service/src/broker_credential_history)
coordinates writes across replicas. Capacity and cooldowns are local to
each running broker.

Refresh tokens stay in custody. Console, the Wasm guest and Model Access
events never need them. The webhook ingress gateway has no role in refresh.
