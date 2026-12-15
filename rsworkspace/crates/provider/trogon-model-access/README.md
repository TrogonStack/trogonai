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

This version supports administrator-managed static credentials. A future
personal OAuth connection should use the credential broker for grants,
refresh and rotation. Model Access should keep the reference and scope only.
