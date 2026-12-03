# Provider management contract

The `trogonai.model_access.provider_management.v1alpha1` package represents
provider configuration authoring, preset defaults and management observations.
It preserves incomplete input and observed values without treating them as
permission to execute a model request. The existing
`provider_connections.v1alpha1` messages remain the admitted connection and
credential-binding contract.

The distinction lets a management client display subscription authentication,
generic credential passthrough, managed OAuth authoring, federation setup,
discovery rules or an unfinished preset while the execution boundary continues
to require its existing supported, immutable configuration.
Neither an authoring message nor a successful probe activates a connection.

## Configuration and evolution

`ProviderConfigurationSpecification` groups endpoint interpretation,
authentication, model selection, compatibility, descriptive metadata, routing
policy and pricing basis. Its contract version identifies the interpretation of
those fields. Optional messages retain absence, including the difference between
an unknown collection and a present collection with no values.

`ProviderConfigurationArtifact` retains the exact specification bytes and their
digest. The envelope's specification version and required feature identities
must be supported before a consumer interprets those bytes. A version-one
artifact requires the `provider_management.specification.v1` feature. The ordered
required-feature declaration is also committed inside the specification bytes and
must match the envelope. Removing a requirement from envelope metadata therefore
cannot hide the requirement retained under the digest. Transport can carry a
future-version artifact without interpreting its payload.

An implementation verifies the digest before decoding, checks the payload's
contract version against the envelope, and rejects unsupported semantic fields,
enum values or required features. A relay preserves the original bytes. It does
not decode and re-encode an unsupported specification to recreate its identity.
This matters for generated consumers that do not retain unknown protobuf fields.

Add fields under new field numbers. Preserve released field meaning, presence
and enum numbers; reserve removed numbers and names. A behavior change requires
an explicitly supported specification version or feature, even when protobuf
considers the wire change additive. Open metadata identities such as model type,
API kind and modality remain catalog identifiers rather than a closed enum.
Executable format and authentication choices remain explicit typed vocabulary.

The contract follows [the protobuf wire-contract ADR](../adr/0009-protocol-buffers-wire-contracts.md)
and [the version-skew rules](../adr/0031-agent-implementation-and-session-plan.md).
Schema constraints are exercised by contract tests; their presence does not add
a validation runtime to an execution service.

## Authentication ownership

**Subscription** remains a valid provider-specific authentication choice using
the client's own subscription credential. **Passthrough** is the user-facing
term for generic credential forwarding through the existing `passthrough` arm.
The client owns sign-in and refresh for both choices. Their messages, fields and
capability values retain their published wire identities. Editors preserve the
selected method, and preset fixtures retain their subscription fields and
offering defaults. Adding managed OAuth requires no migration or normalization
of these existing choices.

**Managed OAuth 2.0** selects a platform-connected account through
`ManagedOAuth2Authentication.connection_ref`. It retains a typed connection
reference and required credential presentation. Missing references remain
unfinished drafts. Neither an account reference nor a supported capability enum
grants model access. Raw tokens are excluded from this authoring contract.

Committed managed OAuth configurations require
`provider_management.authentication.managed_oauth2.v1` in addition to the
baseline specification feature. Drafts can omit feature declarations. The
artifact writer derives the requirement for its default declaration and rejects
an explicit declaration that omits it. Readers enforce both envelope support
and the decoded method's required declaration.

See [provider authentication and managed OAuth](../architecture/provider-authentication.md)
for account ownership, consent, token custody, refresh concurrency, interrupted
rotation recovery and reconnect behavior. That lifecycle describes the target
integration. The current admitted provider-binding contract does not support
managed OAuth; no service may activate it based only on these authoring types.

## Configuration coverage

Fixture names below identify cases in
[`tests/proto/provider_management/fixtures`](https://github.com/TrogonStack/trogonai/tree/main/tests/proto/provider_management/fixtures).
They use synthetic identities and reserved example domains. Provider-native
model identifiers retain their observed spelling, including aliases, namespaces,
case and revision punctuation.

| Configuration data | Message and field | Representative fixture evidence |
| --- | --- | --- |
| Provider ID used as a connection instance key | `ProviderConfigurationSpecification.connection_id` | `specification-complete`, `specification-present-empty-connection-id-is-invalid` |
| Parent and provider implementation identity | `ProviderConfigurationSpecification.parent`, `.provider` | `specification-complete` |
| An unfinished custom-provider form | Optional specification fields and present empty endpoint input | `specification-empty-authoring-draft`, `specification-blank-endpoint-draft`, `preset-custom` |
| Complete URL path and trailing slash | `ProviderEndpointSpecification.network.base_url` | `specification-complete`, `endpoint-path-convention-known` |
| API base versus appending a protocol path | `ProviderEndpointPathConvention` | `endpoint-path-convention-known`, the `preset-*` fixtures |
| HTTP reference data and deployment-local references | Network authoring URL or `.deployment.endpoint_id` | `endpoint-authored-http-is-not-admission`, `deployment-endpoint-is-a-reference`, `deployment-endpoint-incomplete-draft` |
| Credential-free URLs | Network endpoint constraint | `endpoint-query-rejected`, `endpoint-user-info-rejected`, `endpoint-fragment-rejected`, `endpoint-whitespace-rejected`, `endpoint-line-break-rejected` |
| Display name and description | Existing `ProviderConnectionProfile` in `.profile` | `specification-complete`, preset fixtures with explicit names |
| Neutral/negative preference and disabled eligibility | Existing `ProviderRoutingPolicy` in `.routing_policy` | `specification-complete`, `specification-negative-routing-preference`, `specification-described-disabled-preferred` |
| Provider API formats | `ProviderCompatibilityConfiguration.default_formats` and `ProviderApiFormatSet.formats` | `formats-all-observed-api-formats`, `formats-explicit-empty-is-representable`, `formats-unknown-rejected` |
| Ordered per-model replacement, including an empty replacement | `.model_overrides`, `ProviderModelCompatibilityRule.replacement_formats` | `model-overrides-first-match-and-explicit-empty-replacement`, `model-overrides-blank-authoring-rule`, `preset-vercel` |
| Output-token field omission or explicit inference | `.output_limit` | `output-limit-omitted-is-distinct`, `output-limit-explicit-inference` |
| `max_tokens` and `max_completion_tokens` | Existing `OpenAiOutputLimitField` values | `output-limit-max-tokens`, `output-limit-max-completion-tokens` |
| Cost basis independent of provider identity | `ProviderPricingBasis.source` | `pricing-basis-catalog-reference`, `preset-test-harness` |
| Shared credential references | `StoredProviderCredential.secret_ref` | `auth-stored-opaque-reference`, `auth-reference-cannot-be-a-backend-locator` |
| A key not yet configured | Absent `.secret_ref` with an explicit presentation | `auth-key-not-set-authoring-draft` |
| Client-owned subscription credentials | `ProviderAuthenticationSpecification.subscription` | `auth-subscription-caller-scoped`, `auth-subscription-preserves-presentation` |
| Forwarding the caller's credential | `.passthrough` | `auth-passthrough-is-distinct-from-subscription` |
| Managed OAuth account selection and presentation | `.managed_oauth2` | `managed-oauth2-draft-connection-absent`, `managed-oauth2-pinned-connection-bearer`, `managed-oauth2-pinned-connection-header` |
| Invalid OAuth connection identities and digests | `ManagedOAuth2Authentication.connection_ref` | `managed-oauth2-connection-id-empty`, `managed-oauth2-configuration-digest-invalid` |
| Managed OAuth interpretation requirement | `ProviderConfigurationSpecification.required_features` | `managed-oauth2-declared-feature-present`, `managed-oauth2-declared-feature-missing` |
| No authentication | `.no_authentication` | `auth-no-authentication-explicit`, `preset-test-harness` |
| Bearer presentation | `CredentialPresentation.bearer_token` | `auth-stored-opaque-reference` |
| `x-api-key` and `x-goog-api-key` headers | `.api_key_header.name`, `.placement` | `auth-header-x-api-key`, `auth-header-x-goog-api-key` |
| Cloudflare header with the `Bearer` prefix | `.api_key_header.prefix` | `auth-header-cf-aig-authorization` |
| Header spelling and prefix presence | Typed presentation with optional prefix | `auth-header-future-name-and-empty-prefix-retained`, `auth-header-invalid-token`, `auth-header-prefix-no-line-breaks`, `auth-header-prefix-no-control-characters` |
| Anthropic federation rule, organization and service account | `ProviderFederationConfiguration.anthropic` | `federation-anthropic-complete-target` |
| Optional Anthropic workspace and incomplete target inputs | `.anthropic.workspace_id` and draft-preserving target fields | `federation-anthropic-blank-target-draft`, `federation-anthropic-complete-target` |
| Google workload identity provider and optional billing project | `.google.workload_identity_provider`, `.project_id` | `federation-google-complete-authored-audience-url`, `federation-google-resource-path-and-explicit-empty-project` |
| Exact issuer value, including the observed HTTP/HTTPS distinction | `ProviderFederationConfiguration.issuer_url` | Anthropic and Google federation fixtures |
| Public condition text and evaluation environment | `ProviderPublicCondition` | `federation-public-condition-exact-text`, `federation-condition-environment-unknown` |
| Claim mappings | `ProviderFederationSetup.claim_mappings` | `federation-google-public-setup-projection`, `federation-duplicate-claim-target-rejected` |
| Inline or referenced public JWKS and key metadata | `.public_keys` | `federation-anthropic-inline-public-jwks-projection`, `federation-google-public-setup-projection` |
| Key publication, propagation and rotation guidance | `.key_publication`, `.instructions` | Anthropic and Google public setup fixtures |
| IAM principal, principal set and roles | `.principal` | `federation-principal-specific-subject`, `federation-google-public-setup-projection`, `federation-duplicate-role-rejected` |

Credential values are not specification data. A canonical secret reference is an
opaque custody handle. Its presence does not grant access or select historical
credential material. Public JWKS is an external-format boundary: the trusted
reader must parse it, reject private or symmetric key material, and enforce its
supported algorithms before publication or trust. Protobuf byte-length checks
alone do not inspect that JSON.

## Models, discovery and rules

`ProviderModelSelection` holds explicit IDs and discovery independently. This
retains the Test Harness configuration that lists IDs while selecting rule-based
discovery. A present empty `listed_models` is different from an absent one.
Neither discovery nor explicit IDs create managed catalog pins or authorization.

| Configuration or observation | Message and field | Representative fixture evidence |
| --- | --- | --- |
| Exact explicit provider IDs | `ListedProviderModels.models` | `listed-models-preserve-provider-spelling`, `listed-models-duplicate-rejected` |
| Omitted versus explicitly empty listed models | `ProviderModelSelection.listed_models` | `discovery-explicit-empty-listed-wrapper`, `discovery-omitted-listed-wrapper` |
| Only listed, discover all and pick by rules | `ProviderDiscoveryConfiguration.mode` | `discovery-off-explicit`, `discovery-omitted-listed-wrapper`, `discovery-selected-empty-draft` |
| Explicit models plus selected discovery | `ProviderModelSelection` | `preset-test-harness`, `discovery-listed-and-rules-coexist` |
| Whole-provider rule | `ProviderDiscoveryMatch.whole_provider` | `discovery-whole-provider-rule` |
| Lab or family selection and incomplete choice | `.lab`, `.family` | `discovery-lab-rule`, `discovery-family-rule-advanced-conditions`, blank lab/family draft fixtures |
| Explicit model-ID match | `.model_ids` | `discovery-model-ids-fixed-known-empty-saved-set` |
| Add new releases versus a fixed saved set | `ProviderDiscoveryRule.release_policy`, `.saved_fixed_models` | `discovery-whole-provider-rule`, `discovery-model-ids-fixed-known-empty-saved-set`, `discovery-model-ids-cannot-add-new-releases` |
| Rule identity and editable name | `.rule_id`, `.name` | Whole-provider and family rule fixtures |
| Case-sensitive full-ID exclusions with `*` and `?` | `ProviderModelGlob` in discovery conditions | `discovery-family-rule-advanced-conditions` |
| Capability allowlist and exclusions | `ProviderDiscoveryConditions.capability_allowlist`, `.capability_exclusions` | `discovery-family-rule-advanced-conditions` |
| Types, API kinds, input and output modalities | `ProviderModelCapabilities` group wrappers | `model-capabilities-open-catalog-vocabulary`, `discovery-family-rule-advanced-conditions` |
| Unknown metadata versus known-empty groups | Absent or present empty capability set | `model-capabilities-unknown-groups`, `model-capabilities-known-empty-groups`, `discovery-explicit-empty-capability-groups` |
| Cross-provider rule reference | `ProviderDiscoveryRuleReference` | `discovery-family-rule-advanced-conditions`, `discovery-incomplete-reference-draft` |
| Missing references, cycles and incomplete/unsupported behavior | `ProviderDiscoveryDiagnostic` | `discovery-preview-inventory-counts-and-dispositions` |
| Checking, no source, ready and failed preview states | `ProviderDiscoveryPreview.state` | `discovery-preview-checking`, `discovery-preview-no-source`, `discovery-preview-ready`, `discovery-preview-failed` |
| Matched, eligible, held for pricing, excluded and not matched | `.models`, `ProviderDiscoveryModelDisposition` | `discovery-preview-inventory-counts-and-dispositions` |
| Observed inventory and evaluation identity | `.inventory`, `.evaluated_specification_digest`, `.saved_connection_id`, `.saved_revision` | `discovery-preview-inventory-counts-and-dispositions` |
| Reported zero counts versus unreported counts | `ProviderDiscoveryPreviewCounts` explicit scalar presence | `discovery-preview-explicit-zero-counters` |
| Entered glob and observed concrete matches | `ProviderModelGlobLookupRequest`, `ProviderModelGlobLookupResult` | Glob lookup request, empty-result and observed-matches fixtures |

Selection-rule matching and per-model API-format overrides are separate concepts.
The latter use first-match replacement in their authored order. Within a selected
capability group, any picked value can match; every selected group must match.
Allowlists reject unknown metadata, while exclusions retain it. Referenced rule
predicates intersect the current inventory; missing references and cycles match
no models.

The messages define this platform's typed model. They do not reproduce an
unobserved external selection-rule JSON schema or assert how a third-party UI
persists glob input. Contextual graph validation and inventory evaluation remain
separate from shape validation of an individual message.

## Presets, management views and probes

| Data | Message and field | Representative fixture evidence |
| --- | --- | --- |
| Exact defaults and model IDs for each provider | `ProviderPresetDefinition.defaults` | `preset-anthropic` through `preset-custom` in `presets.json` |
| Default menu order | `ProviderPresetCatalog.presets` | `preset-catalog-order-native-selector-and-auth-variant` |
| Distinct native-selector order and placeholder | `.native_selector_options` | Catalog-order fixture, `preset-native-selector-placeholder` |
| Test Harness displaying another native selector default | `ProviderPresetDefinition.native_selector_default` | Catalog-order fixture |
| Authentication changes that also change endpoint/models | `.authentication_variants` | Catalog-order fixture with the OpenAI API-key alternative |
| Input and output prices per million tokens | `ProviderTokenPricing` | `pricing-snapshot-source-rate-and-timestamp`, `pricing-exact-fractional-rates` |
| Unknown price versus known zero | Optional `google.type.Money` values | `pricing-unknown-is-absent`, `pricing-known-zero-is-present-money` |
| Pricing source, rate identity and timestamp | `ProviderModelPricing` | `pricing-snapshot-source-rate-and-timestamp` |
| Managed balance, starter credits, readiness and model counts | `ManagedProviderServiceOverview` | `managed-service-balance-credits-readiness-and-actions` |
| Billing, refresh and disable capabilities | `.actions` | Managed-service fixture, `managed-service-actions-unique` |
| Saved current models rather than draft preview | `ProviderSavedRouteProjection` | `saved-route-projection-is-distinct-from-draft-preview` |
| Edit, delete and disabled connection-test controls | `ProviderManagementEntry.actions` | `management-actions-edit-delete-and-disabled-test` |
| Model-specific access-test availability | `ProviderSavedRouteModel.action_capabilities` | `saved-route-model-access-action`, model-target negative fixtures |
| Enabled/disabled managed-service controls | `ManagedProviderServiceOverview.action_capabilities` | `managed-service-action-availability` |
| Not run, checking, success, failure and unsupported probe states | `ProviderProbeObservation.status` | `probe-status-*` fixtures |
| Connection, model-access, federation and discovery purpose | `.purpose` | Purpose fixtures in `probes-and-support.json` |
| Exact configuration/binding target and observation time | `.configuration_digest`, `.binding_id`, `.binding_configuration_digest`, `.observed_at` | `probe-complete-observation-with-authority-reference`, binding/digest negative fixtures |
| Typed failure and unsupported feature details | `.failure`, `.unsupported_features` | Failure-kind fixtures, `probe-unsupported-features-only-unsupported-status` |
| Authority-issued receipt reference | `.authority_evidence_ref` | `probe-complete-observation-with-authority-reference`, `probe-evidence-cannot-complete-checking-status` |
| Advertised reader support | `ProviderManagementSupport` | `support-explicit-versions-and-capabilities` |
| Desired configuration alongside an unchanged admitted V1 connection | `ProviderManagementEntry` | `management-entry-legacy-serving-and-new-desired-artifact` |
| Managed service as a distinct serving-state arm | `.managed_service` | `management-entry-managed-service` |
| Joined catalog and connection list | `ProviderManagementSnapshot` | `management-snapshot-with-preset-catalog` |
| Consistent connection targets in joined observations | Entry identity constraints | Saved-route, preview and probe target-mismatch fixtures, `management-absent-observation-targets-are-draft-state` |
| Field errors and warnings about removing listed models | `ProviderConfigurationIssue` | `management-editor-warning-retains-affected-model-count`, typed issue fixtures |
| First-time empty list versus an empty filtered result | `ProviderManagementListQuery`, `ProviderManagementListResult` | `management-first-time-empty-result`, `management-filtered-empty-result` |

A displayed action is a capability description rather than a completed mutation.
A probe observation is neither an activation receipt nor proof of future access.
Binding-targeted observations retain both the binding identity and its exact
configuration digest. A saved route projection, draft discovery preview and
management desired artifact keep their identities separate.

## Verification

The [settings combination reference](provider-management-combinations.md) records
exclusive alternatives, independent dimensions, conditional drafts and the exact
finite domains exercised by the combination suite. Run
`mise run check:provider-management` for schema checks, fixtures, combinations
and binary roundtrips.

TypeScript imports `google.type.Money` from the pinned Buf-generated Google APIs
SDK. Its schema revision and generator version match the repository's Buf and
Protobuf-ES pins. The generation templates map Money imports to that dependency;
the mise generation tasks remove its redundant local binding. Run
`mise run proto:generate-typescript` for the full TypeScript output or
`mise run proto:generate-key-custody-typescript` for custody and provider
management. Both tasks use shared code under `.config/mise/lib/` to preserve this
dependency boundary.

The contract fixtures exercise every captured provider preset, observed option
family and distinction listed above. They include negative cases for malformed
references, unknown executable enums, duplicate selections, invalid prices,
incompatible probe state and version/feature mismatch.

Run the schema fixture suite with the repository's pinned tools:

```sh
env MISE_EXEC_AUTO_INSTALL=false mise exec buf@1.70.0 python@3.14.5 -- python3 tests/proto/validate.py --suite provider_management
env MISE_EXEC_AUTO_INSTALL=false mise exec buf@1.70.0 python@3.14.5 -- python3 tests/proto/provider_management/test_roundtrip.py
```

The equivalent roundtrip target is
`//tests/proto:provider_management_roundtrip_test`. The generic protobuf contract
target also discovers the provider-management fixtures.

The roundtrip test checks every supplied known value against the decoded
message, including explicit zero/false scalars and empty message presence, then
checks JSON to binary to JSON stability. Repeated-field defaults and imported
proto3 implicit scalar defaults follow protobuf semantics. Parse-time failures
such as missing legacy-required fields, overlapping oneof arms and negative
unsigned counters are checked separately from Protovalidate violations.

Run the Rust SDK contract tests with:

```sh
cargo test -p trogonai-proto --features model-access --test provider_management
```

The Rust tests verify shared fixture bytes and digests, exact-byte artifact relay
through owned messages and borrowed views, absent versus explicitly empty model
lists, and ordered model overrides with an explicitly empty replacement. Opaque
artifact payloads retain future fields even when typed payload decoding discards
them.

The authoring tests do not perform credential exchange, federation, model
discovery against a vendor, or managed route admission. Legacy field numbers and
message semantics are additionally checked by Buf breaking-change verification.
