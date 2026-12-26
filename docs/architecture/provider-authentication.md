# Provider authentication and managed OAuth 2.0

Provider authentication describes where a request's credential comes from and
who owns its lifecycle. **Subscription** forwards the client's subscription
credential for a provider-specific offering. **Passthrough** forwards the
requesting client's credential through the generic credential-forwarding choice.
**Managed OAuth 2.0** uses an explicitly authorized connected account whose
refresh material stays in the secrets service.

The provider-management protobufs represent these choices for authoring and
capability negotiation. They do not implement OAuth sign-in, token refresh or
model-route activation. The admitted `provider_connections.v1alpha1` binding
contract remains unchanged. A service must reject managed OAuth activation until
it implements a typed delegated binding, a compatible model driver and the
authorized custody path described here.

The executable managed provider rows are tracked in the
[provider gateway capability matrix](../reference/provider-gateway-capability-matrix.md).
The current local route slice covers stored credentials for OpenAI Responses,
OpenAI Chat Completions, Anthropic Messages, Gemini `generateContent`, Bedrock
Converse and Bedrock `InvokeModel`. Subscription, passthrough,
no-authentication, federation and managed OAuth remain authoring choices until
their typed runtime and acceptance evidence are added. A credential binding can
already record no-credential and gateway authentication, and the runtime
[refuses each one by name](../reference/provider-gateway-capability-matrix.md#refused-binding-authentication)
instead of substituting a stored key.

This explanation builds on [provider credential custody](provider-credential-custody.md)
and the draft designs in [model access](../adr/0032-model-route-and-credential-binding.md),
[third-party connections](../adr/0092-third-party-connection-model.md),
[OAuth authorization](../adr/0094-oauth-authorization-protocol.md) and
[credential refresh](../adr/0095-connection-credential-custody-and-refresh.md).
It does not change those ADRs' status.

## Credential ownership

| Choice | Credential source | Lifecycle owner |
| --- | --- | --- |
| Subscription | The client's credential for the selected subscription offering | The client signs in and refreshes its own tokens |
| Passthrough | The incoming client's credential | The client signs in and refreshes its own tokens |
| Managed OAuth 2.0 | An authorized connected account | The secrets service stores and refreshes its token bundle |
| Stored credential | An opaque secrets-service reference | The existing credential replacement and revocation path |
| Workload identity federation | The selected typed federation configuration | The supported federation driver |
| No authentication | Explicit absence of upstream credentials | No token lifecycle |

A subscription describes a provider offering. It does not establish who holds
or refreshes its credentials. A client can use a subscription through
passthrough without giving the platform its refresh token. Managed OAuth can
serve authorized background requests without depending on a client supplying an
access token on every request, when the provider adapter and connection permit
that use. Support for one provider offering does not establish support for
another offering or endpoint from the same provider.

Editors retain **Subscription** and **Passthrough** as separate authentication
choices. Passthrough is the user-facing term for generic credential forwarding
and authors the `passthrough` arm. Suggested help text is: "Use the credential
supplied by your client. The client handles sign-in and refresh." This mode does
not silently fall back to a platform-held credential when the client omits its
own.

The separate **Managed OAuth 2.0** choice should say: "Connect an account. The
platform stores its tokens securely and refreshes access automatically." Show
this choice as unavailable when the execution service lacks support. Schema
availability alone must not make it appear operational.

## Authoring shape and compatibility

`ProviderAuthenticationSpecification.method` remains a required `oneof`.
Managed OAuth is a new `managed_oauth2` message alternative with field number 6.
Its reference and presentation are separate facts:

```proto
message ManagedOAuth2Authentication {
  trogonai.connections.types.v1alpha1.ConnectionRef connection_ref = 1;
  CredentialPresentation presentation = 2 [features.field_presence = LEGACY_REQUIRED];
}
```

The optional reference preserves an unfinished "Connect account" draft. A
present reference must satisfy the imported reference's complete structure.
Admission requires a resolvable, authorized connection. Presentation must select
a supported bearer or header alternative; the selected driver must verify that
the presentation is compatible with its OAuth access token. No raw access token,
refresh token, client secret or secret-backend locator belongs in this message.

`ConnectionRef` pins a connection ID, configuration digest, connector-release
reference and custody resource parent. It is neither an authorization grant nor
a new model-provider connection ID. Reusing it ties the proposed integration to
the existing connection and token-set lifecycle rather than inventing a second
OAuth account store. A model driver must verify that the pinned connector
release's provider, account, OAuth resource and granted authority support the
model offering. A connector's permission to call an unrelated API cannot confer
model access.

The reference does not pin the connection's live authorization generation.
Reconnect and revocation can change usable authority without changing the
reference. A future model-use grant must bind and check the live authorization
generation and lifecycle; a reference is not a frozen authorization receipt.

The separate `ProviderAuthenticationKind` enum advertises capability categories.
Its managed OAuth value does not select an authored method, authorize a
connection or prove that a runtime supports it.

The existing `subscription` message, arm and capability value remain valid with
their published wire identities. They describe client-owned subscription
credentials and preserve the provider-specific authentication choice. Editors
retain the selected method and the provider's endpoint and model defaults.
Adding managed OAuth does not require a migration between subscription and
generic passthrough. Viewing an artifact preserves its exact bytes and digest.

## Required features protect older readers

A committed specification selecting managed OAuth requires both
`provider_management.specification.v1` and
`provider_management.authentication.managed_oauth2.v1`. The ordered declaration
is retained inside the digested specification and repeated unchanged in the
artifact envelope. Uncommitted drafts can omit declarations.

The TypeScript artifact writer derives the managed OAuth requirement when the
caller accepts its default feature list. An explicitly supplied list that omits
the requirement is rejected. The reader checks supported envelope features
before interpreting or hashing the payload, then checks the digest, exact
payload declarations and the selected method's feature requirement. A
descriptor that recognizes the new field must still reject a payload that
omits its required feature. Schema validation also rejects a declared feature
list that omits the requirement.

Supporting a feature means understanding its configuration semantics. Executing
the method additionally requires live admission and driver support. An older
reader can relay the original artifact bytes without interpreting them. It must
not discard a new arm and substitute another authentication method.

## Connecting an account

The OAuth connection service owns provider-app registration, supported grant
flows, consent, callback validation and account identity. Provider configuration
selects the resulting connection reference. It does not duplicate authorization
or token endpoint URLs and client registration fields.

Authorization code with PKCE and device authorization are distinct flows whose
availability comes from the reviewed provider adapter. A generic OAuth label
must not imply that either flow works for every provider. Client credentials is
a different grant model and must not be represented as holding a user's refresh
token.

The service binds consent and token responses to the intended account and
resource. The secrets service stages and seals the token bundle; the connection
lifecycle promotes it only after the required identity and authority checks.
The stable connection reference stays independent of ordinary token rotation.
An account or authority change follows explicit connection and model-binding
replacement rules.

Account selection requires authenticated tenant and ownership checks. A
person-owned connection does not become shared because it appears in a provider
form. Team use needs explicit delegation. A connection reference, a secrets
reference or an existing connector grant cannot bypass the model-access
authorization boundary. The model-service resolve permission must be defined
before this method can be admitted.

## Using and refreshing tokens

```mermaid
sequenceDiagram
    participant User
    participant Connections as Connection service
    participant Custody as Secrets service
    participant Model as Trusted model service
    participant Provider
    User->>Connections: Connect an authorized account
    Connections->>Provider: Supported OAuth consent flow
    Provider-->>Custody: Token bundle through the authorized exchange path
    Custody->>Custody: Seal, persist and promote the bundle
    Connections-->>User: Typed connection reference and safe status
    Model->>Custody: Resolve authorized access for the admitted binding
    opt Refresh is required
        Custody->>Custody: Record one refresh operation for this generation
        Custody->>Provider: Refresh using retained credential
        Provider-->>Custody: New token bundle
        Custody->>Custody: Persist and commit rotation
    end
    Custody-->>Model: Sealed access token with bounded cache lifetime
    Model->>Provider: Authorized inference request
```

The diagram describes the target service path. It is not evidence of a deployed
OAuth exchange or a model-provider integration.

The secrets service stores access and refresh tokens as one sealed bundle with
compare-and-set writes. Refresh tokens never leave custody. The trusted runtime
can receive an access token through authorized sealed resolution and hold it
only in memory within its cache bound. Provider commands, events, snapshots,
configuration exports, logs and traces retain references and safe metadata.
Token material does not enter those records, including as ciphertext.

Known finite expiry permits proactive refresh with jitter. Unknown expiry stays
unknown; a cache deadline does not invent an upstream token lifetime. An
attributable provider authentication rejection can request on-demand refresh.
Requests for the same credential generation coalesce into one refresh operation.
Other workers wait for or observe that operation instead of independently
spending a rotating refresh token.

A provider can consume a refresh token before the platform persists its
replacement. A timeout or worker crash after dispatch therefore leaves an
unsettled outcome. Recovery first checks durable evidence of the completed
write. It may redispatch only with provider-specific evidence of stable refresh
tokens or an open reuse grace. Otherwise the account needs reconnect. Never
treat a local lease expiry as proof that retrying the old token is safe.

The newly received bundle must be durably committed before it is exposed for
use. Refreshing credentials also does not prove that replaying an inference
request is safe. The model driver must establish retry safety for a request
whose upstream outcome is uncertain.

## Reconnect, disconnect and dashboard status

An invalid grant, revoked refresh token or unrecoverable rotation requires
reconnect. A temporary provider or custody failure retains its typed failure
and does not silently switch to an API key or passthrough. Authentication,
account identity and billing boundaries remain explicit.

Disconnect stops new resolution and refresh, invalidates access-token caches
within the established revocation bound and requests upstream revocation when
supported. It cannot guarantee recall of a provider request already dispatched.

The dashboard should derive account identity, pending sign-in, usable access,
temporary unavailability, needs reconnect and disconnected views from the
existing connection and credential lifecycle. It must not create a parallel
status enum that disagrees with custody. Connect, Reconnect and Disconnect are
authorized lifecycle operations. A probe or displayed action is not an
activation receipt. Tokens are never editable provider form fields.

## Evidence before enabling the method

Contract checks cover the new oneof alternative, drafts, complete typed
references, required presentation, feature declarations, existing subscription
and passthrough readability, and known-value binary roundtrips. Artifact tests
cover reader negotiation, omitted requirements and unchanged existing payload
bytes. These establish representation and safe interpretation only.

Runtime acceptance must establish owner and provider matching, live model-use
authorization, safe token storage, persistence across restart, concurrent
refresh coalescing, atomic rotation, recovery after interrupted refresh,
revocation and reconnect. It must also establish that refresh material cannot
cross public response, durable event or diagnostic boundaries.

The first enabled provider must complete sign-in, refresh an expired access
token and perform a model request using the replacement token. That receipt
applies to the tested provider adapter and offering. Additional providers need
their own evidence.
