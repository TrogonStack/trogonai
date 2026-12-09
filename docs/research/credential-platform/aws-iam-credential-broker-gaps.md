# AWS IAM Credential Broker adoption for TrogonAI Connectors

AWS Credential Broker is a reference for the credential acquisition and
lifecycle layer of outbound Connector actions. TrogonAI's proposed relay
also authorizes and performs the provider request. Keep the platform
responsible for choosing the connection, applying policy and injecting
credentials. Use the AWS design to improve how that trusted path acquires
credentials, especially for machine access, user delegation and consent.
[AWS product and APIs](./aws-iam-credential-broker.md) ·
[TrogonAI Credential Broker contract](../../reference/credential-broker.md) ·
[Third-party connection architecture](../../architecture/third-party-connections.md)

This is a research proposal against checkout `fbd1c67ba2`. The accepted custody
and sealing decisions are the baseline. The Connector lifecycle,
trusted relay, and attested workload identity ADRs are drafts. The
protobuf contracts and provider fixtures establish design coverage. A
live provider request through the trusted relay remains a separate
release condition.
[Custody extraction](../../adr/0074-credential-platform-extraction-boundary.md) ·
[Sealed content](../../adr/0083-sealed-content-envelope.md) ·
[Agent connection use](../../adr/0096-connection-use-by-agents.md) ·
[Connector conformance](../../reference/connector-conformance.md)

## Where this fits in the product

| Surface | Relationship to the AWS Broker |
| --- | --- |
| Connector events | Provider webhook verification, event routing and durable delivery belong to the gateway. AWS token retrieval can help an outbound subscription registration call if the provider requires one. Event delivery still needs provider-specific proof, deduplication and routing. [Connectors](../../product/connectors/index.md) |
| Connector actions and remote MCP | Direct fit. The trusted HTTP relay or MCP executor obtains provider access after admission. An MCP authorization profile still binds the resource and issuer and enforces tool policy. Protect the upstream token separately from authorization at TrogonAI's own MCP or ACP edge. [Agent connection use](../../adr/0096-connection-use-by-agents.md) · [Connector MCP authorization](../../reference/connector-mcp-authorization.md) · [MCP and ACP caller identity](../../adr/0087-mcp-acp-caller-identity-from-subject-and-edge-credential.md) |
| Connector channels | A channel adapter that sends a reply can use the outbound acquisition pattern. Conversation identity, routing, reply attribution and channel-specific limits stay with the channel. Telegram channel support does not qualify another channel's outbound provider access. [Connectors](../../product/connectors/index.md) · [Channel routing](../../architecture/multi-channel-agent-routing.md) |
| Model access | Model routes have their own provider and credential bindings. Reuse custody, source registration, protected acquisition and audit across the two paths. Preserve route admission, budgets and model-specific policy in the model gateway. [Model route bindings](../../adr/0032-model-route-and-credential-binding.md) |
| Sandbox and application workloads | Jobs and non-agent workloads also need provider access. Authenticated service callers can reuse a trusted acquisition path after qualifying their own audience and permissions. Sandbox lease credentials and connection grants have different lifetimes and enforcement points. Agent tools in a sandbox should use a trusted supervisor or relay. [Sandbox](../../product/sandbox.md) · [Trusted host binding](../../reference/connector-binding-integration.md) |
| Cloud workload identity | An AWS-issued workload assertion may establish identity at an inbound TrogonAI edge. An AWS role can also authenticate a trusted TrogonAI service calling AWS outward. Both directions require their own admission policy and audience. Person delegation is a separate grant. [Federation proposal](../workload-identity/federation.md) · [Attested workload identity](../../adr/0098-attested-workload-identity.md) |

The product gallery tracks events, actions and channels per provider. A
provider card or webhook implementation is evidence for that capability.
For outbound actions, Linear has a reviewed OAuth profile and fixture,
GitHub App has a distinct installation lifecycle draft, and the MCP guide
pins its own OAuth profile. Keep those rollout receipts separate.
[Linear profile](../../reference/connector-linear-profile.md) ·
[GitHub App lifecycle](../../adr/0097-github-app-installation-lifecycle.md) ·
[MCP profile](../../reference/connector-mcp-authorization.md)

## How the authority maps

An AWS provider definition combines parts of a TrogonAI `ConnectorRelease`, a
`ProviderApp`, and credential acquisition configuration. The immutable release
pins trust, egress and placement. The app provides the client identity. A
`Connection` identifies an owned provider account and its authorized
credential bindings. The `AuthorizationAttempt` corresponds most closely to
AWS's consent session, including which user and browser can finish it.
A provider ARN alone cannot represent those TrogonAI resources.
[Connector model](../../adr/0092-third-party-connection-model.md) ·
[Resource parents](../../reference/connector-resource-parents.md) ·
[AWS resource model](./aws-iam-credential-broker.md#resources-and-management-apis)

AWS authorizes token retrieval by IAM role and provider. TrogonAI's draft
`ConnectionPermit` and attempt-scoped `ConnectionGrant` authorize an agent,
connection and destination with narrower ceilings and live standing checks.
In a delegated flow the workload, the person whose authority is used, and
the account at the provider are each distinct. Derive the workload from
verified transport and attestation, the delegation from live policy and the
owner's authenticated act, and the provider account from the approved
profile. A console session identifies the signed-in principal. Its token
becomes an exchange subject only when the target trust profile explicitly
accepts that issuer, token type and audience.
[Ownership and delegation](../../adr/0093-connection-ownership-and-delegation.md) ·
[NATS and edge principal](../../adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md) ·
[Attested workload identity](../../adr/0098-attested-workload-identity.md)

In the current contract, the supervisor presents a grant-bound proof
to the relay. Admission picks a connection that satisfies the agent's declared
selector and exact Session context. The relay checks live policy and commits audit acceptance,
then custody independently derives the credential for the trusted caller
through `ResolveForTrustedUse`. The relay injects it at the exact
provider destination. A trusted MCP executor qualifies separately.
`EnsureProviderAccess` is a narrow future contract for explicit issuance
to registered trusted adapters, with person-owned connections excluded.
AWS's token or key retrieval API is therefore useful as an internal
acquisition comparison. It should not be the public Connector action API.
[Agent connection declarations](../../adr/0063-agent-connection-declarations.md) ·
[Credential custody and refresh](../../adr/0095-connection-credential-custody-and-refresh.md) ·
[HTTP relay](../../reference/connection-http-proxy.md)

## Gaps and adoption candidates

The table records the starting point for the comparison. The subsequent
protobuf draft adds operator endpoints, immutable grant profiles,
noninteractive Connector provisioning, a protected ingress for static
credentials and an authoritative custody receipt. The outstanding product
work is implementation and provider qualification.
[Native contract and operation mapping](../../reference/credential-broker.md)

| Gap or reusable design | Candidate and its owner |
| --- | --- |
| Outbound actions are specified in draft contracts. Published fixtures cover parts of the HTTP proof, recovery and provider profile. | Implement the normal trusted path first using the existing control service, opaque refs, sealed CAS custody, live grants and relay. Use the Linear project-owned OAuth profile as the initial example. Keep approved hosts, independent egress, and audit-before-fetch in that slice. [Connector control API](../../reference/connector-control-api.md) · [Linear profile](../../reference/connector-linear-profile.md) · [Relay recovery](../../reference/connector-relay-recovery.md) |
| Client credentials have schema arms, but the app-required validation in `proto/trogonai/connections/connections/v1alpha1/configuration.proto` covers authorization code, MCP and app installation only. The control API starts OAuth code or MCP attempts. | Define a machine-identity onboarding and use profile. Pin the app and provider resource, enforce the required app reference, prove the service account identity and define acquire, cache, rotation, failure and revocation behavior. The first slice can use project-owned authority and a token endpoint that requires no browser. Treat GitHub App installation as a different acquisition strategy with its own account and lifecycle. [Connector control API](../../reference/connector-control-api.md) · [GitHub App lifecycle](../../adr/0097-github-app-installation-lifecycle.md) |
| API key and basic authentication are declared in the schema. Supplied-material ingress exists as a boundary. Onboarding, version eligibility, health, provider rotation and cleanup still need complete connection profiles. | Start with a project-owned API key and fixed header placement. Apply the same permit, grant, destination and audit gates. Treat the underlying key's provider lifetime and scope as independent of the grant. Address Basic where a reviewed provider needs it. [Connection model](../../adr/0092-third-party-connection-model.md) · [Supplied material](../../reference/supplied-credential-material.md) |
| Ownership already requires authenticated, exact-agent delegation for person-owned authority. Person and workspace owners are gated off in the current control API. User token exchange has no dedicated connection profile. | Make derivation of the delegated user an explicit invariant for new consent and exchange paths. Qualify person ownership and exact live delegation before introducing a provider-specific on-behalf-of profile. Keep workspace administration and the person represented by a token separate. [Ownership draft](../../adr/0093-connection-ownership-and-delegation.md) · [Control API](../../reference/connector-control-api.md) |
| The console-first flow already binds the callback to the initiating principal and browser before exchange, with durable mutation receipts. | Reuse these controls for an embedded customer surface. Scope any completion or landing URL to an exact allowlisted integration and keep finalization under the platform's verified principal check. Keep the OAuth provider callback platform-owned. Preserve sanitized status and receipt recovery rather than returning token or provider code to the client. [OAuth protocol](../../adr/0094-oauth-authorization-protocol.md) · [Control API](../../reference/connector-control-api.md) |
| The harness has elicitation capabilities. A missing project or person connection is not currently wired to a Connector consent and resume workflow. | Have the platform return an actionable, principal-bound consent or reconnect status to a capable interactive client. Use URL elicitation where the negotiated client profile supports it. Deliver the link to the user outside model context, and never receive a secret via chat or a form. Headless runs return a typed stop. On resume recheck the session, owner, app, destination, grant and policy before starting an effect. [Harness protocols](../../reference/harness/protocols.md) · [Agent connection use](../../adr/0096-connection-use-by-agents.md) |
| External sources already have a draft `SecretRef` registration and resolution contract under `proto/trogonai/secrets/sources/`. A customer-supplied Connector app still needs runtime role, rotation and failure proof for that path. | Validate a customer-managed OAuth client secret in one external source. Keep backend locators and reads in custody. Enforce exact tenant, project, app and material role, version validation and rotation invalidation. Prove direct backend access is denied. A signing key needs a purpose-specific signing contract. [External sources](../../adr/0079-external-secret-sources.md) · [Provider credential custody](../../architecture/provider-credential-custody.md) |
| AWS offers an OAuth provider KMS override and calling-role context. TrogonAI's accepted sealing model has tenant series and customer veto. | Use the AWS design to evaluate app or connection key granularity only for a concrete isolation or customer-audit requirement. Define scope, immutable binding, restore, erasure and cache invalidation before changing the accepted key model. Prefer correlatable redacted receipts to embedding a raw person identity in a key context. [Sealed content](../../adr/0083-sealed-content-envelope.md) · [Key backend routing](../../adr/0030-customer-controlled-key-backend-routing.md) |
| AWS exposes optional resource, audience, scope and vendor fields and has a vendor config union. The connection model already pins reviewed public OAuth parameters and response selectors. | Keep resource, audience, client-auth mechanism, expiry handling and allowable public parameters in immutable, reviewed provider metadata. Normalize and narrow the requested authority within that profile. Check actual provider scope and resource semantics before advertising support. Build a provider matrix by events, actions and channels, and by grant and identity support within actions. [Connector model](../../adr/0092-third-party-connection-model.md) · [Connector conformance](../../reference/connector-conformance.md) |

## What user token exchange would require

Consider an employee already signed in to an enterprise app asking an agent
to read their own record from a downstream API. The target provider must
accept an approved user assertion or trusted earlier grant. The agent also
needs the employee's live delegation for that connection. A scheduled job
accessing an application-owned dataset instead uses machine identity.
These cases share custody and relay enforcement, with separate trust
profiles and token cache identities.
[AWS on-behalf-of guide](https://docs.aws.amazon.com/IAM/latest/UserGuide/credential-broker-obo.html) ·
[Attested workload identity](../../adr/0098-attested-workload-identity.md)

- **Start with a provider-backed profile.** Choose one target with explicit
  issuer trust and a supported user grant. Pin RFC 8693 or the provider's RFC
  7523 flow, requester registration, resource and audience, accepted subject
  type, and optional actor semantics. If a provider expects an actor token,
  prove which issuer and audience it accepts. A valid internal workload
  credential alone does not supply it.
- **Keep subject selection in trusted custody.** Derive the stable person from
  verified identity and live delegation, then resolve an approved assertion
  scoped to that profile. Consider a separately consented source connection
  only after same-person and same-tenant checks, source-generation
  invalidation, cycle prevention, and source/target disconnect behavior are
  specified. Scope names mean different things across unrelated resources.
  Each provider's grant and policy constrain its own resource.
- **Record only the access needed for use.** Keep subject and actor assertions
  transient and out of logs, events, model context and generic request fields.
  Cache a usable downstream token only under the precise authorization context,
  including tenant and project, connection, provider account and app, verified
  subject and delegation, scope, audience/resource, authorization and
  credential generations, and holder binding when used. Recheck live policy
  and respect the earliest applicable provider, policy, grant and holder limit.
- **Decide failure semantics per grant.** Define typed missing-subject, unsupported
  trust, wrong binding, and reauthorization outcomes. Reuse the custody
  write-ahead and uncertain-result discipline when an exchange consumes a
  one-use assertion or can rotate durable authority. Define retry and
  concurrency based on provider behavior. RFC 8693 by itself does not make
  exchange consumptive or replay-safe. Prove downstream token and account
  semantics before treating a successful exchange as authorization to relay.

[OAuth token exchange](https://www.rfc-editor.org/info/rfc8693/) ·
[JWT bearer grant](https://www.rfc-editor.org/info/rfc7523/) ·
[Custody transactions](../../adr/0095-connection-credential-custody-and-refresh.md)

## Delivery order and acceptance

1. **Prove one outbound Connector action.** Use Linear's reviewed
   project-owned OAuth profile and a trusted HTTP request. Exercise
   authorization, verified account continuity, token staging and refresh,
   grant admission, destination-bound injection, redacted audit, and
   disconnect. Require disallowed identities and destinations to fail before
   custody reads and before a provider effect. Verify a real provider call
   and a real refresh or reconnect. Run the existing conformance cases and
   crash/recovery tests against the deployed services. Record the
   exact release, environment and provider account profile.
   [Conformance](../../reference/connector-conformance.md)
2. **Extend the same path to machine credentials.** Qualify one OAuth client
   credentials profile and one static API-key profile. Prove role isolation,
   minimum actual provider authority, cache separation, rotation and withdrawal.
   Distinguish denying new platform use within the revocation bound from
   invalidating any bearer token already issued by a provider. Keep provider
   propagation and HTTP dispatch failures visible in typed outcomes.
   [Revocation target](../../adr/0049-revocation-latency-target.md)
3. **Prove interactive delegation and lightweight consent.** Enable person
   ownership deliberately, prove exact-agent permits and two-user isolation
   across start, callback, caching and use. Then qualify one interactive client
   that parks and resumes safely. Prove one enterprise user exchange against
   a real provider with wrong-issuer, wrong-audience, wrong-subject,
   revoked-permit and expired-source denials. Decide embedded completion and
   consent-source chaining from product demand and provider evidence.
   [Ownership and delegation](../../adr/0093-connection-ownership-and-delegation.md)
4. **Qualify an AWS adapter when there is an AWS customer use case.** Start
   with `GetOAuthToken(CLIENT_CREDENTIALS)` as a trusted, connector-specific
   acquisition strategy. Bind the configured AWS role, regional provider ARN,
   allowed grant, resource and scope to the approved connection profile.
   Prove tenant isolation, wrong-role and wrong-provider denial, dependent
   Secrets Manager and KMS access only through the approved path, cold-cache
   and outage behavior, and safe metadata correlation between AWS issuance
   and the TrogonAI relay. User access would need a separate per-user AWS
   identity flow and platform delegation proof. Keep external static secrets
   behind external-source resolution, AWS-issued JWTs behind workload
   federation, and AWS Broker token retrieval behind trusted acquisition.
   [AWS API and permissions](./aws-iam-credential-broker.md) ·
   [Federation roadmap](../workload-identity/adapter-roadmap.md)

TrogonAI should keep issuer-agnostic workload identity, mandatory live
delegation, write-ahead settlement for consumptive credential operations,
and credential injection at a trusted egress point. Support
sender-constrained provider tokens when the provider and executor can prove
them end to end. Keep bearer compatibility explicit, bounded and limited
to trusted callers. AWS-specific integration can reuse those controls
without becoming a dependency of the first Connector release.
[Attested workload identity](../../adr/0098-attested-workload-identity.md) ·
[Vercel Connect comparison](./vercel-connect.md)
