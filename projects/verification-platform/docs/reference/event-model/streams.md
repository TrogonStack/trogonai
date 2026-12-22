# Stream and command contracts

[Event Model](../../explanation/event-model.md) · [Views and processors](views.md) · [Scenarios](scenarios.md) · [Record contents](../contracts.md)

These are the verification portion of the [system Event Model](system.md). The [coordination contract](../coordination.md) extends the envelope and scope to the other platform decisions. Each table is also a set of Given / When / Then specifications. Read each row as “Given exactly this decision state and valid inputs, when this actor issues this command, then append this event.” Substitute the last column for a failing case. Reject with the stated reason. The logical stream stays unchanged. A final refusal uses the [receipt-only form](journal.md#record-forms) in the project feed. A rejected proof after independent evaluation is a business outcome and has its own event.

## Rules shared by the handlers

- Address one logical stream under `tenant/{tenant}/project/{project}`. Verification suffixes are `scope`, `claim/{claim}`, `task/{task}` and `check/{check}`. Use opaque scoped domain keys. New streams require absence. Local versions start at 1. A business revision, lease generation, check round and schema revision are independent of stream version.
- Every command carries a scoped command ID, target, expected version, semantic input digest, correlation and authenticated actor context. Verify access before disclosing a prior result. Same ID and same intent returns the original receipt even after expiry. Different intent with that ID is a conflict. Persist deduplication with the append or reconstruct it from the immutable command record. A recorded business refusal returns that same refusal on replay. A retry after a final conflict needs a fresh command ID. Preserve any original business guard. A broker deduplication window is insufficient. One JetStream publish guarded by the project filter stores the command result together with any event and work descriptors.
- The **Given** column defines a separate `<CommandName>State` for every command. Fold only the named facts from that stream. Never pass a dashboard or a full entity to a decision. **When** lists the business inputs in addition to the envelope. **Then** lists event type and payload. Unless explicitly supplied by the authority, fields come from the input or the indicated prior facts. IDs in payloads identify domain objects, never physical stream addresses.
- For every Claim change after proposal require the expected business revision `rev` and include it in the payload. For a revision change record both revisions. Each Task action after offer addresses the current attempt when one exists. Each Check terminal result inherits its request identity from its own history. Validate typed fields, units, bounded lengths, membership, content digests and scoped references before deciding.
- An application handler verifies external facts first and supplies immutable attestations to pure decisions. Examples include the current project grant, authorized budget, trusted time, independent identity, evidence packet, dependency versions and exact artifact hashes. Bind attestations to intent and revision, reject missing, stale or unverifiable ones. Never fetch another stream inside a fold. See [currency at the write boundary](views.md#currency-at-the-write-boundary).
- Retry a version conflict only after reloading, reauthorizing and deciding again. A changed business intent needs a new command. Time-sensitive grants require a trusted decision instant and an unchanged project head. Follow the [deadline limits](../coordination.md#why-this-is-a-transaction) and repeat authority checks before effects. The worker clock cannot extend rights.
- A `*_ref` names an immutable, scoped, digest-verified record. Store enough identity, deadlines, limits and outcomes in events to rebuild decisions and pending work without dereferencing a mutable service. The logical structured values below are captured data. Large evidence and diagnostics stay outside events. A missing object prevents use of its evidence.

## Project

Project owns the local policy history, including trust withdrawals. It does not own a global mutable budget. The owner approves project limits and permitted methods. Admission assigns a finite, nontransferable allowance to a claim revision. A shared host pool separately limits actual concurrency.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Absent | Owner · `RegisterProject` (name, source scope, policy) | `ProjectRegistered` (name, source_scope, policy) | Existing project or missing trust rules |
| Active policy digest | Owner · `ReplacePolicy` (prior digest, successor policy, reason) | `PolicyReplaced` (previous_digest, policy, reason) | Prior digest changed or successor allows a prohibited producer |
| Withdrawn reference set | Owner · `WithdrawEvidence` (receipt or issuer reference, reason) | `EvidenceWithdrawn` (target_ref, reason) | Unknown target or already withdrawn |

An immutable record contains the policy contents or its immutable reference plus the fields needed for replay. A policy binds permitted source roots, methods, environments, eligible principal classes, control and freshness rules, ceilings and access policy by digest. A replacement stops new work under the obsolete policy. Withdrawal is permanent for that evidence identity. A corrected result needs fresh checking. Retire a project operationally by replacing policy with a closed policy, stopping new grants and publication, preserving authorized historical reads.

## Claim

One stable question owns a sequence of immutable revisions. A proposal is pending until admitted or declined. An admitted revision may accumulate questions, splits, work grants and review decisions. It can be accepted, refuted, or closed as unproved. A review suspends use. A revision supersedes its predecessor without rewriting it. A new evaluation appends a new decision even if the conclusion is unchanged.

### Scope, uncertainty and decomposition

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Absent | Author · `ProposeClaim` (statement manifest, objective) | `ClaimProposed` (rev = 1, manifest, objective) | No quantified domain or no evidence requirements |
| Proposed revision, author, manifest digest | Reviewer · `AdmitClaim` (manifest digest, policy digest, allowance, rationale) | `ClaimAdmitted` (manifest_digest, policy_digest, allowance, rationale_ref) | Self-admission, unbounded spend or wrong manifest |
| Proposed revision, author | Reviewer · `DeclineClaim` (reason) | `ClaimDeclined` (reason) | Already admitted |
| Admitted, undecided revision and author | Reviewer · `StopClaim` (reason) | `ClaimStopped` (reason) | Already decided or wrong revision |
| Latest revision and manifest digest | Author · `ReviseClaim` (successor manifest, reason) | `ClaimRevised` (previous_rev, rev, manifest, reason) | Same inputs and no changed constraints, or stale predecessor |
| Admitted revision, requirement IDs and outstanding question keys | Resolver · `RequestPolicyDecision` (question key, affected IDs, examples) | `PolicyQuestionRaised` (question_key, affected_ids, examples_ref) | Empty scope or question already open |
| Open question and affected IDs | Domain expert · `RecordPolicyDecision` (key, interpretation, effect, rationale) | `PolicyQuestionAnswered` (question_key, interpretation_ref, effect, rationale_ref) | Unrelated answer or closed question |
| Admitted revision, statement digest and known route keys | Author · `ProposeDecomposition` (route, children, premises, argument, graph attestation) | `DecompositionProposed` (route, child_manifests, premise_map, argument_ref, graph_digest) | Ancestor cycle, duplicate route or unbound assumption |
| Pending route, author, argument digest and admission | Reviewer · `AdoptDecomposition` (route, matching implication receipt, graph attestation) | `DecompositionAdopted` (route, implication_ref, graph_digest) | Wrong child revision, circular closure or unchecked implication |
| Pending route and author | Reviewer · `DeclineDecomposition` (route, reason) | `DecompositionDeclined` (route, reason) | Route already adopted |

Only the registered claim owner or an authorized successor may replace an existing revision. Additional contributors propose splits against it without gaining revision rights. A stopped revision cannot authorize work or accept further results. A reviewer can stop an undecided revision even when investigation is suspended. Preserve open objections in its history. Resuming requires a successor revision and fresh admission.

A manifest contains the owner, source and input identities, statement, domain, assumptions, exclusions, required obligations, permitted alternatives, methods, controls and evidence policy. An interpretation has effect `clarifies` or `requires_revision`. The latter keeps affected work blocked until fresh admission. A new policy, source target, changed scope or replacement allowance requires a fresh revision. No attempt rights roll over.

### Funding, decisions and publication

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Active admission, permitted requirement or implication, affected holds, allowance, prior reservations by key | Resolver · `AuthorizeWork` (gap attestation, package, allocation) | `WorkAuthorized` (work_key, obligation, route, package, allocation, gap_ref) | Evidence already sufficient, held route, duplicate slot or insufficient balance |
| Admitted or decided revision, active decision if any, unresolved review keys | Impact processor · `RequireReview` (issue key, affected references, reason) | `ClaimReviewRequired` (issue_key, affected_refs, reason) | Duplicate issue or superseded revision |
| Open review issues, decision identity and relevant participants | Reviewer · `ResolveReview` (issues, resolution packet, disposition) | `ClaimReviewResolved` (issue_keys, resolution_ref, disposition) | Unexplained contradiction, conflicted reviewer or unknown issue |
| Admitted, undecided, required predicates and routes, holds, author, policy | Reviewer · `AcceptClaim` (complete decision packet) | `ClaimAccepted` (decision_ref, route, evidence_refs, binding_refs, dependency_pins, policy_digest, scope) | Missing child, unmet assumption, waived premise, pending required check, conflict or stale pin |
| Admitted, undecided, statement, holds, author, policy | Reviewer · `RefuteClaim` (decision packet, direct witness) | `ClaimRefuted` (decision_ref, witness_ref, violated_clause, policy_digest) | Witness addresses a mutant or child only |
| Admitted, undecided, holds, author, requirement IDs | Reviewer · `WaiveClaim` (unmet IDs, exception and rationale) | `ClaimWaived` (unmet_ids, exception_ref, rationale_ref) | Reproduced violation, unresolved conflict or empty exception |
| Accepted decision, scope, author, holds and publication history | Reviewer · `PublishGuarantee` (decision, audience, signed approval, current dependency attestation) | `GuaranteePublished` (publication_key, decision_ref, audience, approval_ref, dependency_pins) | Contributor approval, withdrawn evidence, expanded scope or existing active publication |
| Active publication key and decision | Reviewer · `WithdrawGuarantee` (key, reason) | `GuaranteeWithdrawn` (publication_key, decision_ref, reason) | Already withdrawn or wrong publication |

`RequireReview` suspends an admitted or decided revision immediately. Resolution with `reevaluate` returns it to undecided when the last issue clears. Resolution with `revise` keeps it blocked for replacement. Neither restores an earlier publication. A reviewed decision needs fresh approval for a new publication. Historical withdrawals remain visible. A mistaken decision is superseded by review, never deleted.

An exception documents why the reviewer stopped pursuing work. A waived claim cannot fulfill another premise. Publication is confined to the approved project audience in the pilot. A second project may inspect an explicitly shared candidate only when policy permits. It must establish its own binding and obtain fresh authorization before relying on it. An independent reviewer can perform acceptance and publication as separate deliberate actions. Neither is implied by a passing check. A decision packet enumerates participants, requirements, bindings, route, controls, receipts, dependency closure, checker authority, policy, objections and rationale. The reviewer must be independent of the proposal, contributions and check attestations.

## Task

Use a deterministic key over project scope, claim identity and revision, route, obligation, package input digest and independence slot. Allocate slots only from the admission. Repeated resolution of the same gap cannot mint another slot. A new attempt reuses the same task. A new input or allowance needs a new revision. Each task package fixes eligible holders, submission type, method inventory, required check slots and limits.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Absent | Dispatcher · `OfferTask` (valid work grant, package) | `TaskOffered` (work_key, grant_ref, package, allocation) | Mismatched grant, stale admission or existing task |
| Available after offer, return, release or expiry, eligible class, prior generation, remaining attempts and deadline | Contributor · `TakeTask` (holder, requested duration) | `TaskLeased` (attempt, generation, holder_id, expires_at) | Occupied, expired budget, prohibited environment or wrong class |
| Live lease, holder, generation, expiry and maximum end | Contributor · `RenewLease` (attempt, generation, requested end) | `TaskLeaseRenewed` (attempt, generation, expires_at) | At expiry, non-extension, over limit or wrong holder |
| Live lease, holder, generation and expiry | Contributor · `ReleaseTask` (attempt, generation, reason, optional note) | `TaskReleased` (attempt, generation, reason, note_ref) | Former holder or already submitted |
| Live lease, generation and expiry | Coordinator · `ExpireLease` (attempt, generation, expected expiry, trusted instant) | `TaskLeaseExpired` (attempt, generation, expired_at) | Timer for old expiry or time before expiry |
| Live lease, holder, generation, expiry, package digest and submission type | Contributor · `SubmitWork` (attempt, generation, package digest, validated upload) | `WorkSubmitted` (attempt, generation, submission_key, artifact_ref, package_digest, kind, notes_ref) | Late, second different hand-in, missing bytes or switched inputs |
| Submitted attempt, expected slots, prior authorizations, per-slot limit and deadline | Coordinator · `AuthorizeCheck` (submission, slot, round, verifier profile, optional prior interruption) | `CheckAuthorized` (submission_key, slot, round, check_key, profile, deadline, predecessor_ref) | Duplicate round, skipped round, same principal, cap reached or predecessor still live |
| Submitted attempt, required slots, outstanding grants and remaining attempts | Coordinator · `ReturnTask` (terminal check packet, reason) | `TaskReturned` (attempt, check_refs, reason) | Pending check, valid witness, conflicting results or no remaining attempts |
| Submitted attempt, required slots and latest authorized rounds | Coordinator · `ConcludeTask` (terminal check packet, outcome) | `TaskConcluded` (attempt, check_refs, outcome) | Incomplete support, unverified witness, inconsistent packet or conflict |
| Nonterminal phase, attempt if any and grant | Coordinator · `RetireTask` (stop authority, reason) | `TaskRetired` (attempt if any, authority_ref, reason) | No stop reason or already terminal |

A release, expiry or return makes work available only if budget remains. A prior holder may contribute again under a new attempt if independence rules allow it. A lease consumes an attempt permanently. A renewal cannot extend the absolute task deadline. Submission consumes the lease and fixes one package. Retry of an interrupted check spends a check round on the same submission. A rejected or inconclusive submission can lead to another contributor attempt. A failed approach may be left as a note when releasing. A note cannot count as evidence.

Only a complete supporting packet or an independently confirmed in-scope witness can conclude a task. Join the required authorized checks before deciding. Quarantine contradictory results for review. A terminal task never reopens. Retirement on cancellation, exhaustion, obsolescence or review ends outstanding rights. Preserve late evidence as history and route credible contrary evidence for evaluation. New work after exhaustion requires explicit readmission with a new allocation.

## Check

Each authorized tuple of submission, required slot and round has one check key. A requested check has one terminal outcome. If a processor stops after authorization and the grant expires before dispatch, a coordinator can record a timeout directly against the original submission, generation, slot and round. This closes the missed dispatch without inventing a verifier request or consuming another allocation. A new round starts a different stream. The verifier may record only the outcome permitted by its method profile.

| Given / minimal state | When / actor and input | Then / recorded payload | Reject example |
| --- | --- | --- | --- |
| Absent | Dispatcher · `RequestCheck` (check grant, immutable submission, expected inventory, checker identity) | `CheckRequested` (check_key, grant_ref, submission_key, artifact_ref, manifest_digest, inventory, profile, verifier_id, deadline) | Unauthorized verifier, altered bytes or duplicate key |
| Requested with profile, deadline and assigned verifier, or an expired undelivered authorization for the current submission | Coordinator · `ReportInterruption` (timeout, cancellation or runner failure, diagnostic) | `CheckInterrupted` (reason, diagnostic_ref) | Early timeout without failure or already terminal |
| Requested, deadline, assigned verifier, target, inventory and controls | Verifier · `RecordSupport` (verified receipt and scope) | `ClaimSupportVerified` (receipt_ref, method, scope, obligation) | Wrong theorem, absent control, empty inventory or weaker scope |
| Requested, deadline, assigned verifier, statement and target | Verifier · `RecordRefutation` (reproduced witness, clause and receipt) | `CounterexampleVerified` (receipt_ref, witness_ref, violated_clause, scope) | Cannot replay witness or addresses a different target |
| Requested, deadline, assigned verifier and submission contract | Verifier · `RejectSubmission` (defect and diagnostic) | `SubmissionRejected` (reason, diagnostic_ref) | Environmental failure or unsupported allegation |
| Requested, deadline, assigned verifier and expected inventory | Verifier · `RecordInconclusive` (partial observation, missing inventory, reason) | `CheckInconclusive` (observation_ref, missing_items, reason) | Complete decisive result or invalid submission format |

An immutable submission may require multiple slots, such as a proof and a mutation control. Each slot has its own inventory, authorized verifier and round counter. The entire trusted decision-time interval must fall before the deadline. A competing interruption changes the project head and forces a new decision. The coordinator reconciles a lost response before interrupting. A timeout racing a verdict can win only once. A later contradictory artifact cannot overwrite a terminal check. Submit it to the impact processor as a reason to review and independently reproduce it under new authority.

## Example event record

This decoded example combines an accepted journal message with the metadata obtained from JetStream on readback. The previous message matching this project had sequence 80. The local Task has only one preceding event. The subject ends in `task.h`. The message authorizes no external call.

```json
{
  "metadata": {
    "event_id": "evt-42",
    "stream_id": "tenant/demo/project/scheduler/task/h",
    "stream_version": 2,
    "sequence": 84,
    "recorded_at": "2026-12-16T10:00:00Z"
  },
  "record": {
    "project_position": 19,
    "previous_sequence": 80,
    "previous_digest": "example-prefix-digest",
    "expected_stream_version": 1,
    "decision_time": "2026-12-16T10:00:00Z",
    "result": { "status": "accepted", "event_id": "evt-42", "stream_version": 2 },
    "work": []
  },
  "context": {
    "event_type": "TaskLeased",
    "schema_version": 1,
    "command_id": "take-H-1",
    "intent_digest": "example-request-digest",
    "actor_kind": "agent",
    "issued_at": "2026-12-16T10:00:00Z",
    "produced_at": "2026-12-16T10:00:00Z",
    "actor_id": "worker-finch",
    "correlation_id": "removal-r1",
    "causation_id": "take-H-1"
  },
  "payload": {
    "attempt": "A1",
    "generation": 1,
    "holder_id": "worker-finch",
    "expires_at": "2026-12-16T10:15:00Z"
  }
}
```

The IDs and digests are illustrative. The writer supplies the logical identity, version, predecessor link and decision. JetStream supplies the assigned sequence and recorded time. The proposed envelope follows the [issuer and times design](../../../../../docs/adr/0069-event-envelope-records-issuer-and-times.md) for issued, produced and first-recorded time. Context identifies the event contract, initiating principal, instant and causality. A dispatcher acting on behalf of a holder needs a verified delegation. The holder in the payload receives the right. Keep authorization credentials, raw logs, conversations and private inputs out of public views. Preserve compatible optional additions, use a distinct type for incompatible semantics, and stop affected folds on unknown required facts. No transport subject, workflow identifier or schema version doubles as a claim revision.
