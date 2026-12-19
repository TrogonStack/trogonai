# Follow one missing check from question to publication

[Event Model](../explanation/event-model.md) · [Commands](../reference/event-model/streams.md) · [Failure cases](../reference/event-model/scenarios.md)

Use this as a tabletop exercise. The scheduler files and local command are real. The approvals, IDs, digests, budgets, receipts and screens are illustrative. [Run the local command service](../how-to/run-platform.md) for an executable example with synthetic actors.

## Ask a question that can be checked

An author using Atlas writes “Can a removed schedule run again?” A reviewer points out that replay, concurrent storage and an external operation already dispatched are different questions. The author opens the following claim in project `scheduler`.

| Field | Entry |
| --- | --- |
| Claim | `removal`, revision 1, input manifest `S1`, policy `P1` |
| Statement | On one ordered schedule stream, after removal, every well-formed finite suffix keeps the projected lifecycle deleted and resume with the same ID is rejected |
| L | Check the [source-linked Lean result](../../../scheduler-proof/README.md) including `removalPreventsResume`, a reachable successful resume, expected mutations and exact extraction inputs |
| B | Bind that projection to S1, known states, well-formed events, normal return and the trusted compiler, Charon, evaluator and projection |
| H | Also exercise the [production decision scenario](../../../hydro-verification/tests/decisions.rs) over all of its finite client orderings and check its assertions |
| Exclusions | Concurrent appends, failover, broker delivery, queued jobs and effects already in progress |
| Decision rule | L with B establishes the conditional statement. H is a mandatory independent execution check. A contradiction blocks acceptance. H alone cannot establish the universal statement |

If the author also needs the dispatched-effect promise, open a separate claim with examples. Until its meaning is known, route it to a domain expert. That uncertainty should never stop the narrower question.

## Read the events in order

Each row is one accepted record in the [JetStream project journal](../reference/event-model/journal.md). The number after each logical stream key is its own local version. The journal also includes command results and work descriptors. A command reads its validated inputs through the same project head and appends one fact to its logical history. A competing project decision invalidates the prepared publish.

| Stream and version | Who acts and why | Command → event | What becomes possible |
| --- | --- | --- | --- |
| Project scheduler / 1 | Owner allows pinned local producers | RegisterProject → ProjectRegistered | Authors can select this project |
| Claim removal / 1 | Author submits the statement above | ProposeClaim → ClaimProposed | A reviewer can inspect scope. No work yet |
| Claim removal / 2 | Reviewer approves P1, deadline and 40 compute minutes | AdmitClaim → ClaimAdmitted | Resolver can evaluate the obligations |
| Claim removal / 3 | Resolver finds L and B admissible in this exercise, H absent | AuthorizeWork → WorkAuthorized | Reserve 40 minutes for one H package. The dispatcher owes an offer |
| Task H / 1 | Dispatcher consumes the authorization | OfferTask → TaskOffered | H appears on the local work desk |
| Task H / 2 | Finch takes H at 10:00 UTC | TakeTask → TaskLeased | Attempt A1, generation 1, due 10:15 |
| Task H / 3 | Finch hands in package F at 10:09 | SubmitWork → WorkSubmitted | Submission U1 exists. Lease ends. Nothing verified yet |
| Task H / 4 | Coordinator reserves the first independent run | AuthorizeCheck → CheckAuthorized | A durable request for slot H, round 1 exists |
| Check X / 1 | Dispatcher supplies the approved verifier | RequestCheck → CheckRequested | Verifier reads F and S1 independently |
| Check X / 2 | Verifier reproduces the required scenario | RecordSupport → ClaimSupportVerified | Receipt R supports H within its finite bounds |
| Task H / 5 | Coordinator accounts for every required slot | ConcludeTask → TaskConcluded | Task H is finished with support. Claim still awaits decision |
| Claim removal / 4 | Reviewer checks L, B, R, controls, pins and objections | AcceptClaim → ClaimAccepted | Decision D1 applies to S1 under P1 |
| Claim removal / 5 | Independent reviewer explicitly approves internal reuse | PublishGuarantee → GuaranteePublished | G1 is discoverable with assumptions and exclusions |

Pause after Claim version 3. If the dispatcher crashes here, what has the worker received? Nothing. On recovery, the dispatcher sees an authorization without an offer and creates Task H. If it crashed after Task version 1, the same operation finds the existing offer. A refreshed page can never create another task.

## Inspect what Finch receives

The offer is an invitation to obtain a temporary right to submit. Taking it returns the grant separately from the immutable task contents. This simplified teaching package uses readable aliases in place of canonical digests.

```json
{
  "work_key": "H",
  "claim": "removal",
  "rev": 1,
  "obligation": "finite-removal",
  "route": "direct",
  "slot": "primary",
  "input_manifest": "S1",
  "policy": "P1",
  "producer": "hydro",
  "filter": "removal_stays_terminal_across_client_interleavings",
  "environment": "local-only",
  "initial_state": "created",
  "clients": [
    ["Pause", "Resume", "Pause", "Resume"],
    ["Remove", "Create", "Pause", "Resume"]
  ],
  "expected": {
    "matched_tests": 1,
    "executions": 70,
    "final_state": "deleted",
    "removal_events_per_execution": 1,
    "checks": ["typed outcomes", "event identity", "replay"]
  },
  "limits": {
    "attempts": 2,
    "lease_minutes": 15,
    "check_rounds_per_attempt": 2,
    "worker_compute_minutes": 10,
    "verifier_compute_minutes_per_round": 5,
    "deadline": "2026-12-16T12:00:00Z"
  },
  "prior_notes": [],
  "deliverable": "scenario observation or reproducible counterexample"
}
```

The allocation reserves worst case `2 × (10 + 2 × 5) = 40` compute minutes. Wall-clock lease time also allows packaging. The sample limits illustrate accounting and are not runtime measurements. A slow build can exhaust this allocation. No retry can charge another claim.

Finch receives controlled access to S1, the scenario, tool pins and instructions. The approved producer maps the filter to the [existing local command](../../../../docs/how-to/verify-scheduler-with-hydro.md).

```sh
mise run verification:hydro removal_stays_terminal_across_client_interleavings
```

The worker may report an unavailable compiler or release with notes. A task requiring a new proof or model would allow a candidate patch against named files. For this reproduction task, changing the assertions or the producer is outside the grant.

## Inspect the hand-in

Finch stages output bytes, reads back their hashes and submits a manifest. The command binds U1 to A1 and the current grant. Its receipt only acknowledges custody. The independent verifier starts from the trusted package and retrieves these bytes by digest.

```json
{
  "attempt": "A1",
  "generation": 1,
  "package_digest": "package-H",
  "kind": "scenario-observation",
  "artifact_ref": "F",
  "contents": {
    "input_manifest": "S1",
    "producer": "hydro",
    "scenario": "removal_stays_terminal_across_client_interleavings",
    "toolchain_ref": "toolchain-1",
    "generated_library_ref": "library-1",
    "raw_output_ref": "log-1",
    "reported_executions": 70
  }
}
```

For a witness, include the smallest failing order, expected and actual typed responses, initial state and replay steps. For Lean, hand in theorem source, exact statement, pinned imports and proposed proof or split. For TLC, hand in the module closure, configuration, expected properties and trace. A worker's own “passed” field is never an input to the verdict.

## Decide whether to close the task

The independent verifier checks the package, subject, checker and permitted environment. It rebuilds or validates the approved inputs, runs the named scenario, captures its own inventory, log and outcomes, then publishes a receipt after verifying all referenced bytes.

Each list has four ordered positions. Choosing which four of the eight positions come from the left gives 70 orderings. The [test](../../../hydro-verification/tests/decisions.rs) reports the execution count and asserts more than one execution. The proposed importer additionally checks the exact scenario, input lists, exhaustive mode, successful completion and expected count. A count alone cannot establish distinct orderings. Trust in the enumerator remains an explicit assumption unless a separately verified ordering inventory is available.

| Independent observation | Check result | Work and claim consequence |
| --- | --- | --- |
| Correct scenario, complete enumeration, all assertions and controls satisfied | ClaimSupportVerified | Conclude H. Review the full decision packet |
| Process succeeds with zero selected tests | CheckInconclusive | Return H for correction if funded. Never publish |
| Wrong source or altered assertion in F | SubmissionRejected | Return H for a fresh attempt. No counterexample |
| Runner dies before output is complete | CheckInterrupted | Authorize a fresh round on U1 if funded. No new contributor needed |
| Reproducible violation on S1 | CounterexampleVerified | Preserve the precise violated clause. Review any conflicting Lean evidence and the mapping before deciding the parent |

## Try to reuse the answer

A second consumer in the same project asks about already dispatched operations. G1 excludes them, so the answer is “unresolved.” A change to a dependency of B leaves the original proof available for its original inputs, while the consumer needs another binding. A changed assertion in H requires reevaluating H. A withdrawn checker identity suspends every dependent decision until review. Historical receipts remain visible.

To expand the claim beyond serialized decisions, [follow a stale resume through the backend](../explanation/backend-verification.md#follow-a-contested-append). The storage test observes an interleaving that this Hydro scenario cannot express.

To test the design, replay the [failure scenarios](../reference/event-model/scenarios.md) using the same keys. To run real producers today, follow the [local check guide](../how-to/first-check.md).
