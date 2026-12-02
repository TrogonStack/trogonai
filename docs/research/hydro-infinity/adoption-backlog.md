# Adoption backlog

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md).

This is the research requirements baseline, with HYD identifiers retained for
implementation and verification. Unchecked items specify acceptance criteria;
they are not a live inventory of missing functionality. Implementations added
after the research date must be assessed against the actual code, test receipts
and supported host profile.

For HYD-11, the selected scope is a portable host adapter and local restart,
relocation and refusal conformance first. Cloud provider selection and deployment
remain separate work. Component provenance, process cleanup, MCP owner cleanup,
cold startup and complete frozen verification remain independent acceptance
requirements. See [method and scope](method.md) for the evidence boundary.

## Sequence and ownership

| ID | Capability | Priority | Depends on | Suggested owner |
| --- | --- | --- | --- | --- |
| HYD-01 | Existing-contract inventory and product decisions | Start here | None | Kernel and host maintainers |
| HYD-02 | Durable external inbox | Foundational | HYD-01 | Session/journal and host boundary |
| HYD-03 | Durable dispatch and ambiguity handling | Foundational | HYD-01, HYD-02 | Tool runtime and persistence |
| HYD-04 | Authenticated RAP adapter and wire scope | Pilot | HYD-02, HYD-03 | Platform integration |
| HYD-05 | Subscription identity, lifecycle and deferral | After ingress proof | HYD-02, HYD-03 | Host owners and scheduling |
| HYD-06 | Bounded fair activation scheduler | Measure before replacing anything | HYD-01, HYD-02 | Host runtime |
| HYD-07 | Explicit suspension and owner transfer | Only if measured benefit exists | HYD-02, HYD-03, HYD-06, HYD-09 | Component/session owners |
| HYD-08 | Observation attach and reconnect conformance | Targeted improvement | HYD-01 | Embedding and output |
| HYD-09 | Reproducible capacity and latency benchmarks | Begin baseline early | HYD-01 | Performance and host owners |
| HYD-10 | Reviewable child workspace output | Separate product extension | HYD-01 | Tooling and VCS host |
| HYD-11 | Portable host adapter and local relocation conformance | Local conformance first | HYD-02, HYD-03 and fresh destination authority | Host integration |
| HYD-12 | Source refresh and protocol maintenance | Before importing or shipping | Chosen adoption scope | Maintainer/release owner |

No owner assignment or delivery date is implied by these role suggestions. Effort is likely smallest for inventory and measurement harness reuse, larger for a new durable ingress, and largest for remote mutation or multi-host relocation. Exact estimates need a scoped design and current code inventory.

## HYD-01: Existing-contract inventory and product decisions

**Why:** avoid creating a parallel journal, scheduler, or authority path because Infinity uses different names. (F04; F06; F07; F08; F18; F21.)

Implementation and design checklist:

- [ ] Map current native and component paths for queued input, journal acknowledgement, tool intent/result, worker claims, event replay, MCP ownership, and resource cleanup at the chosen implementation revision.
- [ ] Decide whether external events may automatically activate a session or only enqueue work for an authorized scheduler; specify stopped-session behavior.
- [ ] Decide the supported producer identity and ordering contract, including what happens when a RAP server cannot supply a stable delivery ID.
- [ ] Decide ownership of a remotely pending operation after session drop, UI detach, worker expiry, and host restart.
- [ ] Set measurable target workloads and budgets for queued bytes, active operations, resident memory, callback acknowledgement, and wake latency.
- [ ] Decide whether native and step-style hosts promise the same deferral policy, or document explicit differences.
- [ ] Produce a small contract-level design with crate/WIT direction and compatibility impact; keep existing wire/session formats intact unless a versioned extension is justified.

Verification checklist:

- [ ] Bind the inventory to source hashes and distinguish committed files, uncommitted changes, and built artifacts.
- [ ] Trace actual public entry points rather than relying on architecture prose alone, especially selective tool parallelism and worker recovery.
- [ ] Check that proposed new types/resources do not duplicate an existing authority or receipt with different semantics.
- [ ] Agree on the E1 acceptance scenario and an observable failure before product implementation begins.

Done when a future implementer can identify exactly which mechanism is reused, which contract changes, and what the first experiment must show. Research pointers: fit/decisions and adoption design documents.

## HYD-02: Durable external inbox

**Why:** accept a result when there is no resident agent, without losing exact retry identity or giving message fields execution authority.

Implementation checklist:

- [ ] Design a versioned admitted-event envelope with producer, operation/subscription, delivery identity, exact payload binding, and host-resolved scope.
- [ ] Choose a journal extension or a host-owned inbox with an explicit atomic consumption/reconciliation rule.
- [ ] Persist receipt and payload before acknowledging success; retain exact retry and conflicting-payload behavior.
- [ ] Bound encoded/decoded bytes, pending identities, artifacts, nesting and content count before expensive work.
- [ ] Make notification of ready work reconstructible from durable state so notification loss cannot lose accepted input.
- [ ] Preserve old portable-journal fixtures and prevent external results from being disguised as unrestricted user text.

Verification checklist:

- [ ] Run E1 through real native and built-component boundaries with total guest teardown and process restart.
- [ ] Run E2 for exact retries, changed payloads, identical legitimate events, checkpointing and capacity exhaustion.
- [ ] Inject persisted-but-unacknowledged append and require reopen of the same identity.
- [ ] Refuse cross-session, unknown-operation, cancelled-subscription and unregistered-producer input before provider activity.
- [ ] Verify cleanup and memory bounds at full queue capacity and after restart.

Done when durable acceptance and one logical consumption survive restart with current authority, without silent loss or an automatic side-effect replay. Sources: F06-F12, F23-F25; experiments E1, E2, E4.

## HYD-03: Durable dispatch and ambiguity handling

**Why:** a committed call is not proof that it was sent, and a lost POST reply is not proof that it failed.

Implementation checklist:

- [ ] Bind each external operation to a host-issued identity, exact request digest, admitted endpoint and current effect authority.
- [ ] Integrate dispatch attempt/acceptance/reconciliation state with existing journal intent and result barriers.
- [ ] Support a controlled idempotent service/status contract for the first pilot.
- [ ] Keep indeterminate outcomes explicit when a remote service cannot prove acceptance or absence.
- [ ] Preserve current worker fencing and stop new dispatch after revocation; do not claim it recalls already sent effects.
- [ ] Define cancellation, terminal completion and cleanup as separate facts where necessary.

Verification checklist:

- [ ] Run every E3 crash boundary and inspect the independent remote effect table.
- [ ] Retry the same operation and payload, then conflicting payloads, before and after takeover.
- [ ] Use a non-idempotent fixture to prove ambiguous recovery does not redispatch as a fresh operation.
- [ ] Ensure recorded tool results are not rerun when a later call in the batch remains unresolved.
- [ ] Retain actual RED/GREEN exits, journal prefixes, remote receipts and reconciliation states.

Done when the exact operation can be recovered or honestly reported as indeterminate across the network boundary. Sources: U03, U12, F07-F11, F23; experiments E3, E4.

## HYD-04: Authenticated RAP adapter and declared wire scope

**Why:** test interoperability without replacing MCP or importing concrete networking into the core.

Implementation checklist:

- [ ] Keep listener, HTTP client, credentials, endpoint configuration and scheduler in a platform/composition layer.
- [ ] Decide whether to wrap the existing protocol crate at that layer or pursue a serialization-only split; inspect dependencies before selecting it.
- [ ] Define supported toolset, invocation, callback, media, status and cancellation behavior against the pinned spec.
- [ ] Authenticate producers and callbacks, bind identities to registered pending operations, and constrain outgoing destinations and redirects.
- [ ] Keep the first tool read-only, explicitly configured, and capable of stable operation/delivery identity.
- [ ] Route accepted work through existing tool admission, permissions and journal paths; refuse unsupported capabilities.
- [ ] Preserve MCP as an independent capability and state the bridge's supported MCP feature matrix.

Verification checklist:

- [ ] Run E7 wire fixtures including malformed, oversized, conflicting and unauthorized inputs.
- [ ] Prove authentication and byte limits at the actual outer ingress boundary, including middleware and reverse proxy if used.
- [ ] Test lost acknowledgement, non-2xx, alternative 2xx policy and callback retry behavior through E2/E3.
- [ ] Verify no raw body, token or credential reaches logs, model context or user output.
- [ ] Run required core Wasm portability and component provenance checks after any contract change.
- [ ] Verify existing MCP progress, cancellation, interaction and resource behavior remains intact for the declared surface.

Done when one delayed harmless operation survives teardown and restart through the real adapter with exact identity and bounded authority. Sources: U09-U12, U25, U32-U36, U41, F01, F19.

## HYD-05: Subscription identity, lifecycle and deferral

**Why:** subscriptions are persistent relationships, not repeated results or permission to create unlimited children.

Implementation checklist:

- [ ] Obtain stable event identity from a controlled producer/gateway or state explicit weaker delivery semantics.
- [ ] Persist establishment, active generation, final, cancellation, expiry, renewal and terminal tombstone behavior.
- [ ] Keep credentials and subscription ownership in host services that survive the intended execution suspension.
- [ ] Separate progress, terminal results, independent triggers, child reports, steering and permission responses.
- [ ] Define bounded durable deferral, application order, optional coalescing and fair drain policy.
- [ ] Make inline/child behavior a host policy rather than an unchecked callback instruction.
- [ ] Define cleanup and retention/deletion for subscriptions that outlive their conversation or remote owner.

Verification checklist:

- [ ] Run E5/E6 on native and component/step-style paths with the same input schedule.
- [ ] Verify duplicate, out-of-order, final/cancel, expiry, credential rotation and post-close callback behavior.
- [ ] Kill the process with deferred work and prove terminal events are retained.
- [ ] Fill subscription and child budgets; verify explicit backpressure and no noisy-producer starvation.
- [ ] Confirm synthetic transcript projection cannot invoke a reserved real tool or broaden authority.

Done when the lifecycle survives idleness/restart and callbacks cannot resurrect revoked work. Sources: U07, U09, U35, F08-F11, F17-F21.

## HYD-06: Bounded fair activation scheduler

**Why:** cheap idle identities do not prevent event bursts from exhausting memory or provider concurrency.

Implementation checklist:

- [ ] Inventory the current activation mechanism before introducing a new router or task pool.
- [ ] Schedule ready identities through existing worker claims, serializing one session while allowing bounded unrelated work.
- [ ] Define distinct budgets for queued bytes, loaded histories, model calls, tools, children, owner resources and receipts.
- [ ] Define fairness, per-session quantum, completion priority and retry backoff.
- [ ] Make overload return a typed refusal or durable deferral rather than a successful acknowledgement followed by loss.
- [ ] Keep executor-specific implementation outside the portable core.

Verification checklist:

- [ ] Run B3 and E4 under controlled bursts and takeover.
- [ ] Prove every permit is released on completion, refusal, cancellation, drop, panic and persistence error.
- [ ] Test same-session serialization and unrelated-session progress through the public runtime.
- [ ] Measure the scheduler against the present implementation at equal workload and authority strength.

Done when pressure remains bounded and independently queued work receives service within the agreed budget. Sources: U04-U05, F07, F18, F20-F21.

## HYD-07: Explicit suspension and owner transfer

**Why:** ordinary session drop currently cancels work; releasing memory safely requires a distinct lifecycle if the operation is meant to continue.

Implementation checklist:

- [ ] Select which concrete execution resource should be released based on HYD-09 measurements.
- [ ] Define the suspension barrier and host transfer of remotely pending operation/subscription ownership.
- [ ] Persist all admitted input, pending intent and continuation evidence before releasing the worker or guest.
- [ ] Require fresh claims and current authority on activation; retain old receipts as evidence only.
- [ ] Keep explicit cancel, detach, suspend, close, host shutdown and worker expiry semantics distinct.
- [ ] Version any new component resource/API contract and preserve existing drop semantics for current callers.

Verification checklist:

- [ ] Run E1/E4 with no surviving guest, stream producer or old execution claim.
- [ ] Verify remote work survives intended suspension but stops or reports uncertainty under explicit cancellation.
- [ ] Measure memory released, wake latency and teardown time through B1/B2.
- [ ] Verify pending approvals, artifacts and subscription ownership survive only where the contract says they should.
- [ ] Re-run built-component lifecycle/resource acceptance with fresh artifact provenance.

Done when suspension has a measured benefit and an observable contract distinct from cancellation. Sources: [U05:321-364](https://github.com/hydro-project/infinity/blob/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/crates/infinity-agent-core/src/system/local/driver.rs#L321-L364), F04, F10-F12, F20, F26-F29.

## HYD-08: Observation attach and reconnect conformance

**Why:** a usable background agent needs reconnect without changing work execution or losing the attach boundary event.

Implementation checklist:

- [ ] Inventory existing event journals and durable cursor projections before adding another replay format.
- [ ] Define snapshot-to-live sequencing and bounded retention for each client-facing surface.
- [ ] Keep observation, committed-history and work-inbox cursors separate.
- [ ] Retain exact pending interaction identity and consumer-side redaction policy across reconnect.

Verification checklist:

- [ ] Run E8 across streaming, tool completion, reasoning, permission requests, cancel and compaction.
- [ ] Reject wrong-session, future, stale-prefix and beyond-retention cursors as specified.
- [ ] Verify reconnect/replay never activates queued work or repeats an external effect.
- [ ] Check bounded producer/reader resources and cleanup on disconnect.

Done when the client sees an ordered allowed projection while the execution state remains unchanged by replay. Sources: U13-U14, F04, F12-F13.

## HYD-09: Reproducible capacity and latency benchmarks

**Why:** the 75,000-agent claim describes an upstream idle workload, not trogonai active Wasm or real-tool capacity.

Implementation checklist:

- [ ] Define equivalent scripted model/tool workloads, fixed retained history, active fractions and session categories.
- [ ] Reuse existing built-guest/owner lifetime observers and add missing counters at public seams.
- [ ] Separate idle, subscribed, pending external call, active stream, local process, MCP owner and suspended guest measurements.
- [ ] Capture RSS, guest memory, stores, resources, owners, queue/artifact bytes, CPU and cold/warm phase timing.
- [ ] Retain raw measurements, hardware/tool versions, source/component identity, actual exits and stop thresholds.
- [ ] Define product budgets before using results as release gates.

Verification checklist:

- [ ] Run B1/B2/B3 with repeated equal workloads and appropriate warm/cold controls.
- [ ] Verify the synthetic tool does not accidentally run real builds or external providers.
- [ ] Check slopes across history sizes and active fractions; account for fixed caches and allocator retention.
- [ ] Report failures, overflow and teardown separately from successful latency samples.
- [ ] Reject unsupported comparisons between local synthetic work and deployed real providers.

Done when the measured tradeoff can justify adopting, rejecting or narrowing the scheduler/suspension work. Sources: U08, F26-F29.

## HYD-10: Reviewable child workspace output

**Why:** per-thread code isolation is useful, but child completion and integrating its changes are separate actions.

Implementation checklist:

- [ ] Decide whether this is a product requirement independently of RAP adoption.
- [ ] Design a host-owned output identity with base revision, isolated workspace, patch/artifact digest and validation receipt.
- [ ] Preserve output after child close without automatic squash, commit or publication.
- [ ] Require explicit integration authority and exact base/preimage validation.
- [ ] Keep VCS backend choice separate from portable core; Jujutsu remains optional.
- [ ] Retain process, filesystem, environment and egress controls independently of worktree isolation.

Verification checklist:

- [ ] Run E9 in a disposable repository with real Git operations and separate child/parent workspaces.
- [ ] Test stale base, conflicting children, symlink boundaries, ignored/untracked content and failed integration cleanup.
- [ ] Verify close/cancel does not delete unintegrated output or mutate the main checkout.
- [ ] Verify child test claims are distinguishable from actual validation receipts.

Done when a child's result can be reviewed and explicitly applied without an implicit parent mutation. Sources: U38-U40, U45, F28.

## HYD-11: Portable host scheduling and relocation

**Selected scope:** portable host adapters and local conformance first. Cloud
deployment remains a separate decision because it adds infrastructure,
credentials, remote lifetime and operational acceptance beyond the local event
contract.

Local implementation checklist:

- [ ] Bind journal access, runtime construction and execution to host-admitted capabilities.
- [ ] Reconstruct retained durable work without activating it during reopen.
- [ ] Define destination admission, source fencing, immutable transfer identity and prefix digests.
- [ ] Require fresh destination authority and reconcile partial or lost acknowledgements.
- [ ] Refuse incompatible versions, unsupported host capabilities, changed prefixes and stale ownership.
- [ ] Preserve input and dispatch uncertainty without automatically repeating external effects.

Local verification checklist:

- [ ] Prove restart and relocation through the public host adapter with retained input and exact operation identity.
- [ ] Demonstrate actual lost-reply and stale-worker behavior, including races between preparation and admission.
- [ ] Fault each transfer phase and prove no simultaneous active authority or silent orphaning.
- [ ] Verify that reopening, callbacks and observation reconnect cannot grant execution authority.
- [ ] Test exact retries, conflicting transfer identities, destination refusal and unchanged retained work after refusal.
- [ ] Keep same-store conformance, independent-process behavior and component behavior distinct in the receipts.

Future deployment criteria:

- [ ] Identify a hosted workload and deployment owner before selecting a provider.
- [ ] Choose queue/storage semantics using the proven inbox/claim/dispatch contract.
- [ ] Design durable deferral so local/cloud behavior is intentional.
- [ ] Run deployment-specific authentication, queue visibility/redelivery, storage failure, timeout and dead-letter acceptance.
- [ ] Run B4 with equal measured workloads and actual provider, storage, queue, artifact and external-worker costs.

The local scope is accepted when restart, transfer, refusal and uncertainty
contracts pass under fresh authority. Cloud readiness requires separate
operational proof. Sources: U18-U22, U37, U46.

## HYD-12: Source refresh and maintenance

**Why:** dependency boundaries, protocol behavior and upstream source can change after this pinned study.

Maintenance checklist:

- [ ] Before importing code or a crate, recheck the exact upstream commit, manifest, dependencies, API surface and relevant fixes.
- [ ] Track any local protocol subset or extension and decide how producer event identity interoperates with future upstream changes.
- [ ] Refresh research into a new dated evidence set rather than overwrite the original hashes and findings.
- [ ] Keep local internal source/provenance notes out of published content unless separately sanitized and authorized.

Verification checklist:

- [ ] Diff the bounded upstream paths used by the chosen feature and update the claim/experiment ledger.
- [ ] Run protocol fixtures against the exact selected version rather than assume a crate version proves compatibility.
- [ ] Preserve the source and complete verification receipts for the final implementation revision.

Done when the selected implementation has clear provenance and an owned compatibility policy. Sources: U28 and the source registry.

## Direct Rust package entry point

This follow-up requirement extends the original research baseline: another Rust package should be able to call the production trogonai runtime through a small public facade. See [the direct Rust embedding proposal](direct-rust-embedding.md). This is a proposal, not a completed SDK.

- [ ] Define the facade's supported host profile, public value types, local-executor ownership and permission/cancellation behavior.
- [ ] Compose the production session runtime behind simple system/session/run entry points without exposing ACP server setup.
- [ ] Provide a separate external Rust consumer that imports only the supported facade and host adapter, drives an offline real turn and validates its typed outcome.
- [ ] Prove streaming progress, exact command retry, interaction-required behavior, bounded backpressure and abandoned-run cleanup.
- [ ] Verify feature/MSRV/portability and dependency boundaries before publishing installation instructions.
- [ ] Expose durable continuation only for host profiles whose actual restart/effect-retention/owner-transfer acceptance is complete.
