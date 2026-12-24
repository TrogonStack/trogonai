# AWS IAM Credential Broker product and API research

AWS IAM Credential Broker retrieves OAuth access tokens and API keys for
applications, jobs, gateways and agents. AWS authenticates the caller, applies
IAM policy to the selected provider and, for delegated OAuth, derives the end
user from the AWS session. The external authorization server issues the access
token. The caller receives that token and makes the provider API request itself.
AWS announced public preview on November 29, 2026, in commercial Regions at no
additional service charge during preview.
[AWS announcement](https://aws.amazon.com/about-aws/whats-new/2026/11/aws-iam-credential-broker-preview/) ·
[Product page](https://aws.amazon.com/iam/credential-broker/) ·
[IAM user guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker.html)

This snapshot was verified against AWS documentation on December 2, 2026.
AWS marks the user guide as prerelease. The API tables describe the published
interfaces, with live behavior left to the qualification cases below.
[TrogonAI gaps and adoption](./aws-iam-credential-broker-gaps.md)

## Resources and management APIs

| Resource | Documented contract |
| --- | --- |
| Credential provider pool | Regional parent for providers, with default cached-token encryption and at most one IAM Identity Center association. Linking the instance creates a pool-owned Identity Center application. |
| OAuth credential provider | Configured external client and authorization-server profile. Selects allowed grants, a vendor configuration, optional pool key override and, for authorization code, allowed session-binding URLs. |
| API-key credential provider | Selects a stored API key. The caller retrieves the same key through the broker. |
| OAuth consent session | Single-use binding for a user and provider. The opaque `sessionUri` identifies the attempt but the completing request still needs the same verified end-user identity. |

Pool ARNs end in `credentialproviderpool/<poolId>`. Provider ARNs extend that
path with `/credentialprovider/<providerId>`. Pool and provider APIs accept
service IDs or ARNs for their identifier fields. Provider type and OAuth vendor
stay fixed on update. The OAuth provider output includes `callbackUrls` for
registration with the external OAuth app. The consent guide gives the pattern
`https://credentialbroker.<region>.api.aws/oauth2/callback/<poolId>/<providerId>`.
[AWS concepts](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-concepts.html) ·
[Pool creation](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_CreateCredentialProviderPool.html) ·
[OAuth provider schema](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_OAuthCredentialProviderConfigurationInput.html) ·
[Authorization-code guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-3lo.html)

| Resource | Published actions |
| --- | --- |
| Pool | `CreateCredentialProviderPool`, `GetCredentialProviderPool`, `UpdateCredentialProviderPool`, `DeleteCredentialProviderPool`, `ListCredentialProviderPools` |
| Provider | `CreateCredentialProvider`, `GetCredentialProvider`, `UpdateCredentialProvider`, `DeleteCredentialProvider`, `ListCredentialProviders` |
| Tags | `TagResource`, `UntagResource`, `ListTagsForResource` |

Create operations accept a `clientToken` for idempotency. Resource creation
is asynchronous. Poll `GetCredentialProviderPool` or `GetCredentialProvider`
for `READY` or `FAILED` before use. For example, provider creation returns
HTTP 202 and takes `credentialProviderPoolIdentifier`, `name` and the
`providerConfigurationInput` union. The union selects `oauthConfiguration`
or `apiKeyConfiguration`. OAuth creation requires `allowedGrantTypes` and
`vendorConfigurationInput`. Deleting a provider is idempotent and
asynchronous. Poll until the provider is absent. The IAM guide names
`IAMCredentialBrokerControlFullAccess` for administrators and documents
dependent service actions by operation.
[Management actions](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_Operations.html) ·
[Provider creation](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_CreateCredentialProvider.html) ·
[Provider deletion](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_DeleteCredentialProvider.html) ·
[IAM permissions](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-permissions.html)

The OAuth schema enumerates Atlassian, Cognito, GitHub, Google, LinkedIn,
Microsoft, Okta, Salesforce, Slack and custom configuration. The token-exchange
guide names Microsoft, Okta, Salesforce and custom authorization servers for
that flow. Custom OAuth configuration can use discovery or explicit
authorization-server metadata. The shared client-authentication input supports
`CLIENT_SECRET_BASIC` (the default), `CLIENT_SECRET_POST` and `NONE` for a
public client. A vendor config is only one part of a working integration. The
authorization server must support the flow and issue suitable tokens for the
target resource.
[Vendor configuration union](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_OAuthVendorConfigurationInput.html) ·
[Discovery schema](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_OAuthDiscovery.html) ·
[Client authentication schema](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_ClientAuthenticationConfigurationInput.html) ·
[On-behalf-of guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-obo.html)

## Runtime APIs

| Operation and HTTP path | Required input | Result |
| --- | --- | --- |
| [GetOAuthToken](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_GetOAuthToken.html) · `POST /oauth2/token` | `credentialProviderArn`, `grantType` | `accessToken` when available, optional `expiresAt` and consent `sessionStatus` |
| [GetApiKey](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_GetApiKey.html) · `POST /GetApiKey` | `credentialProviderArn` | `apiKey`, returned as a string |
| [StartOAuthSession](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_StartOAuthSession.html) · `POST /StartOAuthSession` | `credentialProviderArn`, allowlisted `sessionBindingUrl` | `authorizationUrl` and `sessionUri` when consent is needed, or an available access token, with session status or expiry as applicable |
| [CompleteOAuthSessionBinding](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_CompleteOAuthSessionBinding.html) · `POST /CompleteOAuthSessionBinding` | `sessionUri`, request signed by the completing user's AWS session | Echoed `sessionUri` |

`GetOAuthToken` accepts `CLIENT_CREDENTIALS`, `AUTHORIZATION_CODE`,
`TOKEN_EXCHANGE` and `JWT_AUTHORIZATION_GRANT`. Optional fields include
`sessionUri`, `forceAuthentication`, `scopes`, RFC 8707 `resources`,
RFC 8693 `audiences` and `customParameters`. Both OAuth request operations
allow up to 20 scopes, 10 resources, 10 audiences and 20 vendor parameters.
The API reference says vendor parameters cannot override standard fields.
`StartOAuthSession` also accepts opaque application `customState`, and is
non-idempotent. The session status values are `IN_PROGRESS`, `COMPLETED`
and `FAILED`.
[GetOAuthToken schema](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_GetOAuthToken.html) ·
[StartOAuthSession schema](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_StartOAuthSession.html)

The published AWS CLI uses `aws credentialbroker get-o-auth-token` for
retrieval and `aws credentialbroker-control create-credential-provider` for
configuration. The IAM user guide examples still use `aws credential-broker`.
Both API planes share the IAM action prefix `credentialbroker:`.
[Runtime CLI](https://docs.aws.amazon.com/cli/latest/reference/credentialbroker/) ·
[Management CLI](https://docs.aws.amazon.com/cli/latest/reference/credentialbroker-control/) ·
[IAM permissions](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-permissions.html)

## Caller identity and grant paths

The caller signs with AWS IAM credentials. User-bound calls use a per-user
AWS role session carrying verified end-user identity. The application can
obtain that session through OIDC or SAML federation, or through IAM Identity
Center trusted identity propagation with `CreateTokenWithIAM` and
identity-enhanced `AssumeRole`. The broker keys stored user tokens by the
identity in that session. Reusing a shared application session across users
does not supply the required identity.
[Authorization-code identity prerequisites](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-3lo.html) ·
[On-behalf-of identity prerequisites](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-obo.html)

- **Client credentials.** A workload retrieves an access token as its
  configured OAuth client. The broker requests a new token when a usable
  cached token is unavailable. This flow represents the application and has
  no user consent or refresh-token round trip.
  [Client-credentials guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-m2m.html)
- **Authorization code.** When retrieval has no usable grant, the application
  starts a session and directs the browser to the broker's authorization URL.
  The broker uses PKCE and browser cookies, receives the code at its registered
  callback, then holds it while redirecting to the application's exact
  allowlisted binding URL. The application checks its `customState` behind
  login and calls `CompleteOAuthSessionBinding` with the current user's AWS
  session. On identity match the broker exchanges the code and stores the
  grant. The workload retrieves the token separately. The provider accepts
  up to 10 registered binding URLs. An identity mismatch is
  `SESSION_BINDING_IDENTITY_MISMATCH`. Reusing a completed binding fails with
  `SESSION_STATE_CONFLICT`. The workflow guide allows the initial token
  lookup to omit `sessionUri` when there is no prior consent session. The API
  field is optional, but the operation summary says authorization-code
  retrieval requires a named completed session. Confirm both lookup cases in
  the target Region.
  [Session binding](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-session-binding.html) ·
  [Authorization-code workflow](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-3lo.html) ·
  [GetOAuthToken contract](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_GetOAuthToken.html) ·
  [OAuth provider schema](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_OAuthCredentialProviderConfigurationInput.html)
- **On-behalf-of exchange.** The provider pins a subject source.
  `iamIdentityCenter` uses the user's Identity Center token and can start
  silently with the required trust and pool association.
  `credentialProvider` uses another provider's consented token for that user.
  `credentialProviderSelf` uses the same provider's consented token. The latter
  cases need an earlier authorization-code flow. The separate requester
  configuration chooses no client credentials or its own client authentication.
  The optional actor configuration specifies `NONE` or `M2M` and actor
  scopes. The Microsoft Entra
  profile uses `JWT_AUTHORIZATION_GRANT` (RFC 7523) where the general OAuth
  exchange profile uses `TOKEN_EXCHANGE` (RFC 8693). Without a subject token,
  the consent-backed path stops with `SUBJECT_TOKEN_MISSING`. A headless caller
  cannot initiate browser consent itself.
  [On-behalf-of guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-obo.html) ·
  [Exchange configuration schema](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_OnBehalfOfTokenExchangeConfigurationInput.html) ·
  [Actor schema](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_TokenExchangeActorConfigurationInput.html) ·
  [RFC 8693](https://www.rfc-editor.org/info/rfc8693/) ·
  [RFC 7523](https://www.rfc-editor.org/info/rfc7523/)
- **API key.** IAM gates retrieval, then the workload uses the unchanged
  API key as the provider requires. Its provider lifetime and permissions
  still govern subsequent use.
  [GetApiKey](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_GetApiKey.html)

## Custody, authorization and audit

AWS caches an access token for up to an hour or until earlier provider expiry.
The returned token can live longer than AWS's cache, and `expiresAt` can be
absent when the issuer supplies no expiry. AWS documents silent refresh for user
flows. The API reference defines `forceAuthentication` as a cache bypass, and
the authorization-code guide documents it as forcing consent again in that
flow. Neither published operation inventory contains per-user grant revocation.
The provider deletion operation covers an entire credential provider and its
broker-managed secrets. Provider-side revocation of an issued token is a
separate effect.
[Runtime actions](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_Operations.html) ·
[GetOAuthToken](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_GetOAuthToken.html) ·
[Authorization-code guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-3lo.html) ·
[Provider deletion](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_DeleteCredentialProvider.html)

- **Root material.** OAuth client secrets and API keys are stored in Secrets
  Manager in the customer's account. AWS can create and own the secret
  lifecycle, or resolve the customer's reference and JSON key. The reference
  uses the customer's latest rotation without changing the provider and
  survives deleting the provider. Public clients use no client secret.
  [Secrets handling](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-security.html#credential-broker-security-secrets)
- **Token encryption.** An AWS-owned key is the default. A regional customer
  KMS key can cover the pool, with a separate provider override for OAuth.
  Encryption context includes both ARNs. AWS documents KMS forward access
  sessions, with authorization tied to the calling IAM role and conditions
  such as `kms:ViaService`. Key loss prevents recovery of affected stored
  tokens. Previously returned tokens remain subject to the issuer's rules.
  [KMS configuration and key policy](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-security.html)
- **Runtime access.** Identity-based IAM authorizes retrieval on the provider
  ARN and supports resource tags. The permissions overview says runtime
  retrieval requires no additional permissions, while the detailed security
  guide and setup walkthrough require forwarding-dependent Secrets Manager
  permissions when the broker must read a secret, and KMS permissions when
  configured. Treat the detailed guidance as the policy hypothesis. Verify
  `aws:CalledVia` permits broker-mediated access and denies direct access,
  including on cold cache, before adopting the setup.
  [IAM permissions overview](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-permissions.html) ·
  [Detailed security guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-security.html) ·
  [Setup walkthrough](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-setup.html)
- **Audit.** The setup guide reports token requests and their caller role in
  CloudTrail and directs readers to Event history. CloudTrail separately lists
  `AWS::CredentialBroker::CredentialProvider` as a data-event resource type.
  Verify event category, selectors, user attribution and payload redaction in
  an actual trail. This is issuance audit. A later SaaS call made with that
  token has its own audit boundary.
  [Setup walkthrough](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-setup.html) ·
  [CloudTrail data events](https://docs.aws.amazon.com/awscloudtrail/latest/userguide/logging-data-events-with-cloudtrail.html)

## Related AWS identity surfaces

**AgentCore Identity** has its own workload identity and workload access token.
Its JWT and user-ID APIs accept explicit user input from the authenticated
caller through separate methods. IAM Credential Broker derives the end user
from the AWS credentials signing the request. That distinction concerns how
the user is bound to the broker call. AgentCore Gateway's routing and tool
execution are separate capabilities.
[AgentCore Identity](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/identity.html) ·
[JWT input](https://docs.aws.amazon.com/bedrock-agentcore/latest/APIReference/API_GetWorkloadAccessTokenForJWT.html) ·
[User ID input](https://docs.aws.amazon.com/bedrock-agentcore/latest/APIReference/API_GetWorkloadAccessTokenForUserId.html)

**AWS outbound federation** issues a JWT with `sts:GetWebIdentityToken` for a
configured external recipient. It can eliminate stored OAuth client material
when the recipient directly trusts the AWS issuer. Use this as a separate
workload federation pattern. Broker retrieval instead obtains provider-issued
OAuth credentials or reads an API key.
[AWS outbound federation](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_getting_started.html)

## Qualification before using the preview

| Open point | Evidence to obtain |
| --- | --- |
| IAM policy, regional and deployment coverage | Confirm complete service condition keys, actual quotas and throttling, control-plane provisioning support, and policies for the chosen account and Region. The public preview announcement covers commercial Regions. |
| Scope and cache isolation | Confirm cache partitioning across user, provider, resource, audience and scope. Compare requested scopes with actual resource permissions and provider-issued expiry. |
| Consent and recovery | Exercise same-user completion, mismatch, replay, cache bypass, concurrent refresh with a rotating refresh token, and a lost response. AWS documents public error types but leaves refresh transaction internals unspecified. |
| Revocation and key loss | Measure when new retrieval fails after permission, secret or key withdrawal, what happens to an already-issued token, and how reconnection works. |
| Provider-bound tokens and telemetry | Confirm the chosen provider profile. AWS returns bearer tokens in the public API contract and the Okta setup asks operators to disable DPoP. Obtain CloudTrail receipt and event coverage before relying on it for a production audit. |

[Setup walkthrough](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-setup.html) ·
[Runtime API reference](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/Welcome.html) ·
[Management API reference](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/Welcome.html)
