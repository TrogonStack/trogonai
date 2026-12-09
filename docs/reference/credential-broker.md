# Credential Broker contract

The Credential Broker is a module of the secrets service that acquires
provider access for an authorized call. Its contract defines two callers,
the trusted Connector HTTP relay and the trusted MCP executor. Each must
present evidence that its invocation was admitted. Other workload types
need an equivalent binding for their own execution model.

The standalone service disables the broker by default. When enabled, its
native assembly refuses acquisition where authoritative inputs are
unavailable. An integration test exercises OAuth refresh and retry with
controlled inputs. Live provider access and recovery still require
deployment evidence. [Follow a Linear request](../product/credential-broker.md) ·
[Read an acquisition](../get-started/credential-broker/read-an-acquisition.md)

The protobuf service is
`trogonai.secrets.broker.v1alpha1.CredentialBrokerService` in
`proto/trogonai/secrets/broker/v1alpha1/service.proto`. Acquisition events and
folded state share that package family. The Rust bindings are available
through the `trogonai-proto` `credential-broker` feature.
[AWS research](../research/credential-platform/aws-iam-credential-broker.md) ·
[Adoption proposal](../research/credential-platform/aws-iam-credential-broker-gaps.md)

## Resource and operation ownership

| Responsibility | Owner |
| --- | --- |
| Reviewed provider profile and client registration | Connector catalog and ProviderApp. Published releases pin endpoints, egress, placement, credential roles and provider protocol details. |
| Consent, reconnect, disconnect and status | ConnectionControlService and the AuthorizationAttempt and Connection streams. The product callback verifies the original browser and principal before code exchange. |
| Policy and admission | Session admission, ConnectionPermit, ConnectionGrant, workload registration and the egress binding. The relay or MCP executor authenticates the triggering use and records its durable acceptance. |
| Acquisition and reply status | This broker. One Acquisition tracks one admitted invocation through the custody call and original reply. |
| Credential versions, refresh, exchange, signing and revocation | The existing secrets service custody workflows. Provider credentials and the records governing when a version may be used stay under the same owner. |
| Key protection | Key custody and KeyManagement behind the secrets service. The tenant's sealing policy governs the key used for stored material. |
| Provider action | The trusted HTTP relay or MCP executor. It enforces destination and request policy, applies the credential and records the provider outcome. |

A Connector's project can hold a provider account that is authorized for a
Session in a different project. The Acquisition is contained in the Session
project. The Connection reference still names the custody project. Both
projects must belong to the verified tenant and pass their respective checks.
[Resource parents](./connector-resource-parents.md) ·
[Connector control API](./connector-control-api.md) ·
[Connection ownership](../adr/0093-connection-ownership-and-delegation.md) ·
[Custody](../adr/0095-connection-credential-custody-and-refresh.md)

For example, consider a project-owned Linear Connection. A project
administrator consents through Connector control. Custody stores the OAuth
bundle under the tenant's sealing policy. When a Session calls Linear, the
trusted relay presents the admitted HTTP binding and invocation ID. The broker
checks the current grant and asks custody for the eligible access token.
Custody uses KSM to open the protected bundle when a read is necessary, then
seals the access token to that relay. The relay applies it at the approved
Linear destination. After a lost reply the same invocation can retrieve its
status. A real Linear request and refresh are the proposed runtime acceptance
test. [Connector conformance](./connector-conformance.md)

## Native Connector history settings

The secrets-service setting `broker.connector_authorities_file` names a TOML
file with the protected grant, permission, connection audit, and relay journal
locations. `TROGON_SECRETS_BROKER_CONNECTOR_AUTHORITIES_FILE` overrides the
path. Provision the histories and grant the history identity read access
before startup. The service verifies the protected stream configuration and
subject scopes. It reads the relay restore fence through a separately governed
NATS connection.

```toml
[history_nats]
url = "tls://connector-history.example:4222"
creds = "/run/secrets/connector-history-reader.creds"

[relay_restore_nats]
url = "tls://relay-restore.example:4222"
creds = "/run/secrets/relay-restore-reader.creds"

[key_custody_nats]
url = "tls://key-custody.example:4222"
creds = "/run/secrets/key-custody-reader.creds"

[locations]
audit_stream = "CONNECTION_AUDIT"
live_token_set_owners_bucket = "LIVE_TOKEN_SET_OWNERS"

[locations.grants]
events_stream = "CONNECTION_GRANTS"
snapshots_bucket = "CONNECTION_GRANTS_SNAPSHOTS"
subject_prefix = "connection-grants"

[locations.permits]
events_stream = "CONNECTION_PERMISSIONS"
snapshots_bucket = "CONNECTION_PERMISSIONS_SNAPSHOTS"
subject_prefix = "connection-permissions"

[locations.relay]
events_stream = "CONNECTOR_RELAY_JOURNAL"
snapshots_bucket = "CONNECTOR_RELAY_JOURNAL_SNAPSHOTS"
subject_prefix = "connector-relay.journal"

[locations.executor_registrations]
events_stream = "EXECUTOR_REGISTRATIONS"
snapshots_bucket = "EXECUTOR_REGISTRATIONS_SNAPSHOTS"

[locations.credential_history]
events_stream = "SECRETS_CREDENTIAL_HISTORY"
snapshots_bucket = "SECRETS_CREDENTIAL_HISTORY_SNAPSHOTS"

[locations.connections]
events_stream = "CONNECTOR_EVENTS"
snapshots_bucket = "CONNECTOR_SNAPSHOTS"
projections_bucket = "CONNECTOR_PROJECTIONS"
catalog_prefix = "catalog"
app_prefix = "apps"
connection_prefix = "connections"

[locations.provider_account_claims]
events_stream = "PROVIDER_ACCOUNT_CLAIMS"
snapshots_bucket = "PROVIDER_ACCOUNT_CLAIM_SNAPSHOTS"
subject_prefix = "connections.account_claims.events.v1alpha1"

[locations.projects]
events_stream = "PROJECT_HISTORY"
snapshots_bucket = "PROJECT_HISTORY_SNAPSHOTS"
subject_prefix = "project-history"

[locations.session_egress]
events_stream = "SESSION_EGRESS"
snapshots_bucket = "SESSION_EGRESS_SNAPSHOTS"
subject_prefix = "session.egress"

[token_set_material.read]
role = "token-set-runtime"
policy = "token-set-runtime"

[token_set_material.write]
role = "token-set-runtime"
policy = "token-set-runtime"
```

Each NATS section accepts `ca` for a custom CA file. Match the stream names,
buckets, and subject prefixes to the histories provisioned by their owners.
The optional executor registration history uses the fixed
`broker-executor-registration.>` subject. Grant the Broker read access and
restrict publication to the trusted registration provisioner. The Broker
compares the registration epoch with the independent fence configured by
`broker.restore_nats_url`. A missing registration, a withdrawal, or an older
epoch prevents admission. Serving acquisitions also requires live egress,
standing, custody material, and key authorities.

The `trogon-secrets-service executor-registration issue|withdraw --registration-file <path>`
command provisions registrations using operator credentials. It expects an
existing registration stream, snapshot bucket, and separately governed
restore fence. Both NATS sections accept a server `url`, a `creds` file,
and an optional `ca` file. The history identity needs permission to read and
append registration events. The restore identity needs permission to read
the restore fence.

| TOML field | Required value |
| --- | --- |
| `events_stream`, `snapshots_bucket` | Name of the protected executor event stream and snapshot bucket |
| `history_nats`, `restore_nats` | NATS connection sections for the registration history and restore authority |
| `expected_revision` | Current registration stream position, or `0` for a principal with no history |
| `registration.tenant_id`, `registration.tenant_account`, `registration.principal` | Tenant ID, tenant NATS account public key, and authenticated executor service ID |
| `registration.revision`, `registration.recovery_fence` | Registration revision and current restore epoch |
| `registration.reply_xkey` | Executor's public NATS XKey |
| `registration.issued_at_unix_seconds`, `registration.expires_at_unix_seconds` | Registration validity interval |
| `registration.project_scope.kind` | `only` with `registration.project_scope.projects` listing the allowed project IDs, or `all_projects` |

Withdrawal takes the exact current registration and its latest stream
position. The command prints the newly appended position after success.
Automated workload enrollment still requires a trusted registration owner.

The optional credential history location names the protected stream with
subject `secrets.credentials.v1.>`. Use the stream and snapshot bucket
provisioned by the credential owner on the history NATS connection. Committed
custody reads credential metadata from the resource parent in the live role
binding. The same executor registration supplies the ingress identity, durable
custody identity, and public reply key.

The optional live token-set owner bucket must be provisioned by credential
custody as retained, file-backed KV. It requires both `locations.connections`
and `locations.credential_history`. The Broker can resolve a live store
locator only for the version confirmed by the credential history in the
Connection's custody project and the owner reservation for that tenant.
Token-set material uses the explicit OpenBao child scopes in
`token_set_material.read` and `token_set_material.write`. The native
assembly supplies a custody AppRole authorized to mint each scope. Both can
use the same role and policy when OpenBao grants the combined runtime scope.

Native stored-OAuth assembly opens the standard Key Custody streams and KV
buckets through `key_custody_nats`. Key Custody provisions those resources.
The Broker attaches with read permissions and requires a separate OpenBao
data-plane token source for wrapping and unwrapping.

The optional Connection and ProviderAccountClaim locations point to the
Connector control histories on the history NATS connection. The Broker reads
current Connection state, release standing, and ProviderApp state. It looks up
provider-account claims in the Connection's custody project.

The optional Project history supplies native standing for project-owned
Connections. Its protected stream covers the configured subject prefix,
followed by the hex-encoded tenant and project IDs as separate tokens. The
Project owner must match the Connection's custody project. The events are
binary `trogonai.projects.projects.v1alpha1.ProjectEvent` envelopes tagged
with that message name. `ProjectArchived` suspends use and
`ProjectUnarchived` restores project standing. Workspace and person
ownership require live hierarchy and membership authorities.

The optional Session egress location attaches to the protected egress
permission histories. Configured native assembly requires a live Session
authority that verifies the admitted execution attempt and Agent revision,
returns the Agent's current ancestor nodes through its tenant, and checks
the requested destination against evaluation restrictions. The Broker reads
the contributing permission and records its exact revision for reauthorization.

## Provider configuration and onboarding

A catalog maintainer publishes the exact reviewed Connector definition through
`ProviderConfigurationService.PublishConnectorRelease`. The release pins the
provider protocol, allowable egress, credential roles and injection location.
Get and list return the release metadata. To change protocol behavior, publish
a successor with a new digest. Deprecation or blocking changes the standing of
the original release. Existing Connections retain their pinned release and
honor its live standing.

An operator reserves a `ProviderApp` under the platform or a specific project.
For a confidential registration, `RegistrationMaterialService.PrepareRegistrationMaterial`
prepares the app-bound client secret or private key in custody. The operator
uses the resulting reference with `UpdateProviderApp` to activate the
registration or rotate an existing role. After a lost prepare reply,
`GetRegistrationMaterialReceipt` recovers the same version under the original
request identity. The service checks the app's parent,
issuer, reviewed release, role and current version. A customer-managed external
client secret must resolve through its approved source. Disabling, enabling
and retiring the app use its existing stream. A retired app immediately refuses
new admissions under the live standing check. The cleanup worker records
provider and custody outcomes separately. The operator's get/list projection
exposes lifecycle, source revision and registration metadata such as callback
URLs. It omits secret handles. [Connector resource names](./connector-resource-parents.md)

| Connection to establish | Entry point | Evidence needed before activation |
| --- | --- | --- |
| User consent or MCP authorization | `ConnectionControlService.StartConnect` and the platform callback | Principal and browser continuity, pinned issuer, verified provider account and promotion of the staged bundle |
| Machine access | `ProvisionGrantConnection` with client credentials | Eligible confidential app for the reviewed grant, non-person owner, observed account and provider authority |
| Delegated access from an existing identity | `ProvisionGrantConnection` with a federated user or linked grant | Verified person and source assertion, target/issuer binding and live access to both resources when linked |
| Delegated access that requires consent on this Connection | `StartConnect` with own-grant exchange | Interactive consent under the registered requester, with separate source and downstream roles |
| API key or HTTP Basic | `StaticCredentialControlService.ProvisionStaticConnection` | Project administration, one reviewed injection role and a validated custody candidate. Run the release's identity probe and bind the resulting account claim. |

For headless onboarding, control persists a `ProvisioningRef` naming the
operation, target Connection with its configuration digest, and intended
authorization generation. `ConnectionQualificationService.QualifyConnection`
verifies that exact intent in custody, performs the reviewed provider probe,
and returns bounded evidence of the account, approved roles and actual
authority. On a lost reply `GetQualification` reads the original receipt.
The account claim can be held for this provisioning operation without a
browser attempt. Accept a person-bound source only when the authenticated
person is its verified owner and the issuer, subject and audience match the
reviewed profile.

When an immutable release has multiple eligible app registrations, an
authorized operator can pin the requester and, for an RFC 8693 profile that
supports it, the actor during setup. Each project app must belong to the
custody project. For an omitted pin, control checks the custody project first, then the
platform, and refuses ambiguity within the selected scope. Check the issuer,
client authentication method, role and standing for an explicit or inferred
selection. Record the resolved identities on the Connection and the consent
target. Requalification retains the original owner. A release upgrade that
changes the configuration digest requires qualification against the new
digest before broker use. Acquisition accepts only the admitted grant.

### Static submission and replacement

The authenticated management edge seals one `StaticCredentialSubmission` to
the custody ingress key. The sealed message contains the verified tenant and
operator, the complete outer intent and either API-key bytes or the Basic
pair. Custody verifies the sender and all repeated bindings before writing.
The outer ciphertext limit is 96 KiB. This protected endpoint has its own
size bound and body-capture policy. The ordinary Connector control gateway
continues to have a 32 KiB request limit.

Bind the control idempotency key to the authenticated tenant, operator, project,
action and request ID. Authorize the caller on every access. Within custody,
compare retries against a private keyed commitment to the typed intent and
length-prefixed exact material fields. Keep that commitment and its comparison
key out of events and public receipts. Fresh encryption of the same submission
recovers the same receipt. Changed intent or material conflicts. A duplicate
may use `GetControlRequest` to recover metadata without resending material.

Create the private commitment and its candidate reference in custody KV. The
reservation Decider records acceptance of that candidate, ownership claims,
releases, and settlement in the protected JetStream history. Credential writes
require the verified commitment and an acknowledged claim. A retry after KV
creation can resume with the original candidate. If history exists and its
private commitment is missing, custody refuses the retry.

Stop legacy writers before enabling the reservation history. On authenticated
retry, custody imports the existing candidate, receipt, and claim state from
the legacy KV record once. Later transitions are appended to the history.

For initial provisioning, reserve the Pending Connection before submitting
material under its identity.
For replacement, `ReplaceStaticCredential` requires the observed Connection
revision. Write a fresh owned candidate under create-only CAS, seal under the
tenant's applicable protection policy, and record `CredentialEstablished` with
kind `CONNECTOR_API_KEY` or `CONNECTOR_BASIC`. Only custody and the qualified
onboarding probe may touch the unbound candidate. Validate the material against
the reviewed placement and, on replacement, verify continuity of account and
granted authority. An account change requires a new Connection.

Recheck the authoritative Connection revision before attachment. Creation
commits `ConnectionActivated`. Replacement commits `CredentialBindingsReplaced`
with the changed role's binding generation incremented. Each static acquisition
pins that binding generation and checks it on cache hits and immediately
before release. Release of the old
binding stops even if the provider still accepts its value. Keep unrelated
bindings and borrowed material intact. Recover an ambiguous commit by reading
the matching command receipt, candidate metadata and authoritative binding
history. Retain a candidate while a writer can still attach it. Destroy an
unattached owned candidate only after fencing that writer and proving the
attachment did not commit. The same ownership check governs cleanup of the old
reference after successful replacement.

## Runtime service operations

| Operation | Input | Result |
| --- | --- | --- |
| `AcquireCredential` | Exact HTTP proxy binding or qualified MCP grant and role, invocation ID, acceptance audit correlation, initial or verified replacement purpose | Authenticated sealed access to the original live requester, redacted acquisition status for accepted work, or a typed admission refusal |
| `GetCredentialAcquisition` | Full Acquisition reference | Authorized metadata-only status or a typed refusal |

Serve the existing NATS micro protobuf convention on the platform account at
`{tenant}.secrets-broker.v1.service.{executor}.CredentialBrokerService.{method}`.
Give each executor publish permission for its exact tenant and service routes
and subscribe permission for `_INBOX.{tenant}.service.{executor}.>`.
The broker checks that prefix before processing the request. Tenant imports of
`secrets.v1` do not cover the `secrets-broker.v1` domain. Keep the broker
subjects and executor inboxes outside JetStream capture.
The authenticated tenant and runtime service on the route supply identity.
Only a registered relay or qualified trusted MCP executor can acquire against
its authorized use and receive its own result.
Follow the domain status and transport error conventions. Malformed inputs
are rejected before domain admission.
[NATS micro binding](../adr/0016-protobuf-rpc-over-nats-micro-binding.md) ·
[Secrets service boundary](../adr/0023-secret-management-and-key-custody-direction.md)

For a broker-enabled Connector binding, the relay or MCP executor uses
`AcquireCredential` as its only acquisition route. It cannot also invoke
`ResolveForTrustedUse` for that binding after a denial, timeout or lost reply.
Enforce the chosen path on both ingress policies before enabling the binding.
The staged identity-probe and explicitly authorized adapter-issuance paths have
their own callers and purposes.

The service loads and verifies the acknowledged acceptance fact and the
owning invocation journal or equivalent protected MCP receipt. That
evidence must name this executor binding, the exact invocation and its
deadline. An audit ID alone provides no authority. Admit only a live grant,
current release, account, app, owner and custody standing, required permits,
egress policy, role and budgets. Resolve the exact recipient and public reply
key from authoritative service registration and the authenticated request
context. Check origin, known method and supported protection profile before
any secret read or cache access. No request can choose a secret reference,
subject principal, app, token endpoint, scope or reply key.

An authorized caller that loses a reply may submit the exact original
request again to obtain redacted status. Changed request bytes for the same
authorized invocation are an invocation conflict. Return the same denial
shape for unknown or unauthorized scopes and status references. A matching
receipt never creates a new grant, reopens expiry or delivers the original
credential again.

## Acquisition identity and durability

The acquisition key is computed by the service with SHA-256 over the
following unambiguous input. Each text field is the exact UTF-8 bytes
prefixed by a 32-bit unsigned big-endian byte count. No Unicode
normalization or protobuf re-encoding is applied.

```text
LP("trogon/credential-broker/acquisition/v1")
|| LP(verified tenant NodeId.value)
|| LP(grant resource parent ProjectId.value)
|| LP(ConnectionGrantId.value)
|| LP(InvocationId.value)
```

The qualified reference includes tenant, requesting project and this
digest. Use the same reference across replicas and retries. Store
SHA-256 of the validated original broker request bytes alongside it to
detect conflicts. HTTP requests, auth proofs and credential bytes are
excluded from the broker request and its digest. The registered reply key
fingerprint is SHA-256 of the canonical ASCII NATS public xkey as admitted
by the service. Durable records retain the fingerprint, never the key seed
or sealed reply.

| Event | Preconditions and effect |
| --- | --- |
| `AcquisitionAccepted` | Append with NoStream after live checks and the acknowledged acceptance audit. Fix the tenant, use, app or strategy, role, deadline, policy observations, and recipient registration. No custody access has happened for this acquisition. |
| `AcquisitionDispatched` | Append a one-time intent under the expected revision and owner fence. It records the exact custody operation ID. Only its original live writer after a known successful append can issue that operation. |
| `AcquisitionOutcomeUnknown` | The custody effect may have happened. Reconcile only from an authoritative result for that operation and scope. An absent receipt or timed-out lease is insufficient evidence of failure. |
| `AcquisitionSucceeded` | The original call or an authoritative receipt establishes successful custody settlement. Store only safe expiry and version evidence. A recovered success may have no reply material left. |
| `AcquisitionFailed` | Record a known pre-intent failure, a definitively unsent intent, or the exact custody operation's settled failure. A stale policy or expired deadline cannot erase an uncertain effect. |
| `AcquisitionReplyReserved` | After custody success, claim one publication for the original live request under the expected revision. Recheck live grant, egress, recipient generation, result validity and deadline immediately before publication. |
| `AcquisitionReplyPublished` | Record observed transport publication. Receipt by the executor and use at the provider are separate observations. |
| `AcquisitionReplyWithheld` | After success, there is definitive evidence that no reply was sent. This includes cases where reacquiring material would be necessary to resume after a crash. |
| `AcquisitionReplyOutcomeUnknown` | Publication may have happened. A reconciler can record uncertainty only after fencing the original writer or passing its original deadline. No worker republishes. |

Event actor and occurrence time come from the platform envelope. Reject
an unknown event, unset variant, scope mismatch, or impossible transition
during replay. Replay reconstructs the receipt without acquiring or
releasing a credential. The storage adapter must retain the spent
identity through the authoritative grant lifetime, including renewals,
and keep it under a restore fence independent of restored snapshots.
Discard recovered publish rights. Advance the restore fence before
reopening admission. The acquisition receipt cannot resolve old material.

The custody operation ID is scoped to the exact broker acquisition and
can resolve from an eligible cache hit or join an existing refresh.
It identifies the broker's requested custody operation and does not
replace the credential stream's refresh or provider transaction ID.
The internal `AcquisitionCustodyService.DispatchAcquisition` takes the
full acquisition reference and the committed operation ID. Custody reloads
that intent, verifies the live binding, and claims the operation under
`NoStream` before cache or material access. Its own stream records refresh
links, a write-ahead intent for consumptive exchange where applicable, and
pending, unknown or terminal custody settlement. On the first success custody
seals the credential directly to the admitted executor. The broker receives
the unopened box. `GetCustodyOperation` returns the metadata receipt, an
authorized unobserved result or a read failure. Only an exact terminal receipt
resolves an uncertain dispatch. The descriptor represents an in-process port
between secrets-service modules. Recovery reads that result. It does not rerun the custody call
or reissue a consumed assertion. A known successful custody operation with
a lost reply remains a success with a separate release outcome.
[Event-sourced layout](../adr/0045-event-sourced-service-module-layout.md) ·
[Relay recovery](./connector-relay-recovery.md)

## Credential methods and validity

| Method | Required trusted inputs and behavior |
| --- | --- |
| Stored OAuth authorization grant | Pinned provider app and active Connection. Resolve eligible access or use the existing write-ahead refresh workflow. Consent and code exchange originate in Connector control. The same custody pattern can serve the separate MCP authorization profile. |
| OAuth client credentials | Pinned confidential app and machine account. The release defines the token endpoint, client authentication, target scope and provider account evidence. No browser or refresh grant is required. Reacquire when current access is no longer usable. |
| User token exchange | Live exact-agent delegation, compatible provider token-exchange or JWT-bearer profile and an approved source for the verified person. The source can be a compatible federated user session, a separate consented Connection in the same tenant, or the target's own consented grant. |
| API key or Basic | Current eligible material from the authorized Connection role and known placement. The broker bounds local use. Actual provider authority and lifetime belong to the underlying key or credential. |
| App installation | Pinned provider app and installation account. Use custody's signing and installation authority; the signer key stays in custody. |

The release's grant profile fixes the token endpoint, allowed resources,
audiences, expected recipient, assertion type and any reviewed public
parameters. A machine-only registration can have a confidential client
without browser redirects. At use time the broker reconstructs the method
from the admitted configuration and release. Legacy declarations without
the required broker profile remain readable and fail broker admission.
Anonymous HTTP needs no acquisition. An installation profile requires
reconciled installation ownership and a provider-specific app JWT signer.
The existing `SignJwtRequest` models RFC 7523 client authentication only.
Enable an installation provider after its mint and claim paths qualify.
[Installation lifecycle](../adr/0097-github-app-installation-lifecycle.md)

For user exchange, validate issuer, recipient, subject type, source
generation and live person delegation independently. A linked source
requires same tenant and person, cycle prevention and dependable
source revocation. The pinned profile decides the optional requester app
and RFC 8693 actor app. The consuming provider decides what it actually
grants, so verify returned account, resource and scope. A missing subject
surfaces a typed refusal. Any interactive follow-up belongs to the control
service and the verified user surface. Apply write-ahead settlement
where the provider may consume or rotate durable authority.

Cache identity includes tenant, Connection and account, provider app,
actual scope and resource, the selected method and subject binding,
current authorization and credential generations and, when required, the
current holder key. Local validity ends at the earliest applicable
provider expiry, grant, registration, local revocation and cache bounds.
Unknown provider expiry stays unknown. Approve sender-constrained
profiles only when the holder and upstream provider can enforce the proof
end to end. Refuse unsupported profiles.

Replacement is for a **newly admitted invocation** after a definitive
provider credential rejection. Verify the exact previous acquisition,
credential generation used, same binding and attributable relay or MCP
rejection evidence, as well as the current connection authority. An
already newer generation can satisfy the request. Otherwise custody may
advance the generation according to the profile. Record the replacement
against the new invocation. A refresh never permits automatic replay of
the old HTTP request.
[Attested workload identity](../adr/0098-attested-workload-identity.md) ·
[Revocation target](../adr/0049-revocation-latency-target.md)

## Key and secrets management integration

Use the existing SecretStore and KeyManagement boundaries. The acquisition
module derives the authorized credential role and asks custody to select
the current eligible `SecretRef` and material generation. The caller
cannot address OpenBao, choose a key backend, request a key or read an
arbitrary secret. Customer-operated external sources also resolve behind
the secrets service.

For an actual material read use `SecretStoreCorrelatedGet` with the accepted
audit correlation ID. Translate the verified custody identity to the store's
own reference type inside the adapter. After any await, including a cached
result, recheck current key eligibility, the grant, the binding generation and
the recipient. A cache entry cannot outlive a tenant key veto.

For stored OAuth bundles and other credential content covered by tenant
sealing, custody supplies the authoritative tenant, resource and purpose
binding before opening or sealing a value. KeyManagement wraps or unwraps
the data key under the approved backend. An unavailable backend is a
dependency failure. A disabled, withdrawn or mismatched key refuses use.
A destroyed key follows custody's key-loss and reconnect workflow where
applicable. There is no fallback backend on denial. The portable KSM operations are
`WrapDek` and `UnwrapDek` under the authoritative tenant, resource and purpose
binding. Secret custody owns provider-specific signing. A provider client
assertion may use `SignJwt` with its eligible app-bound private key.
[Sealed content](../adr/0083-sealed-content-envelope.md) ·
[Portable key wrapping](./key-wrapping.md) ·
[External sources](../adr/0079-external-secret-sources.md)

Key custody audit can correlate to the acquisition through safe identifiers
at the trusted boundary when a key operation actually occurs. It does not
prove a network call took place. Provider-call audit, custody outcome and
reply outcome retain their distinct meanings. Runtime release uses an
authenticated xkey box to the original registered caller on core NATS.
The sealed inner reply binds the acquisition and original request digest
to the eligible access and local validity. The executor verifies the
sender, correlation, exact digest, binding, expiry and live permission
before using the result. Provider access material lives only in the
protected in-memory path and the approved secret store. No token,
assertion, request body, key bytes or reply ciphertext enters the
event stream, snapshot, telemetry or status response.
[Provider credential custody](../architecture/provider-credential-custody.md) ·
[Connector conformance](./connector-conformance.md)

## Relationship to AWS IAM Credential Broker

| AWS operation family | TrogonAI contract |
| --- | --- |
| `GetOAuthToken`, `GetApiKey` | `AcquireCredential` releases access to the authorized Connector relay or MCP executor. `GetCredentialAcquisition` returns metadata after a lost reply. |
| `StartOAuthSession`, `CompleteOAuthSessionBinding` | `StartConnect`, protected platform callback and authorization status. A returning user proves continuity on the platform callback before code exchange. |
| Create, read, list, update and delete a provider | Reviewed releases, provider registrations and project Connections have distinct owners. Administrators can publish, get and list releases, change their standing, reserve and manage apps, onboard accounts, rotate supplied credentials and disconnect. Retirement preserves history and cleanup obligations. |
| Create, read, list, update and delete a provider pool | TrogonAI uses existing platform, tenant and project containment, app standing and tenant key policy. The draft introduces no separately provisioned pool or AWS Identity Center association. |
| Tag, untag and list resource tags | Existing Connection labels serve Connector selectors. The draft has no generic AWS-style pool or provider tagging API. |

The AWS references describe public operations. The TrogonAI services use their
own wire format, authorization model and resource names.
[AWS runtime operations](https://docs.aws.amazon.com/credentialbroker/latest/APIReference/API_Operations.html) ·
[AWS management operations](https://docs.aws.amazon.com/credentialbroker-control/latest/APIReference/API_Operations.html)
