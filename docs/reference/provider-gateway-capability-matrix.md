# Provider gateway capability matrix

This page records runtime capability for the provider gateway. It is separate
from [provider settings combinations](./provider-management-combinations.md),
which verifies authoring shape, protobuf presence and binary roundtrips. A
schema alternative or an enum value does not establish an executable provider
driver.

The matrix is an implementation work queue. A row is complete only when the
gateway has a typed driver, fail-closed admission for unsupported input,
focused contract tests, process-level evidence and hosted provider evidence
where the row uses a real external provider.

## Status labels

| Status | Meaning |
| --- | --- |
| `MVP runtime` | The current source has an executable managed route for the stated scope. The scope may still be limited to one endpoint, region or model. |
| `Partial` | One runtime boundary exists, but another admission or deployment boundary still refuses the capability. |
| `Separate runtime` | A personal OAuth or session path exists outside managed provider connections. It does not count as managed credential support. |
| `Authoring only` | The protobufs and validation accept the choice for configuration or capability negotiation. Managed activation does not execute it. |
| `Not implemented` | The choice is named by the contract, but no managed driver or release path exists. |
| `Not applicable` | The vocabulary names the choice, but the repository has no approved endpoint, model, request/response or credential contract that can define a safe managed route. The route is explicitly refused. |
| `Pending evidence` | Source or local fixtures exist, but process, hosted or real-provider acceptance is not established. |

## Current managed rows

Each row binds one provider, protocol, endpoint, model catalog scope,
authentication method and authorization scheme. Combinations absent from this
table are refused until they receive their own driver and evidence.

| Provider | Protocol | Endpoint, region and model scope | Authentication | Authorization | Status | Evidence boundary |
| --- | --- | --- | --- | --- | --- | --- |
| OpenAI | Responses | `https://api.openai.com/v1`, reviewed catalog pin | Stored credential | Bearer token | `MVP runtime` | Typed release, validation, activation, local streaming and the [local key custody checks](#key-custody-evidence). Hosted provider acceptance remains open |
| OpenAI | Chat Completions | `https://api.openai.com/v1`, reviewed catalog pin | Stored credential | Bearer token | `MVP runtime` | Typed release, validation, activation, output-limit selection, SSE and usage validation, and the [local managed Session grant lifecycle](#managed-session-grant-evidence). Hosted provider acceptance and broader Chat Completions features remain open |
| Anthropic | Messages | `https://api.anthropic.com`, reviewed catalog pin | Stored credential | `x-api-key` | `MVP runtime` | Typed release, validation, activation, required version header, streaming dispatch and the [local managed Session grant lifecycle](#managed-session-grant-evidence). Hosted provider acceptance and broader Messages features remain open |
| Google Gemini | Gemini `generateContent` | `https://generativelanguage.googleapis.com/v1beta`, reviewed catalog pin | Stored credential | `x-goog-api-key` | `MVP runtime` | Typed release, validation, activation, bounded request/response decoding and the [local managed Session grant lifecycle](#managed-session-grant-evidence). Hosted provider acceptance remains open |
| Google Vertex | Google `generateContent` | `https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google`, `us-central1`, `gemini-2.5-flash` | Stored credential | Bearer token | `MVP runtime` | Typed release, validation, activation, finite JSON request/response decoding and the [local managed Session grant lifecycle](#managed-session-grant-evidence). Workload-identity enrollment and hosted provider acceptance remain open |
| Bedrock | Converse | `https://bedrock-runtime.us-east-1.amazonaws.com`, `us-east-1`, Nova Micro, Nova Lite or Nova Pro (`amazon.nova-{micro,lite,pro}-v1:0`) | Stored credential | Bearer token | `MVP runtime` | Typed release, validation, activation, finite response decoding and the [local managed Session grant lifecycle](#managed-session-grant-evidence). Hosted provider acceptance remains open |
| Bedrock | `InvokeModel` | `https://bedrock-runtime.us-east-1.amazonaws.com`, `us-east-1`, Nova Micro, Nova Lite or Nova Pro (`amazon.nova-{micro,lite,pro}-v1:0`) with the Nova `messages-v1` body | Stored credential (Bedrock API key) | Bearer token | `MVP runtime` | Typed release, validation, activation, finite response decoding and the [local managed Session grant lifecycle](#managed-session-grant-evidence). Hosted provider acceptance remains open |

The two Bedrock rows do not share approvals, validation receipts, drivers or
grants.

### Managed Session grant evidence

OpenAI Chat Completions, Anthropic Messages, Gemini `generateContent`, Google
Vertex `generateContent`, Bedrock Converse and Bedrock `InvokeModel` run the
same managed Session scenario. It
uses a real JetStream server, the credential release service with an in-memory
secret store and a local TLS server in place of the provider. It runs in one
test process. It is not evidence for OpenBao, a deployed gateway or a hosted
provider.

| Behavior | Proven for each of these rows |
| --- | --- |
| Plan admission | Session creation and Ready accept the protocol only when the independent plan owner approves the same route and model. Google `rawPredict` and an unspecified protocol are refused even when the owner approves them. An unknown protocol value fails plan decoding |
| Route admission | An active connection admits only its own protocol, its own pinned model and the reviewed provider URI. A model name the driver does not accept is refused even when the connection allows it |
| Request admission | A signed body for another row, another model, other text or an unrecorded invocation is refused before custody is asked for the key, and does not consume the invocation |
| Dispatch | The key is sent once, in the row's own header. A complete reply is recorded once in the Session, and a lost or interrupted reply is never sent to the provider again |
| Grant renewal | An expired grant stays expired. A new grant continues the recorded invocation, refuses the old proof and cannot dispatch an invocation that was already claimed |
| Grant withdrawal | Withdrawing the model approval or the launch approval ends the grant, and approving again does not revive it. Revoking one grant leaves another valid grant usable |
| Disconnect | Revoking the connection refuses issued and new grants before custody is asked for the key and before the invocation is claimed |
| Disconnect during a reply | A reply still arriving when the connection is revoked is not sealed or recorded in the Session. The caller gets an uncertain outcome, and a retry neither returns the reply nor calls the provider again |
| Revoked binding | A route whose binding is revoked or draining is refused while its connection is still active |

The connection history has no command that revokes a binding on its own.
Disconnect revokes the connection and its bindings together. The binding check
is proven against constructed state, not against a recorded event.

A disconnect does not close the provider call that is already open. Text deltas
stay provisional and can still reach the host until the reply ends. Model Access
then rechecks the connection before it seals the reply. OpenAI Responses has the
same disconnect evidence as the rows above.

### Key custody evidence

The same scenario, including OpenAI Responses, asks the credential release
service for the pinned key directly. These refusals therefore do not depend on
route admission.

| Behavior | Proven for every reviewed row |
| --- | --- |
| Unauthorized release | Custody denies another tenant, another host, any other scheme's header and a workload without a release policy. A dispatch from that workload never contacts the provider and leaves the invocation spent |
| Expiry | A released key cannot be sent once its hold ends, and a release that arrives after its limit is refused |
| Rotation | After the key is replaced, custody denies the validated version, the new version and an unversioned request, for inference and for validation. The dispatch never contacts the provider and leaves the invocation spent |

A second test enrolls a key for each reviewed endpoint in a real OpenBao
container under the reviewed writer and reader policies. The writer cannot
replace a key. After an operator replaces the key, the release core denies every
version, and after an operator deletes it, the release core records a
version-unreadable denial for that key. This test calls the release core
directly, without NATS transport, a Session or a provider.

Rotation is fenced, not supported. The enrollment history records only the
first version of a key, so a replacement is never released. To recover, an
operator enrolls a new key under a new reference and activates a new connection.
[ADR 0032](../adr/0032-model-route-and-credential-binding.md) requires validated
rotation behind the same reference, and that does not exist yet.

The tests are in
`rsworkspace/crates/session/trogon-session-plan/tests/support/managed_tests.rs`,
`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/validation/session/tests.rs`
and
`rsworkspace/crates/credential/trogon-secrets-service/src/provider_key/tests/openbao_tests.rs`.

### Static release process evidence

A process test runs the `trogon-secrets-service` binary for the stored keys of
OpenAI, Bedrock `us-east-1`, Anthropic Messages and Gemini. It uses a real
JetStream server, OpenBao KV under the checked-in custody writer, login and
release-read policies, and the release policies that `provider-key policy`
prints.

For each of those keys, including the reviewed Google Vertex bearer route, the service releases to `model-access` and
`model-validator`, refuses another header, host or runtime service, releases
again after a restart, and refuses a deleted or replaced KV version. Releases
are audited and neither the audit records nor the service log carries a key.

Enrollment runs in the test process because `provider-key enroll` requires TLS.
The test activates no provider connection, runs no gateway, calls no provider
and uses no Transit, restore fence or OAuth provider. The test is in
`rsworkspace/crates/credential/trogon-secrets-service/tests/static_release_process.rs`.

### Open decision: the next Bedrock model or region

Nova Micro, Nova Lite and Nova Pro in `us-east-1` are the reviewed Bedrock
models. Every other value is refused until an owner makes the choice below.

| Choice | What the current contracts already cover | What the owner has to decide and what then changes |
| --- | --- | --- |
| Another model in `us-east-1` | Same host, custody endpoint policy and bearer key. The reviewed Nova model set shares the Converse and `messages-v1` request and response shapes | Which additional model ID, its catalog pin and its spend. `InvokeModel` still needs a separate body schema when a model family does not use Nova `messages-v1` |
| Another region | Nothing. The custody inventory, validator endpoint and egress policy name `us-east-1` | Which region and data residency rule. Needs a new enrolled endpoint, release policy, validator endpoint and probe evidence. An API key does not carry over between regions for short-term keys |

### Bedrock combinations that are refused

| Combination | Status | Reason |
| --- | --- | --- |
| `InvokeModel` or Converse with another region, endpoint host, inference profile or model ID | Refused | No reviewed catalog pin, egress policy or body schema. `InvokeModel` bodies differ between model families |
| Bedrock with `x-api-key`, `x-goog-api-key`, HEC or Cloudflare AI Gateway | Not applicable, refused | The Bedrock runtime API key is a bearer token |
| Bedrock workload identity, federation or AWS access keys with SigV4 | `Not implemented`, refused | [ADR 0032](../adr/0032-model-route-and-credential-binding.md) makes workload identity the default. It needs a deployment-attested identity, role assumption and request signing, none of which exist |
| `InvokeModelWithResponseStream` and `ConverseStream` | `Not implemented`, refused | No AWS event stream decoder. No `ProviderProtocol` value separates streaming from finite calls |
| The operator `model-request` command with either Bedrock API | Refused | The command serves streaming routes only. The managed Session is the only typed dispatch path for Bedrock |

The current managed implementation accepts stored API keys with bearer
authorization for OpenAI Responses, OpenAI Chat Completions, Google Vertex
`generateContent`, Bedrock Converse and Bedrock `InvokeModel`, `x-api-key` for
the reviewed Anthropic Messages route and `x-goog-api-key` for the reviewed
Gemini route. Provider-specific compatibility
beyond those rows, process acceptance and hosted provider evidence remain open.
The bearer path
requires managed access scope and injects an `Authorization: Bearer` header
through `stored_api_key`, `CredentialPresentation` and `authorize_for` in
`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/credential_release.rs`.
Managed route dispatch currently accepts OpenAI Responses, OpenAI Chat
Completions, Bedrock Converse, Bedrock `InvokeModel`, the reviewed Anthropic
Messages route, the reviewed public Gemini `generateContent` route and the
reviewed Google Vertex `generateContent` route in
`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/validation/session.rs:445-523`.

## Authentication methods

| Authentication method | Current status | Current runtime scope | Work required |
| --- | --- | --- | --- |
| Stored credential | `MVP runtime` | Stored API keys with bearer authorization for OpenAI Responses, OpenAI Chat Completions, Google Vertex `generateContent`, Bedrock Converse and Bedrock `InvokeModel`, `x-api-key` for Anthropic Messages and `x-goog-api-key` for Gemini `generateContent` | Add the remaining authorization schemes, provider drivers, rotation and revocation evidence |
| Subscription | `Authoring only` | Provider-management authoring preserves a client-owned subscription choice. No credential binding can express it | Add a binding contract and an ingress for the client credential, then define provider-specific subscription identity and refresh ownership without platform-token fallback |
| Passthrough | `Authoring only` | A gateway-only binding can record it. Managed execution [refuses it by name](#refused-binding-authentication) | Add an ingress that authenticates the caller and accepts its provider credential, forward only the permitted credential and prove omission, mismatch and revocation behavior |
| No authentication | `Authoring only` | A binding can record it for a deployment-local endpoint or a gateway-only connection. Managed execution [refuses both by name](#refused-binding-authentication) | Resolve `endpoint_id` through deployment authority, review a provider and protocol for that endpoint, add a validation probe and receipt, then prove egress and no-injection behavior |
| Federation | `Authoring only` | Federation configuration can be authored, including provider-specific setup data | Select supported federation profiles, implement token exchange or signing and prove audience, region, rotation and custody rules |
| Managed OAuth 2.0 | `Authoring only` | Connection references and presentations are represented for authoring | Implement typed delegated binding, live authorization-generation checks, consent, token-set custody, refresh, disconnect and model-route activation |

The [provider authentication contract](../architecture/provider-authentication.md)
explicitly says these authoring choices do not implement OAuth sign-in, refresh
or model-route activation.
Personal OpenAI Responses and Anthropic Messages OAuth flows remain separate
runtime paths and do not change the managed status above.

### Refused binding authentication

A managed driver executes one credential binding authentication, a stored API
key. Every other binding the contract can record is refused with its own
`RefusedAuthenticationError` reason: deployment-local no-credential, and gateway
configured key, override key, passthrough and no-authentication. Operator
registration refuses these before reading a custody record, and credential
release refuses them before asking for a key, so none of them can be served with
a platform-held key. The signed-in registration RPC builds only stored-key
bindings.

The rule is in
`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/authentication.rs`.

## Authorization schemes

| Authorization scheme | Current status | Current managed use | Work required |
| --- | --- | --- | --- |
| Bearer token | `MVP runtime` | Stored API key release for OpenAI Responses, OpenAI Chat Completions, Google Vertex `generateContent`, Bedrock Converse and Bedrock `InvokeModel` | Generalize to every applicable auth method and protocol, then add rotation, revocation and hosted evidence |
| `x-api-key` | `MVP runtime` | Anthropic Messages uses a sensitive `x-api-key` release, reviewed static enrollment policy and managed route admission | Add process and hosted lifecycle evidence, then extend to other compatible providers |
| `x-goog-api-key` | `MVP runtime` | Gemini `generateContent` uses a sensitive `x-goog-api-key` release, reviewed static enrollment policy and managed route admission | Add process and hosted lifecycle evidence. Google `generateContent` and `rawPredict` remain refused until their provider compatibility is approved |
| HEC token | `Not applicable`, refused | None. HEC ingests event envelopes or raw telemetry and has no model protocol, model catalog or Session response contract. Credential release and managed model admission refuse it | Keep HEC in a separate event-ingestion integration. Do not add it to the managed model matrix without a distinct product contract |
| Cloudflare AI Gateway | `Not implemented`, refused | None. Credential release, validation, Session admission and the gateway operator command refuse it | Add a binding that names both secrets, then endpoint policy, custody, driver and evidence as listed under [Cloudflare AI Gateway boundary](#cloudflare-ai-gateway-boundary) |

The authorization enum in
`proto/trogonai/model_access/provider_connections/v1alpha1/protocol.proto:29-39`
is explicitly descriptive until a driver defines wire spelling, precedence and
protocol compatibility.

The typed release layer currently covers these exact wire presentations. Their
presence in this table does not admit a provider route.

| Scheme | Wire presentation |
| --- | --- |
| Bearer token | `Authorization: Bearer <value>` |
| `x-api-key` | `x-api-key: <value>` |
| `x-goog-api-key` | `x-goog-api-key: <value>` |

Custody inventory resolves a stored key only when the connection names one
reviewed provider and protocol that accept its scheme. Credential release
repeats that check before it contacts custody, so neither an HEC token nor a
Cloudflare gateway token is ever requested. For every scheme it presents, release then refuses material that is not
printable ASCII without spaces, the same rule enrollment applies. These refusals
are covered locally and are not hosted provider evidence.

### HEC disposition

Splunk HEC is an event-ingestion API, not a model-provider protocol. Its
`Authorization: Splunk <token>` header is useful for a separate telemetry
integration, but its event and raw-body endpoints, acknowledgement polling and
metadata rules do not define a model request or response. The managed model
gateway therefore refuses HEC routes, and credential release has no HEC
presentation. HEC remains a separate integration decision.

### Cloudflare AI Gateway boundary

No Cloudflare AI Gateway mode is supported, neither with a stored OpenAI key nor
with a stored gateway token. The provider-native OpenAI endpoint is
`https://gateway.ai.cloudflare.com/v1/{account_id}/{gateway_id}/openai`. The
gateway token goes in `cf-aig-authorization`, and the OpenAI key, when the
request carries one, goes in `Authorization`. Cloudflare uses a key on the
request first, then a key stored at Cloudflare, then Unified Billing.

`StoredApiKeyAuthentication` holds one `SecretRef`, which is not enough:

| What the one secret would be | Why it is refused |
| --- | --- |
| The gateway token, with the OpenAI key stored at Cloudflare | The OpenAI account that serves and bills the request is Cloudflare configuration. It can change without a new connection digest, and custody cannot pin, rotate or revoke it. [ADR 0032](../adr/0032-model-route-and-credential-binding.md) makes one connection one security and billing boundary |
| The gateway token, with Unified Billing | Cloudflare credentials serve the request and Cloudflare bills it. No tenant provider credential is bound |
| The OpenAI key alone | It works only on a gateway without authentication, which anyone holding the URL can send requests through |

The one mode that stays inside the current custody rules sends both headers, so
Cloudflare consults neither its stored keys nor Unified Billing. Supporting it
needs all of the following, and none exists:

- A managed binding with two distinct `SecretRef` values, one for the gateway
  token and one for the OpenAI key.
- Account and gateway identifiers as typed, reviewed endpoint values.
- A release policy for each key that names `gateway.ai.cloudflare.com`. The
  OpenAI key enrolled for `api.openai.com` is not released to another host.
- A validation receipt that pins both credential versions.
- A Chat Completions driver that fixes `cf-aig-skip-cache: true` and
  `cf-aig-max-attempts: 1`, so a reply is neither served from cache nor retried
  behind the Session, and that decides what Cloudflare may log through
  `cf-aig-collect-log-payload`.

An OpenAI connection whose endpoint is a Cloudflare URL cannot be activated or
dispatched, because every reviewed OpenAI route pins `https://api.openai.com/v1`.
Registration still stores it, since registration does not prove a route.

The Cloudflare references are
[authentication](https://developers.cloudflare.com/ai-gateway/configuration/authentication/),
[OpenAI usage](https://developers.cloudflare.com/ai-gateway/usage/providers/openai/),
[stored keys](https://developers.cloudflare.com/ai-gateway/configuration/bring-your-own-keys/)
and [credential precedence](https://developers.cloudflare.com/ai-gateway/features/unified-billing/).

## Protocols

| Protocol | Managed provider-connection status | Separate path | Current scope or gap |
| --- | --- | --- | --- |
| OpenAI Chat Completions | `MVP runtime` | None recorded | Complete process and hosted acceptance, then extend model limits, tools and count behavior |
| OpenAI Responses | `MVP runtime` | Personal OAuth Responses | Managed route is limited to the reviewed OpenAI endpoint. Bearer is the qualified managed scheme. Other authorization schemes still need provider compatibility and hosted acceptance |
| Anthropic Messages | `MVP runtime` | Personal OAuth Messages | Complete process and hosted acceptance, then add tools, count behavior and additional credential compatibility |
| Gemini `generateContent` | `MVP runtime` | None recorded | Complete process and hosted acceptance, then add streaming semantics and OAuth compatibility |
| Bedrock `InvokeModel` | `MVP runtime` | None recorded | Managed route is limited to `us-east-1`, the reviewed Nova Micro/Lite/Pro catalog, one text turn, a finite response and the bearer release path. Add hosted acceptance, workload identity and further model body schemas |
| Bedrock Converse | `MVP runtime` | None recorded | Managed route is limited to `us-east-1`, the reviewed Nova Micro/Lite/Pro catalog and the qualified bearer release path. Generalize region and applicable credential support |
| Google `generateContent` | `MVP runtime` | None recorded | Managed route is limited to the reviewed regional Vertex endpoint, `straw-hat-platform-staging`, `us-central1`, `gemini-2.5-flash`, finite JSON responses and bearer custody. Workload identity and hosted provider acceptance remain open. The public Gemini row targets the Generative Language API and is not a fallback for this protocol |
| Google `rawPredict` | `Not applicable` | None recorded | No approved Vertex endpoint shape, project or location binding, model catalog pin, body/response contract or credential compatibility exists. The route is refused rather than inferred from the public Gemini driver |

The protocol vocabulary in
`proto/trogonai/model_access/provider_connections/v1alpha1/protocol.proto:5-18`
is broader than the current driver dispatch.
Unsupported protocols must remain explicit route refusals until their driver,
credential compatibility and acceptance evidence exist.

### Vertex AI contract and blockers

`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/google_vertex.rs`
defines the reviewed Vertex `generateContent` connection:

```text
https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google
```

The route pins the project `straw-hat-platform-staging`, location `us-central1`,
model `gemini-2.5-flash`, OAuth bearer presentation and the finite JSON
`generateContent` request and response shape. The validator requires the
response `modelVersion`, model candidate, `STOP` finish reason, non-empty text,
token counts and output budget. `GoogleRawPredict` remains refused.

The remaining evidence is:

| Blocker | Why |
| --- | --- |
| Credential | The route uses a short-lived OAuth bearer token. Workload-identity minting and deployed custody enrollment remain outside this repository |
| Project, location and model | The source contract is fixed to `straw-hat-platform-staging`, `us-central1` and `gemini-2.5-flash`; the deployment must provision and authorize them |
| Request, response and stream | The managed route is finite JSON. Streaming is intentionally not part of this row |
| Policy rollout | Registration and validation workers must be upgraded before a Vertex approval is added to a shared policy file. Older workers reject the new endpoint variant while loading the file, so mixed-version workers and approval files must remain compatible during rollout |
| Hosted acceptance | A Google Cloud project, workload identity and approved credential are required for live acceptance |

`rawPredict` also needs a publisher choice and its own request contract. It
cannot inherit the `generateContent` endpoint or model rules.

## Provider endpoint inventory

| Provider endpoint | Current status | Current runtime scope | Work required |
| --- | --- | --- | --- |
| OpenAI | `MVP runtime` | `https://api.openai.com/v1` | Add the remaining protocols and credential modes, then qualify the live managed route |
| Anthropic | `MVP runtime` | `https://api.anthropic.com`, reviewed static `x-api-key` enrollment policy | Add hosted evidence and broader Messages features |
| Google Gemini | `MVP runtime` | `https://generativelanguage.googleapis.com/v1beta`, reviewed static `x-goog-api-key` enrollment policy | Add hosted evidence. The separate `rawPredict` row remains refused until its endpoint, model and request contract are approved |
| Google Vertex | `MVP runtime` | `https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google`, `us-central1`, `gemini-2.5-flash`, reviewed bearer enrollment policy | Add workload-identity deployment, hosted evidence and broader model or region coverage |
| Bedrock `us-east-1` | `MVP runtime` | `https://bedrock-runtime.us-east-1.amazonaws.com`, Nova Micro/Lite/Pro Converse and `InvokeModel` | Add hosted evidence, additional reviewed models or regions and applicable identity paths |
| Other declared or future providers | `Not implemented` | No enrolled endpoint in the current provider-key inventory | Add reviewed endpoint inventory, model catalog pins, egress policy and provider-specific drivers |

The current enrollment inventory contains OpenAI, Anthropic Messages, Google Gemini, Google Vertex and Bedrock `us-east-1`
in `rsworkspace/crates/credential/trogon-secrets-service/src/provider_key/provider_endpoint.rs:5-61`.

## Ordered implementation backlog

### Matrix and contracts

- [x] Keep this matrix aligned with the protobuf enums and provider-management authoring contract.
- [ ] Add a row for each provider, protocol, authentication method, authorization scheme, endpoint, region and model combination that the product intends to support.
- [x] Approve and implement the reviewed Google Vertex `generateContent` row with a fixed endpoint, model, finite JSON contract and bearer custody. Keep `rawPredict` refused and do not silently fall back to the public Gemini driver or another credential mode.
- [x] Define row-level evidence fields for driver, release location, tests, process acceptance, hosted acceptance and lifecycle behavior.

### Typed credential release

- [x] Replace bearer-only extraction with a typed credential presentation and release plan for bearer and `x-api-key`.
- [x] Wire `x-api-key` through the typed release layer and local custody inventory tests.
- [x] Define and test exact injection behavior for `x-goog-api-key`.
- [x] Refuse Cloudflare AI Gateway at credential release before custody is contacted.
- [x] Add the reviewed Anthropic Messages static enrollment policy for `x-api-key`.
- [x] Admit `x-api-key` and `x-goog-api-key` through compatible custody inventory, enrollment and provider drivers.
- [x] Keep HEC outside managed model-route admission and refuse it at credential release before custody is contacted.
- [ ] Decide whether to build the two-key Cloudflare AI Gateway mode described under [Cloudflare AI Gateway boundary](#cloudflare-ai-gateway-boundary).
- [x] Keep managed route admission fail-closed for the reviewed OpenAI Responses, Anthropic Messages, Gemini and Vertex `generateContent`, Bedrock Converse and Bedrock `InvokeModel` driver pairs.
- [ ] Prove `x-api-key` and `x-goog-api-key` against approved provider routes with process and hosted evidence.
- [x] Enforce provider and protocol compatibility, destination pinning, header conflict checks, redaction, revocation and version pins at credential release for bearer, `x-api-key` and `x-goog-api-key`.
- [x] Add release tests with a fake secrets service for wrong scheme, wrong host, wrong protocol, missing material, expired material and revoked bindings under those three schemes.
- [x] Prove that custody refuses a rotated key for bearer, `x-api-key` and `x-goog-api-key`, through the managed Session and against OpenBao.
- [x] Map deleted or destroyed OpenBao static versions to fail-closed outcomes across release (explicit `VersionUnreadable` denial), refresh (`Denied`), and candidate-material reconciliation (`Integrity` while recording `Unavailable`).
- [ ] Implement validated rotation behind one secret reference. Enrollment records only the first version of a key, so a replaced key is refused and never becomes releasable.

### Authentication modes

- [ ] Generalize stored credentials beyond bearer and prove enrollment, validation, activation, rotation and revocation.
- [ ] Implement passthrough with caller authentication, restricted forwarding and no platform-key fallback.
- [ ] Implement subscription forwarding with client-owned sign-in and refresh semantics.
- [ ] Implement the approved no-auth endpoint policy or narrow the advertised capability to deployment-local use.
- [ ] Implement managed OAuth 2.0 through the existing connection and custody lifecycle, including consent, refresh, disconnect and model-use grants.
- [ ] Implement the selected federation profiles with typed exchange or signing, audience, region, rotation and custody checks.

### Protocol and provider drivers

- [ ] Generalize OpenAI Responses beyond the current managed MVP.
- [x] Add OpenAI Chat Completions.
- [x] Add managed Anthropic Messages.
- [x] Add Gemini `generateContent`.
- [x] Add Bedrock `InvokeModel`.
- [x] Generalize Bedrock Converse and `InvokeModel` to the reviewed Nova Micro, Nova Lite and Nova Pro catalog in `us-east-1`.
- [x] Admit Google Vertex `generateContent` for the reviewed regional endpoint, model, finite JSON request/response and bearer custody. Keep workload identity and hosted provider acceptance explicit.
- [x] Record Google `rawPredict` as not applicable pending an approved endpoint, model, request/response and credential contract. Validation, Session and gateway route admission refuse it.
- [ ] Extend managed route dispatch and model catalog validation for every supported protocol.
- [ ] Expand provider endpoint enrollment, model catalog pins and reviewed egress policy.

### Control plane and acceptance

- [ ] Deploy and verify provider settings, credentials, registrations, validations, activations, status and revocations with isolated permissions.
- [ ] Complete managed Session creation, Ready admission, ModelInferenceAccess, bounded grant renewal, disconnect and relay-key withdrawal.
- [ ] Compose and verify the live SecretsService, custody, OpenBao, NATS, OAuth and gateway relay dependencies.
- [ ] Add contract and matrix tests for every supported row and explicit refusal tests for every unsupported row.
- [x] Cover both separate Google protocol rows against passthrough, subscription, no-authentication, federation and managed OAuth 2.0 authoring modes. They refuse without synthesizing a platform key.
- [ ] Run process acceptance with real JetStream, independent restore fencing, OpenBao KV and Transit and a deterministic OAuth provider fixture.
- [ ] Run hosted acceptance for each supported provider and protocol, including finite responses, streaming, counts, tools, rotation, expiry, refresh, replay, lost-response recovery, disconnect and unauthorized denial.
- [ ] Run `mise run check:provider-management`; the latest local run is red on the pre-existing formatting check for `proto/trogonai/agent_vault/types/v1alpha1/contact_address.proto`. This check does not replace managed-route or hosted-provider qualification.
- [ ] Update the schema comments and reader documentation whenever a row changes status.

## Completion rule

The gateway is complete when every advertised row is either backed by a typed
runtime driver with local and hosted evidence, explicitly marked not applicable
and rejected, or removed from the advertised contract. Authoring coverage,
validation fixtures and enum presence do not satisfy this rule on their own.
