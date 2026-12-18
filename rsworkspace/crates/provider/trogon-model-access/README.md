# Model Access

An administrator makes a Bedrock connection available to a project. A signed-in
person can use it from an authorized Session without receiving the API key.
A deployment can also offer a personal OAuth account through Connections.

## Ownership

| Responsibility | Owner |
|---|---|
| Connection configuration, catalog binding, validation, activation, revocation and dispatch | Model Access |
| Approved key enrollment, protected material, scoped release and audit | Secrets service and its custody adapters |
| Personal account consent, owner, authorization generation and grant lifecycle | Connections |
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

## Serve local Responses clients

Configure the [standalone LLM Gateway](../trogon-provider-gateway/README.md#run-the-standalone-llm-gateway)
with `protocol = "responses"` in `[account]` and pin the exact model ID.
The release, owner permission and gateway grant must each allow
`POST /v1/responses` on the selected destination with the model SSE profile.
Use a separate grant for Messages. Omitting `protocol` selects Messages.

Post to `http://127.0.0.1:<port>/v1/responses` with the local Bearer
credential, `Content-Type: application/json` and `Accept: text/event-stream`.
Set `stream` to `true` and `model` to the configured ID. The gateway signs
the original JSON bytes. Omit query parameters, browser cookies and provider
headers. Read the stream to clean EOF to confirm relay completion.

The gateway sets `x-trogonai-upstream: 1` on verified provider replies to
native Responses requests. When the relay enables
[native finite replies](../../../../docs/reference/connector-http-transport.md#model-sse-profile),
inspect the HTTP status and content type before reading the body. A provider
can return a JSON error or a completed document even when you request a stream.
Treat the body as private. Gateway authorization and transport errors have no
upstream marker.

The Console also sends `x-trogonai-connection-sha256` to verify the selected
account before dispatch. The optional header contains the lowercase hex
SHA-256 digest of the operator settings `tenant_account`, `person`, `project`,
`connection`, decimal `revision` and `model`, in that order. Prefix each UTF-8 field with its
byte length as a big-endian 32-bit unsigned integer. The gateway checks this
header locally and excludes it from the signed upstream request.

## Serve local Messages clients

For a managed personal account without an agent Session, use
[the standalone LLM Gateway](../trogon-provider-gateway/README.md#run-the-standalone-llm-gateway).
Both hosts use the same [native Messages contract](#native-passthrough).

The trusted Session host can also serve a native client on IPv4 loopback.
First [enable personal OAuth](../trogon-provider-gateway/README.md#enable-personal-oauth)
with a Messages worker, the model SSE profile and permission for both
Messages paths. The Console RPC still returns one sealed answer. The
separate `serve-claude` command uses client-supplied provider credentials.

1. Bind a Tokio TCP listener to `127.0.0.1` and record its assigned port.
1. Generate 32 random bytes and encode them as unpadded base64url.
   Deliver the encoded bearer to the local client over a private channel.
   Keep it out of command lines and logs. The host needs only the SHA-256
   digest of the encoded ASCII string.
1. Construct `session_rpc::MessagesEndpoint::new(listener, caller, digest, expires)`
   with the approved person's tenant and identity and a future
   `std::time::Instant`. Start
   `SessionWorker::run_many_with_messages(workers, nats, endpoint, shutdown)`.
   All workers must belong to that person. The RPC and HTTP listener
   share each account's lease and allow one operation per account at a time.

### Native passthrough

`MessagesEndpoint::new` defaults to [native passthrough](../../../../docs/adr/0114-native-model-protocol-passthrough.md).
Send a POST to the listener's numeric address and port. Use the local
credential with the Bearer scheme, `Content-Type: application/json` and
`anthropic-version: 2023-06-01`. The relay can forward an approved
`anthropic-beta` list and the exact query `?beta=true`. Omit cookies,
browser origins and provider authentication headers. The broker supplies
upstream credentials. A local `HEAD /api/hello` returns 204.

With a single installed account, no selection headers are needed. With
multiple workers, send `x-trogon-project`, `x-trogon-connection` and
`x-trogon-revision` together. These identify the approved project, account
and current positive decimal revision. The endpoint never falls back to a
different account. Use the pinned model and a nonempty `messages` array.

- `POST /v1/messages` forwards the request body unchanged. Set `stream` to
  `true` for server-sent events. Omit it or use `false` for JSON.
- `POST /v1/messages/count_tokens` forwards the native count request to
  the same account. Omit `stream`.

For example, a native client can send a tool result along with its history.

```json
{
  "model": "claude-sonnet-4-6",
  "system": "Summarize the result.",
  "messages": [
    {"role": "user", "content": "Check the temperature."},
    {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "weather", "input": {}}]},
    {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "18 C"}]}
  ],
  "tools": [{"name": "weather", "description": "Read the temperature", "input_schema": {"type": "object"}}],
  "max_tokens": 512,
  "stream": true
}
```

The provider determines which features it supports. Successful JSON and SSE
payloads retain their original bytes, including tool events and usage.
The endpoint limits input to 256 KiB, finite replies to 512 KiB and streams
to 2 MiB. The relay deadline is at most 30 seconds. Shorter leases and
stricter route limits still apply. Provider error bodies stay private.

The Connector journal tracks delivery. A canonical nonzero UUID in
`Idempotency-Key` supplies a stable invocation identity within the grant
and operation. Without one, each request has a fresh identity. Native calls
do not create Session turns or store an answer for RPC replay. Read through
clean EOF even after `message_stop`. On interruption, avoid automatic retries
because the provider may already have processed the request.

### Opt into journaled Session turns

For applications that need the Harness to record the prompt and seal the
answer, call `endpoint.with_session_turns()` before installing the listener.
This preserves the previous text-only HTTP contract. Always supply the
project, connection and revision headers. Omit query and beta options.

For `/v1/messages/count_tokens`, send the pinned model and one user message.

```json
{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Hello"}]}
```

The response contains the provider's `input_tokens` count. Counting sends
the prompt to the provider without recording a Session turn. Both routes
accept up to 3 KiB of nonblank UTF-8 text as a string or a single text
block. Tools, system prompts, conversation history and media are unsupported.

For `/v1/messages`, set `Idempotency-Key` to a new canonical, lowercase,
nonzero UUID for each logical turn. Include the fixed Session output limit.

```json
{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"Hello"}],"stream":true,"max_tokens":4096}
```

Treat `content_block_delta` text as provisional. The opening usage counters
are placeholders. Read final usage from `message_delta` and accept the
answer only after `message_stop` confirms that the text matches the sealed
Session result. An error event or interrupted stream leaves the outcome
uncertain. Avoid automatic retries. Use the same turn ID and prompt with
`RunSessionTurn` to recover a sealed answer. Repeating a completed stream
returns HTTP 409. Invalid credentials return 401, a stale account revision
returns 403 and a busy account returns 429.

## Personal OAuth and credential refresh

[Enable personal OAuth](../trogon-provider-gateway/README.md#enable-personal-oauth)
for a reviewed provider that supports Responses or Messages. In Provider
Settings, the person chooses an account and approves access in the
browser. TrogonAI handles sign-in and refresh without a provider CLI.
The provider determines whether the grant permits model calls and which
plan pays for them.

```mermaid
sequenceDiagram
    actor Person
    participant Console
    participant Connections
    participant Broker
    participant Session
    participant Access as Model Access
    participant Relay as Connector relay
    participant Provider
    Person->>Console: Connect with OAuth
    Console->>Connections: StartConnect for the signed-in owner
    Connections-->>Console: Pinned authorization URL and state
    Console-->>Person: Redirect with browser binding
    Person->>Provider: Approve account access
    Provider-->>Console: Authorization callback
    Console->>Connections: Sealed callback and verified person
    Connections->>Broker: Exchange code and stage credentials
    Connections->>Connections: Verify account and commit authorization
    Console->>Connections: GetConnectionStatus
    Person->>Session: Send prompt via Console
    Session->>Access: RunSessionTurn with connection and revision
    Access->>Connections: Check active owner and Session grant
    Access->>Relay: Signed single-use request
    Relay->>Broker: Request scoped access credential
    alt PersonalProtocol::Responses
        Relay->>Provider: POST /v1/responses
    else PersonalProtocol::Messages
        Relay->>Provider: POST /v1/messages with signed API version
    end
    alt Model SSE binding
        Provider-->>Relay: Text events and terminal event
        Relay-->>Access: Provisional events as they arrive
        Relay-->>Access: End HTTP stream after durable receipt
    else Finite binding
        Provider-->>Relay: Complete text response
        Relay-->>Access: Assistant text and usage
    end
    Access->>Session: Record sealed completion
```

The [Connection reference](../../../../proto/trogonai/model_access/provider_management/v1alpha1/authentication.proto)
identifies a configuration. An active connection by itself cannot start a
Session or issue a grant. The Session host must already have an authorized
Ready attempt. The connection's owner must match the signed-in reader.
For several accounts, [install the workers together](../trogon-provider-gateway/README.md#serve-a-signed-in-session-from-the-host).
The host matches the selected project and connection to an approved plan
before recording a turn. Each account has its own lease and busy state.
Switching accounts selects a different Session for subsequent prompts.

The protocol fixes the signed path and request format. The binding
selects a finite JSON reply or a stream of server-sent events (SSE).
The guest receives text through the Harness and never sees OAuth tokens.
With SSE, it can consume text while the provider is still generating.
Model Access requires a valid terminal event for the pinned model, usage,
and a clean end to the relay's chunked response. The relay writes the
final HTTP chunk only after its journal confirms the upstream result.
Model Access rechecks the Session grant before sealing the completion.
A broken stream leaves an uncertain outcome. Never retry it automatically.

The relay defaults to a total deadline of 30 seconds and a 2 MiB response
limit. A shorter grant lifetime or stricter release limit can end a stream
earlier. The decoder also limits each event to 512 KiB and the entire
stream to 2 MiB. The Console returns only the sealed result.

The plan pins the account fingerprint, authorization generation, stable
credential binding and approved destination through a digest. Refreshing
tokens behind the same reference preserves that digest. Reconnecting
changes the authorization generation and requires a new plan and grant.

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
