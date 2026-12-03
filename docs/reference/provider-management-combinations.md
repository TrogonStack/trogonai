# Provider settings combinations

The provider-management contract distinguishes exclusive alternatives from
settings that coexist. The combination suite checks the finite domains below
through validation and binary roundtrips, preserving authored values, presence
and ordering.

This is exhaustive coverage of the listed finite domains. It does not enumerate
every possible identifier, URL, expression, model list, rule count or rule graph,
or establish that a provider implements every authored configuration.

## Exclusive alternatives

| Message and choice | Alternatives | Missing choice |
| --- | --- | --- |
| `CredentialPresentation.presentation` | Bearer token; API-key header | Invalid when the presentation message is present |
| `ProviderAuthenticationSpecification.method` | Subscription; passthrough; stored credential; no authentication; federation; managed OAuth 2.0 | Invalid when the authentication message is present |
| `ProviderEndpointSpecification.endpoint` | Network URL; deployment reference | Invalid when the endpoint message is present |
| `ProviderFederationConfiguration.target` | Anthropic; Google | Invalid when the federation message is present |
| `ProviderPublicJwks.source` | Inline public document; artifact reference | Invalid when the public-key message is present |
| `ProviderFederationPrincipal.selector` | Principal URI; principal-set URI | Invalid when the principal message is present |
| `ProviderDiscoveryMatch.match` | Whole provider; lab; family; explicit model IDs | Invalid when the match message is present |
| `ProviderManagementEntry.serving_state` | Admitted connection; managed service | Permitted, including an entry with only desired configuration |

Every arm is tested independently. Every pair of distinct arms is submitted in
both JSON orders and must fail parsing before shape validation. The explicit
inventory also checks the built descriptor so a new arm requires a deliberate
coverage update.

Collision tests establish descriptor membership and parse each single-arm
control successfully. Required-choice cases also parse successfully before
validation, then assert the official validation rule ID and the structured path
of the missing group. Diagnostic wording does not identify the rejection.

An absent optional container differs from a present container with no selected
required choice. Incomplete inputs within a selected alternative remain
representable: blank endpoint input, an unconfigured key reference, incomplete
federation identifiers, an unconfigured managed OAuth connection reference, an
unchosen lab or family, and an empty model-ID draft. A present managed OAuth
connection reference must retain its complete typed connection and release pins;
its credential presentation is required even when the reference is absent.

Subscription remains a valid provider-specific choice using the client's own
subscription credential. Generic passthrough forwards caller-supplied credentials.
Both retain their published wire identities and client-owned credential
lifecycle. Managed OAuth 2.0 adds a typed connection whose credentials remain in
platform custody. Its reference and presentation do not grant permission to use
the connection or require changing an existing authentication choice.

Binary protobuf decoding follows standard last-arm-wins semantics when different
oneof tags occur on the wire. The suite exercises that behavior separately for
each group. A oneof does not itself reject conflicting raw binary tags before
decoding. Moving published fields into or out of a oneof would change that
interpretation and is not part of this contract update.

## Settings that coexist

| Settings | Relationship |
| --- | --- |
| Provider identity and authentication | A preset supplies defaults; its name does not establish execution support or prevent authoring another method |
| Endpoint and authentication | Independent specification fields; their presence does not approve endpoint access |
| Managed OAuth connection and presentation | A draft may omit the connection reference; the selected method still requires a credential presentation |
| Listed models and discovery | Independent fields, including an explicitly empty listed-model wrapper |
| Discovery match and release policy | Whole-provider, lab and family matches support dynamic or fixed selection; explicit model-ID matches cannot add new releases |
| Fixed saved models and rule conditions | The saved set and the predicate metadata can coexist |
| Rule conditions | Exclusion globs, capability allowlist, capability exclusions and references can all coexist |
| Capability groups | Types, API kinds, input modalities and output modalities remain independent dimensions |
| Provider formats and model overrides | Ordered overrides replace defaults for the first matching model, including replacement with an empty set |
| Output-token field and formats | Output metadata remains representable even when no Chat Completions format is selected |
| Profile, routing and pricing basis | Independent settings, including blank profile text, zero preference and disabled routing |
| Federation target and issuer | Independent values; blank identifiers are draft state and issuer spelling is retained |
| Public-key source, publication and principal selector | Separate alternatives that can coexist with condition text, mappings, key metadata, roles and setup instructions |
| Serving state and desired configuration | A serving-state alternative does not exclude desired configuration, routes, previews, setup information or probes |

Format sets express the enabled formats. An absent wrapper remains distinct
from an explicitly empty set. They are a typed settings model rather than a
copy of an external JSON map's omitted or explicitly false keys.

Editor visibility is not a schema exclusion. For example, an output-token
selection can remain in authored configuration after Chat Completions is
unchecked and its control disappears. An empty provider format set can also
coexist with a model override that enables a format.

When a specification declares required features and selects managed OAuth 2.0,
its declarations must include
`provider_management.authentication.managed_oauth2.v1`. Omitting the declarations
or supplying an empty list remains representable draft state. This shape check
does not implement an OAuth flow, credential refresh or connection admission.

## Federation setup consistency

When a setup projection includes its target configuration, its condition and
claim-mapping expressions must name that target's evaluation environment:
Anthropic claims or Google assertion. The opposite known environment is an
inconsistent projection. Regression cases first demonstrated that the former
schema accepted these mismatches, then verified rejection after the constraints
were added.

The checks are presence guarded. They do not require completed target IDs, infer
credential access, force a public-key publication mechanism, or prohibit public
guidance whose configuration has not yet been supplied.

## Executable coverage

| Domain | Cases exercised |
| --- | --- |
| Canonical configuration product | 3,456: authentication method × endpoint kind × listed-model presence × discovery mode/presence × default-format presence × override presence × output-limit presence/choice |
| Format subsets and output limits | 4,096: every subset of the ten format identities crossed with output-limit omission and its supported choices |
| Routing, profile and pricing-reference product | 54 |
| Oneof alternatives | 22 arm roundtrips; 54 ordered JSON collisions; required-choice omission; binary last-arm-wins behavior for every group |
| Public setup alternatives | Both key sources × both principal selectors × both publication destinations |
| Conditional drafts and observations | Blank authoring inputs, known-empty collections, false and zero values, both override orders, and serving-state/observation coexistence |
| Authentication and federation fixtures | Presentation and reference presence; header prefixes; all absent/blank/populated target-ID combinations; issuer presence/schemes; public helper combinations; environment mismatches |
| Managed OAuth 2.0 fixtures | Optional draft connection; complete typed reference; required presentation; reference-value violations; raw-token property rejection; feature declarations; advertised capability |
| Selection fixtures | Match/release boundaries, every advanced-condition subset, overlapping allow/exclude metadata, saved fixed sets, draft references and format/pricing coexistence |

Run the repository check:

```sh
mise run check:provider-management
```

The equivalent combination-test target is
`//tests/proto:provider_management_combinations_test`. It uses the same pinned
Buf executable and offline dependency cache as the existing contract checks.
The task also validates the schema fixtures and runs the known-value binary
roundtrip suite. These are representation and shape checks; contextual reference
evaluation and provider execution remain separate boundaries.

Structured semantic reports come from the pinned, development-only Protovalidate
library. Binary descriptors preserve custom validation options before the
descriptor registry is constructed. New negative fixtures use
`expectedViolations` records with rule IDs and structured field paths; legacy
display-text assertions remain separate from semantic classification. Parse,
rule-compilation and evaluation errors cannot count as expected violations.

Observation tests assert restored JSON keys directly for absent, false and zero
values. The generic roundtrip comparator still supports intentionally implicit
fields elsewhere; that allowance cannot hide loss of explicit presence in these
observation fields.
