# Fit and adoption decisions for trogonai

Research snapshot: 2026-11-06. See [method and scope](method.md) and the [research index](index.md). The local comparison describes the captured baseline, before subsequent HYD implementation work.

## Decision

Keep trogonai's engine and authority model. Use Infinity as a reference for durable external-event ingress, active-work scheduling, subscription semantics, and measurement. Explore wire compatibility through an optional host adapter after the engine can safely suspend and admit later input without retaining the original execution resource.

This recommendation follows from verified local source, not a presumption that Rust needs another agent framework. trogonai already has journal cursors and epochs, explicit durable input IDs, queued follow-ups, worker claims, command receipts, child authority, typed component interfaces, observation replay, MCP owners, and bounded resource admission. The opportunity is to compose and extend these mechanisms around external events. It is not to recreate them under new names.

## Local architecture that must remain intact

### Portable core and host-owned effects

The repository instructions prohibit concrete filesystem, process, network, clock, and HTTP clients in core crates. They prohibit a runtime dependency in the core and require capabilities through host traits. Shared contracts must move down the crate graph rather than introduce cycles. The current core manifests and architecture support that division. Product Rust belongs under `trogonai`; migration tooling belongs under the separate pin kit. (F01; F02; F03; F31; F32.)

Infinity's core directly depends on Tokio and its RAP protocol crate includes a reqwest client. Directly embedding that stack in a core crate would change this boundary. An adapter in a platform/composition crate can use concrete networking and scheduling while the portable kernel works with typed envelopes, receipts, and effects. A serialization-only protocol dependency could be reconsidered after an actual dependency split, but should not be assumed from the crate name.

### A journal already exists

The `JournalStore` contract specifies atomic comparison of epoch and sequence, durable acknowledgement before success, exact retry of the most recent append, conflict on different bytes, fencing across takeover, bounded loads, and retention of append retry identity through checkpoints. It explicitly acknowledges that an error may have persisted bytes, requiring reopen rather than continued execution from an uncertain cursor. (F06:1-17; F06:117-226.)

The portable journal has bounded event size and retained input identities. Its replay seam states that restoring data does not dispatch calls or grant effect authority. The ACP `SessionJournal` serializes ownership, checks worker authority around effects, and separates opening a journal from running restored work. ([F08:1-39](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/portable_journal.rs); [F08:117-145](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/portable_journal.rs); [F10:21-76](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/session_journal.rs); [F10:119-144](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/session_journal.rs).)

Therefore “add persistence like Infinity” is the wrong backlog item. The useful item is “define external event admission and dispatch state using these existing acknowledgement semantics.” Preserve the difference between a durable input, conversational history, a recorded tool intent, an observation, and authority to execute.

### Worker takeover is stronger than queue order

`HandoffStore` requires an atomic durable claim and journal-epoch advance, exact retry receipts, checks at effect boundaries, bounded recovery, revocation notification, retained settlement receipts, and fail-closed handling of a backward authority clock. Its contract says externally dispatched effects cannot be rolled back or automatically replayed. (F07:202-279.)

The worker adapter drives retained open work or the oldest queued prompt under that claim. This is a natural starting point for an external-event activation API. A queue can wake a candidate worker; only the host claim should admit execution. Do not replace claims with a promise that only one consumer normally sees a FIFO group. ([F11:303-444](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/worker_handoff.rs).)

### Existing embedding already distinguishes restore from run

The embedding documentation defines `attach-journal`, `follow-up`, `pending-inputs`, `run-pending`, `reopen`, `resume`, and snapshotting. Reopen does not make a provider request or automatically redispatch an interrupted call. Queued work needs explicit execution under current authority. It also distinguishes transient command receipts from durable queue identity and explains indeterminate effects. ([F04:36-69](../../reference/harness/embedding.md); [F04:90-118](../../reference/harness/embedding.md).)

This is valuable prior design, not a blocker. A host scheduler may be authorized to perform explicit activation on behalf of a session, but an incoming callback must not silently acquire that authorization merely by naming the session. The external-event contract needs to bind ingress to an existing operation and admitted scheduling policy.

### Observation replay is separate from work replay

trogonai observations carry version, session, turn, and sequence. The embedding has bounded retained observation history and rejects invalid cursors. `durable_event_replay` binds a cursor to journal/session identity and a committed-history prefix, with bounded replay pages. These mechanisms address related but distinct lifetimes. ([F04:110-165](../../reference/harness/embedding.md); [F13:19-104](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-acp/src/durable_event_replay.rs).)

Infinity's synchronous observer boundary is a useful reference for attach races, but it should not replace sequence validation, prefix identity, redaction policy, or the separate durable work journal. A UI reconnect must never cause an external event to run again.

### The runtime is already selectively concurrent

The current `parallel_execution` implementation admits a leading read-only group and a leading subagent group. It uses tool-provided capacity, rejects provider-executed calls from local parallelism, and refuses parallel admission under authority or context conditions that make calls dependent. The leading-prefix rule preserves mutation dependencies. ([F14:198-306](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-agent/src/parallel_execution.rs).)

The architecture document's general statement that calls run sequentially is insufficient as a description of current code. Adoption should not be justified by saying trogonai lacks concurrency. It has bounded and semantically gated concurrency; Infinity adds a useful model for work that outlives a turn or process. Those are complementary problems.

### Child authority and MCP ownership already have typed seams

Child authority is resolved through canonical ancestry with generation checks and bounded retries. A child may not exceed parent permission. The scheduler persistence layer retains canonical capability scopes and locks instead of accepting arbitrary filesystem locators. ([F17:1-24](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/authority.rs); [F17:83-109](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/authority.rs); [`trogonai-harness-subagent/src/scheduler_persistence.rs`](https://github.com/TrogonStack/trogonai/blob/571b7d4f066cccba4b69fa88f40baec0ccdf6dd4/rsworkspace/crates/harness/trogonai-harness-subagent/src/scheduler_persistence.rs).)

The Wasmtime MCP broker retains selected tool snapshots at their native owner, sends typed commands, and exposes bounded operation/change streams with cancellation lifetimes. It carries connection, catalog, and authentication generations. These are richer concepts than the minimal MCP request bridge inspected upstream. ([F19:1-13](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/mcp_broker.rs); [F19:27-108](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-wasmtime-host/src/mcp_broker.rs).)

RAP support should be another admitted host service. It should neither bypass existing tool selection and approval nor regress MCP progress, interaction, catalogue, and cancellation handling.

## Capability comparison

| Capability | Infinity evidence | trogonai evidence | Decision |
| --- | --- | --- | --- |
| Durable logical thread | Reconstructed from conversation/state stores | Portable journal and canonical session storage | Reuse local storage and receipts |
| Commit-before-dispatch | History sync precedes action | Journal intents, results, recovery barriers | Preserve ordering; specify durable dispatch separately |
| Stale-worker exclusion | Per-group scheduling expectation in reviewed step path | Host-issued epochs and worker claims | Keep local fencing |
| Local idle reclamation | Router drops completed drivers | Guest/resource lifetimes and bounded owners | Measure exact retained state, then pilot reclamation |
| Long external waits | Callback resumes a later step | Queue/reopen/resume building blocks | High-value extension candidate |
| Subscription events | RAP inline or child projection | MCP subscriptions and durable queue primitives | Add a typed durable lifecycle only where missing |
| Callback duplicate identity | Fresh IDs for subscription callbacks | Stable input IDs and conflicts | Require a stronger ingress identity contract |
| Parallel tool work | Concurrent threads, one async call per completion slice | Leading read-only/subagent batches | Retain local dependency-aware batching |
| Human interaction | OAuth and user-choice callbacks | Permission observations and retained offers | Never translate remote choices directly into grants |
| Reconnect | Snapshot plus live observer | Versioned events and durable history cursors | Keep cursors; test attach ordering |
| Coding isolation | Git/jj sandbox per thread | Host execution, Docker and component boundaries | Explore explicit child output review separately |
| Local/serverless | Shared core with different deferral policies | Portable core and host-selected lifecycle | Make scheduling policy explicit and test parity |
| Deployment | Lambda, SQS, DSQL, DynamoDB, IAM | Native and Wasm hosts in inspected tree | Defer a cloud backend until a need and proof exist |

These are comparisons of inspected source and proposed fit. They are not measured capability rankings or performance results. No claim of complete RAP support or absence across every possible local extension is made. No RAP dependency was found in the inspected workspace manifests; the study is not a scan of all external integrations.

## Prioritized adoption decisions

### Adopt first: explicit external input and dispatch contracts

**Value:** survives a disconnected UI, terminated worker, or long remote operation without losing the causal relationship between accepted work and its result.

**Local landing points:** the journal input/intent model, worker handoff, ACP session journal, and typed embedding boundary. A platform adapter can translate a callback into one admitted durable input. Existing `JournalInput` currently models steer/follow-up placement; it is not automatically a correct wire container for arbitrary callback events. Design any extension with a version and old-fixture compatibility plan. (F08; F09; F10; F11; F22.)

**Gate:** prove durable acceptance before acknowledgement, stable exact retry, conflicting-payload refusal, takeover fencing, and no duplicate external effect across dispatch ambiguity. If the protocol producer cannot supply stable event identity, expose the weaker semantics rather than invent identity from payload text.

### Adopt next: measure and reduce idle execution retention

**Value:** lower footprint for many dormant sessions and long waits.

**Local landing points:** typed session resources, Wasmtime host state, MCP broker owner, journal caches, and resource budgets. Start with resource accounting rather than adding a router. Existing tests already count guest and owner lifetimes; extend those public seams to distinguish idle and externally waiting states. (F20; F26; F27; F29.)

**Gate:** releasing an execution resource must not cancel an admitted remote operation, release required subscription ownership, lose approval state, or accept an event twice. A finite memory improvement must be measured at equal retained history and equal work. If no significant resource is retained today, do not introduce a scheduler merely for conceptual similarity.

### Pilot: optional RAP interoperability

**Value:** reuse asynchronous tool services without requiring trogonai users to replace MCP or their host.

**Local landing points:** a platform networking service composed through the tool registry, host-owned endpoint configuration, and a typed callback ingress interface. Keep provider-specific `call_id` distinct from a host-issued operation identity. Authenticate both invocation and callback sides.

**Gate:** a harmless delayed read-only operation survives restart and reconnect with bounded resources and exact input identity. Mutation-capable tools stay out of the first pilot. Support should be opt-in, with unsupported capabilities stated explicitly.

### Improve: subscription lifecycle, deferral, and fairness

**Value:** callbacks can arrive independently without interrupting unrelated work or creating unlimited child agents.

**Local landing points:** durable input queue, subagent control/communication records, host subscription owner, and journal projection. Active/cancelling/closed states should be durable and bounded. Preserve actual arrival order even if the policy delays application.

**Gate:** duplicates, out-of-order delivery, final-event races, cancellation, process death, and concurrent user steering produce an agreed transcript and terminal state on both native and component paths.

### Improve selectively: observation and child-output workflows

**Value:** clients can detach and reconnect; child changes remain reviewable instead of disappearing with a thread.

**Local landing points:** current event journals and cursor projections for clients; a separate host-owned workspace/output integration contract for child changes.

**Gate:** reconnect never changes execution state, and child completion never implicitly mutates the parent worktree. Preserve explicit approval and normal Git publishing rules. Jujutsu can remain a future backend choice, not a dependency of the agent core.

## Transfers to reject or defer

**Replace the engine with Infinity.** No evidence establishes that this would improve the product enough to justify changing the host-capability model, replay contracts, or tool semantics. The transferable patterns are much smaller than the runtime.

**Treat history persistence as sufficient recovery.** The local journal already has richer acknowledgement and fencing semantics. Copying file snapshots or relying on split state/history commits would weaken that contract.

**Assume queue order grants authority.** Queue routing is scheduling. The host must still authorize the session, operation, owner epoch, endpoint, payload, and external effects.

**Use RAP's user or ancestor fields as grants.** They are locators and context. Host-derived identity and canonical ancestry remain authoritative.

**Turn all tool calls into callbacks.** Fast local tools and immediate control operations need not incur durable-network overhead. Keep the existing immediate path and a distinct externally pending path.

**Run every model tool call concurrently.** Current leading-prefix gating protects read-after-write and approval dependencies. Infinity's model stream deliberately dispatches only its first asynchronous call in a round, so it is not evidence for arbitrary parallel mutation.

**Introduce cloud deployment now.** A successful Lambda deployment would not prove local recovery, MCP completeness, Wasm compatibility, or external-effect safety. Resolve the portable contract and a local durable pilot before choosing cloud storage and queues.

**Adopt automatic child squashing or broad sandbox defaults.** Reviewable results and worktree isolation are useful; integration authority and process isolation need separate controls.

**Adopt a general Hydro dataflow runtime.** The reviewed core pattern does not need it. There is no evidence that a dataflow dependency would simplify the existing crate and host graph. Revisit only for a concrete distributed scheduling requirement.

## Decisions that need a product answer

The report recommends conservative defaults so research can proceed. Before implementation, settle whether callbacks may activate work automatically or only enqueue it for an authorized scheduler; whether native and hosted deployments promise identical deferral semantics; which external producer can supply stable delivery IDs; and whether detached operation lifetime is owned by a session, a durable host service, or an explicit operation resource.

Also settle the desired capacity and latency budgets, retention and data-deletion obligations, supported operating systems, and whether a remotely reachable callback ingress is a product requirement. These are tracked as actionable decisions, not reasons to stop the source study or guess at broad permissions.
