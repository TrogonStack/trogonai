# What the verification tooling must deliver

Atlas is intended to turn a conversation about behavior into an Event Model,
recorded decisions and implementation obligations. Lean, TLA+ and execution
checks contribute evidence to those obligations. The Scheduler is the worked
example used to develop that capability.

A useful product result must preserve the chain:

```mermaid
flowchart LR
    R["Requirement and decision"] --> O["Verification obligation"]
    O --> M["Model theorem or exploration"]
    O --> C["Original implementation"]
    M --> B["Correspondence and assumptions"]
    C --> B
    B --> E["Scoped evidence and unresolved work"]
```

## Preserve the requirement

The [requirements report](../how-to/trace-requirements.md) keeps a committed
Given/When/Then rule beside its check IDs, implementation references,
assumptions and explicit unknowns. It is a read-only authoring aid in the
existing repository CLI. It can show missing check or implementation links,
or a check that has no evidence yet, without halting inspection of the other
requirements.

The manifest is not an attested Atlas export or a journal-authorized domain
decision. It provides a portable traceability surface while those integrations retain
their separate acceptance criteria. Existing projects can continue to use
the CLI without a requirements manifest.

## Keep each assurance boundary visible

| Capability | Current boundary | Remaining obligation |
| --- | --- | --- |
| Requirement traceability | Declared rules, version 3 matched proposition bindings, committed source references and validated local observations | Establish the rule's meaning and its applicability to the implementation |
| Lean and TLA+ checks | Named theorems or a declared explored model | Connect the representation to the behavior of the original code |
| Source-connected Scheduler proofs | Supported compiler-derived definitions with explicit trusted contracts | Discharge the remaining translation, library and storage premises |
| Native journal codec checks | Finite generated executions and compiled mutation controls | Discharge the codec properties required by the agreed claims |
| Direct Rust verification | A bounded constructor lane and a blocked factory prototype | Qualify the affected backend and accept the original-code proof within its declared domain |
| Composed system behavior | Existing protocol models, source projections and integration observations | Bind storage, cancellation, external effects and progress assumptions for the claimed system |

A source hash identifies the referenced bytes. It does not prove what
those bytes mean. A green model check does not establish that the application
implements the model. Linking several successful checks does not prove the
implication from them to a requirement.

## Keep backend work scoped

The factory-verifier discrepancy blocks claims that rely on that backend.
Its qualification belongs to that proof path. It does not replace the
product roadmap or prevent independent work on domain discovery,
traceability, model checks and honest evidence reporting.

For every delivery, identify the user capability added, the original source
and checks it uses, the correspondence still trusted and the remaining
unknowns. A failed or unsupported path must remain visible. An opt-out
requires its own reviewed decision; an unanswered question is not an opt-out.

## Inspect the original Atlas source

The [supported origin inspector](../how-to/inspect-atlas-origin.md) associates a declared requirement with an authenticated Scheduler scenario using the existing adapter and an independent issuer pin. It preserves the model, slice and scenario identities and source artifact hashes. A retained owner record is not a new native checker run, and the association does not supply an approval or a correspondence proof.

The [native raw-manifest inspector](../how-to/inspect-native-atlas.md)
loads explicitly ordered files through the pinned Atlas client in a
standalone tool workspace. It retains typed entities without converting
their states into local decisions. This layer is unattested.

The [trusted native-origin inspector](../how-to/inspect-native-atlas-origin.md)
verifies a signed bundle against an independently pinned issuer and
retains an exact native Decision, CommandSlice and local scenario beside
a declared requirement. Signed-text membership is issuer-attested. The
trusted native inspector checks entity kind, exact identity and
owner-computed content hash against the SnapshotEntry records; Python
validates the returned mapping's consistency and retains the selected
entries. An explicit `--check-storage-keys` invocation also checks the
exported entries against the owner's canonical storage key codec and
retains the selected key subjects. Default imports preserve opaque keys.
The whole stored snapshot ID remains unchecked in default and key-only
modes. A separately supplied complete GetSnapshotIdResponse and full native
catalog-entity manifest view can be checked with paired `--snapshot` and
`--snapshot-manifests` inputs: owner-derived semantic hashes and canonical
keys reconstruct the signed CURRENT root and count, while the exported
closure must be an exact subset. This matches the supplied full
catalog-entity view covered by the owner API, rather than every physical
JetStream or KV row. Operational and revision rows, etags, transport and
durability are outside the match. The report retains body receipts rather
than dumping unrelated catalog bodies. This binds supplied artifacts; it
does not observe a live database, verify history or prove the original
implementation. Native Decision states do not grant local approval or a
verification opt-out.
The native owner's bundle-authentication and consistency verification
runs during inspection. By default, model-analysis results remain retained
input. An explicit `--analyze` invocation with a feature-enabled inspector
runs the owner's model/strategic and model-local scenario validators over
the exported closure with builtin types. The report retains exact examined
subjects and all findings; it requires coverage of the selected slice and
scenario. This supplies bounded native model analysis, with no full server
RPC parity, local approval or original Rust implementation proof.

## Next product boundaries

[Version 3 bindings](../how-to/bind-formal-statements.md) enforce that each
declared obligation names the exact independently pinned Lean proposition.
This mechanical match does not decide whether a requirement has been
mathematically discharged. The remaining integration must establish the
reviewed Atlas rule's meaning and connect it to admissible implementation
evidence. Keep proof, model exploration, finite tests, assumptions,
counterexamples and missing evidence distinct.

The [existing work items](../../_TODO.md) retain the requirements for typed
evidence import, source applicability, composition, product exports and
deployment. Completing a Scheduler regression check advances its own
boundary; it does not complete the reusable Atlas workflow.
