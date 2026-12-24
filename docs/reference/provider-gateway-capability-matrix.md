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
| `Pending evidence` | Source or local fixtures exist, but process, hosted or real-provider acceptance is not established. |

The current end-to-end managed implementation still accepts only a stored API
key with bearer authorization. The release layer additionally supports
`x-api-key`, but custody inventory and enrollment have not admitted that scheme.
The bearer path requires managed access scope and injects an `Authorization:
Bearer` header through the custody release path in
`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/credential_release.rs:523-543`.
Managed route dispatch currently accepts only OpenAI Responses and Bedrock
Converse in
`rsworkspace/crates/provider/trogon-model-access/src/provider_connection/validation/session.rs:440-489`.

## Authentication methods

| Authentication method | Current status | Current runtime scope | Work required |
| --- | --- | --- | --- |
| Stored credential | `MVP runtime` | Stored API key plus bearer authorization for the managed OpenAI Responses and Bedrock Converse routes | Add the remaining authorization schemes, provider drivers, rotation and revocation evidence |
| Subscription | `Authoring only` | Provider-management authoring preserves a client-owned subscription choice | Define client-owned subscription forwarding and provider-specific lifecycle without platform-token fallback |
| Passthrough | `Authoring only` | Provider-management authoring preserves caller credential forwarding | Authenticate the caller, forward only the permitted credential and prove omission, mismatch and revocation behavior |
| No authentication | `Authoring only` | Binding validation permits no credential only for a deployment-local endpoint shape | Define the approved no-auth endpoint policy or narrow the advertised capability, then prove egress and no-injection behavior |
| Federation | `Authoring only` | Federation configuration can be authored, including provider-specific setup data | Select supported federation profiles, implement token exchange or signing and prove audience, region, rotation and custody rules |
| Managed OAuth 2.0 | `Authoring only` | Connection references and presentations are represented for authoring | Implement typed delegated binding, live authorization-generation checks, consent, token-set custody, refresh, disconnect and model-route activation |

The [provider authentication contract](../architecture/provider-authentication.md)
explicitly says these authoring choices do not implement OAuth sign-in, refresh
or model-route activation.
Personal OpenAI Responses and Anthropic Messages OAuth flows remain separate
runtime paths and do not change the managed status above.

## Authorization schemes

| Authorization scheme | Current status | Current managed use | Work required |
| --- | --- | --- | --- |
| Bearer token | `MVP runtime` | Stored API key release for OpenAI Responses and Bedrock Converse | Generalize to every applicable auth method and protocol, then add rotation, revocation and hosted evidence |
| `x-api-key` | `Partial` | The release layer injects a sensitive `x-api-key` header, but custody inventory and enrollment still reject the scheme before managed routing | Admit the scheme through inventory and enrollment, then prove provider compatibility and hosted lifecycle behavior |
| `x-goog-api-key` | `Authoring only` | Shape-valid in the provider connection contract, rejected by managed release | Implement exact header injection, provider compatibility and negative tests |
| HEC token | `Authoring only` | Shape-valid in the provider connection contract, rejected by managed release | Define the driver-owned presentation and implement release, redaction and lifecycle checks |
| Cloudflare AI Gateway | `Authoring only` | Shape-valid in the provider connection contract, rejected by managed release | Define the driver-owned presentation and implement endpoint, header and lifecycle checks |

The authorization enum in
`proto/trogonai/model_access/provider_connections/v1alpha1/protocol.proto:29-39`
is explicitly descriptive until a driver defines wire spelling, precedence and
protocol compatibility.

## Protocols

| Protocol | Managed provider-connection status | Separate path | Current scope or gap |
| --- | --- | --- | --- |
| OpenAI Chat Completions | `Not implemented` | None recorded | Add request, response, streaming, count, error and output-limit handling |
| OpenAI Responses | `MVP runtime` | Personal OAuth Responses | Managed route is limited to the reviewed OpenAI endpoint and bearer release. Prove other applicable credential modes and hosted acceptance |
| Anthropic Messages | `Not implemented` | Personal OAuth Messages | Add a managed driver with provider-specific headers, streaming, tools, count and credential compatibility |
| Gemini `generateContent` | `Not implemented` | None recorded | Add request, response, streaming and credential compatibility |
| Bedrock `InvokeModel` | `Not implemented` | None recorded | Add the protocol driver and the approved AWS identity or credential path |
| Bedrock Converse | `MVP runtime` | None recorded | Managed route is limited to `us-east-1`, Nova Micro and the bearer release path. Generalize model, region and applicable credential support |
| Google `generateContent` | `Not implemented` | None recorded | Add request, response, streaming and credential compatibility |
| Google `rawPredict` | `Not implemented` | None recorded | Add endpoint, body, response and credential compatibility |

The protocol vocabulary in
`proto/trogonai/model_access/provider_connections/v1alpha1/protocol.proto:5-18`
is broader than the current driver dispatch.
Unsupported protocols must remain explicit route refusals until their driver,
credential compatibility and acceptance evidence exist.

## Provider endpoint inventory

| Provider endpoint | Current status | Current runtime scope | Work required |
| --- | --- | --- | --- |
| OpenAI | `MVP runtime` | `https://api.openai.com/v1` | Add the remaining protocols and credential modes, then qualify the live managed route |
| Bedrock `us-east-1` | `MVP runtime` | `https://bedrock-runtime.us-east-1.amazonaws.com`, Nova Micro Converse | Add InvokeModel, additional reviewed models or regions and applicable identity paths |
| Other declared or future providers | `Not implemented` | No enrolled endpoint in the current provider-key inventory | Add reviewed endpoint inventory, model catalog pins, egress policy and provider-specific drivers |

The current enrollment inventory contains only OpenAI and Bedrock `us-east-1`
in `rsworkspace/crates/credential/trogon-secrets-service/src/provider_key/provider_endpoint.rs:5-49`.

## Ordered implementation backlog

### Matrix and contracts

- [ ] Keep this matrix aligned with the protobuf enums and provider-management authoring contract.
- [ ] Add a row for each provider, protocol, authentication method, authorization scheme, endpoint, region and model combination that the product intends to support.
- [ ] Mark semantically invalid combinations as `not applicable` and make them fail closed. Do not silently fall back to bearer or another credential mode.
- [ ] Define row-level evidence fields for driver, release location, tests, process acceptance, hosted acceptance and lifecycle behavior.

### Typed credential release

- [ ] Replace bearer-only extraction with a typed credential presentation and release plan.
- [ ] Complete exact injection behavior for the remaining schemes and wire `x-api-key` through inventory and enrollment.
- [ ] Enforce provider and protocol compatibility, destination pinning, header conflict checks, redaction, rotation, revocation and version pins for every scheme.
- [ ] Add negative tests for wrong scheme, wrong host, wrong protocol, missing material, expired material and revoked material.

### Authentication modes

- [ ] Generalize stored credentials beyond bearer and prove enrollment, validation, activation, rotation and revocation.
- [ ] Implement passthrough with caller authentication, restricted forwarding and no platform-key fallback.
- [ ] Implement subscription forwarding with client-owned sign-in and refresh semantics.
- [ ] Implement the approved no-auth endpoint policy or narrow the advertised capability to deployment-local use.
- [ ] Implement managed OAuth 2.0 through the existing connection and custody lifecycle, including consent, refresh, disconnect and model-use grants.
- [ ] Implement the selected federation profiles with typed exchange or signing, audience, region, rotation and custody checks.

### Protocol and provider drivers

- [ ] Generalize OpenAI Responses beyond the current managed MVP.
- [ ] Add OpenAI Chat Completions.
- [ ] Add managed Anthropic Messages.
- [ ] Add Gemini `generateContent`.
- [ ] Add Bedrock `InvokeModel`.
- [ ] Generalize Bedrock Converse beyond Nova Micro in `us-east-1`.
- [ ] Add Google `generateContent`.
- [ ] Add Google `rawPredict`.
- [ ] Extend managed route dispatch and model catalog validation for every supported protocol.
- [ ] Expand provider endpoint enrollment, model catalog pins and reviewed egress policy.

### Control plane and acceptance

- [ ] Deploy and verify provider settings, credentials, registrations, validations, activations, status and revocations with isolated permissions.
- [ ] Complete managed Session creation, Ready admission, ModelInferenceAccess, bounded grant renewal, disconnect and relay-key withdrawal.
- [ ] Compose and verify the live SecretsService, custody, OpenBao, NATS, OAuth and gateway relay dependencies.
- [ ] Add contract and matrix tests for every supported row and explicit refusal tests for every unsupported row.
- [ ] Run process acceptance with real JetStream, independent restore fencing, OpenBao KV and Transit and a deterministic OAuth provider fixture.
- [ ] Run hosted acceptance for each supported provider and protocol, including finite responses, streaming, counts, tools, rotation, expiry, refresh, replay, lost-response recovery, disconnect and unauthorized denial.
- [ ] Repair and rerun `mise run check:provider-management`; a validation worker failure is not runtime qualification.
- [ ] Update the schema comments and reader documentation whenever a row changes status.

## Completion rule

The gateway is complete when every advertised row is either backed by a typed
runtime driver with local and hosted evidence, explicitly marked not applicable
and rejected, or removed from the advertised contract. Authoring coverage,
validation fixtures and enum presence do not satisfy this rule on their own.
