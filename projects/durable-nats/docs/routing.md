# Origin and worker routing

The request envelope's `workflow:origin` contains the full application origin.
It selects the engine's physically isolated state. Subject tokens route that
request to a partition; they do not replace the origin in the envelope.

## Request subjects

Origins whose UTF-8 representation is at most 1,024 bytes retain the existing
`workflow.requests.<base64url-nopad(origin)>` subject. Longer origins use
`workflow.requests.h1=<digest>`, where `digest` is the URL-safe, unpadded base64
encoding of SHA-256 over the complete UTF-8 origin. The `=` marker cannot occur
in the legacy unpadded base64 token.

The bounded representation keeps legal origins within the broker's default
control-line budget. The `workflow.requests.*` stream and partition transform
continue to match either form. Timer and cron delivery use the same request
subject helper as clients, so they return to the originating state partition.

## Worker subjects

Ordinary worker groups retain `workers.<group>`. Groups longer than 1,024 UTF-8
bytes use `workers.w1=<digest>` with the same digest encoding. A group starting
with `w1=` also uses the digest form, even when short, so it cannot impersonate
another group's generated routing token. Task targets use the `nats://` address
form of that exact worker subject.

Upgrade servers, SDKs, and workers together before using long origins or the
reserved worker prefix. Stop older writers before a deployment starts using
bounded origin storage keys. Keep the full origin and group in application
configuration; a digest token cannot reconstruct them.

## Origin storage compatibility

Origins up to the routing threshold retain their base64 storage key. New longer
origins use `origin.<sha256-hex(origin)>`. An existing legacy key remains
authoritative, including its tombstone. Finding both physical heads is an
ambiguity that the loader and cleanup reject.

State roots and referenced chunks are read through the leader, including the
root revision check after loading a chunked generation.

A long legacy key can make even a lookup request exceed a small broker payload
cap. Authority checks use a single leader lookup when its serialized request
fits the known cap. Otherwise, including when the cap is unknown, they scan
matching roots through the leader with bounded memory and small requests. Each
attempt examines the complete captured sequence range, without a key-count
cutoff. Presence and absence both require a stable stream identity, leader,
history mode, and sequence boundary before and after the scan.

With the default single-revision history, that boundary follows matching roots,
so clock and chunk writes do not invalidate the scan. Buckets retaining older
revisions use the stream-wide append boundary. Sustained matching-root writes,
or other writes with retained history, can exhaust bounded retries and return
a retryable CAS conflict. Quiesce those writes and retry if recovery cannot
progress. The application-state payload budget remains unchanged. See
[`Upgrade timer storage`](timer-recovery.md) for deployment and recovery steps.

## Cross-language contract

The server and SDKs share the vectors in
[`conformance/routing_subjects.json`](../conformance/routing_subjects.json).
They include UTF-8 byte boundaries, origins that differ only at the end, and
the reserved worker prefix. Rust, TypeScript, and Python expose request subject
helpers; Elixir sends requests over HTTP and shares the worker subject rule.

## Function-version admission and routing

A run or child may record the deployment version of the function that is
allowed to run it. The version lives in the promise tag
`workflow:fn-version`, separate from `workflow:fn`. It is an opaque,
case-sensitive string matching `[A-Za-z0-9_-]{1,64}`; the engine never orders
or parses it. A promise without the tag is legacy and keeps the behavior
described above. Evidence:
`function_version_tag_is_validated_at_promise_creation`,
`nested_create_paths_reject_an_invalid_function_version` in
[version admission tests](../tests/version_admission_test.rs).

`workflow:fn-version` is not a `ctx.version` marker. `durable-nats versions
check` selects promises tagged `workflow:version=<change>` and ignores this
deployment tag, so a versioned run never looks like a branch marker. Evidence:
`function_version_tag_is_not_counted_as_a_change_marker`.

### Claim-time admission fence

`task.acquire` may carry an optional `declaration` list of
`{ "function", "version" }` pairs. A pair without `version` names the legacy
function. When the task's promise carries `workflow:fn-version`, the engine
requires a declaration containing the exact `workflow:fn` plus that version
before it changes any task state. A missing declaration or a list with no
matching pair returns status 409 with `data.reason` and `data.code` equal to
`version_mismatch`. The refusal leaves the task state, lease version, attempt,
and retry envelope untouched. Evidence:
`acquire_fence_refuses_a_missing_or_wrong_declaration_without_mutating`,
`acquire_declaration_vectors_match_the_engine`, and
`version_mismatch_refuses_before_a_v2_worker_can_acquire` in
[live version admission tests](../tests/version_admission_live_test.rs).

A legacy task ignores the declaration completely. The engine cannot know a
worker's legacy registry without breaking older workers, so a worker that
declares only versioned pairs can still acquire a legacy task; a worker that
serves both must declare both. Evidence:
`legacy_task_ignores_the_worker_declaration`.

`task.create` re-acquisition of an existing pending versioned task applies the
same fence, using the nested `promise.create` action's `workflow:fn` and
`workflow:fn-version` tags as the declaration. A missing or different function
or version returns the same 409 `version_mismatch` body before any timeout,
lease, or task mutation. A not-yet-due retry keeps its plain 409 conflict
first, and a legacy task ignores action version tags. Evidence:
`task_create_reacquire_fence_refuses_mismatched_action_tags_without_mutating`,
`task_create_reacquire_with_matching_action_tags_clears_parking`,
`task_create_reacquire_of_a_legacy_task_ignores_action_version_tags`, and
`task_create_reacquire_keeps_not_due_retry_conflict_before_the_fence`.

A worker may declare several versions in one list. Version strings are
compared by exact equality, so equal strings declared by workers in different
languages are equivalent. Evidence:
`version_matching_is_exact_and_case_sensitive`.

### Versioned subject and queue group

For a promise carrying both `workflow:fn` and `workflow:fn-version`, the
execute intent is published to the ordinary worker subject with the version
appended as one token: `workers.<group>.<version>`. The worker subscribes to
that subject in queue group `<fn>.<version>`. For example, group `orders`,
function `charge`, and version `v2` produce:

```text
subject:      workers.orders.v2
queue group:  charge.v2
```

Long groups and groups starting with `w1=` use the digest form first, then
the version token: `workers.w1=<digest>.v2`. The version syntax keeps the
appended token valid. The engine computes this address only while it builds
the execute intent from retained promise state, so a resume after suspension
recomputes the same address. The `workflow:target` tag is never rewritten, and
every untagged run keeps its current address byte for byte. Evidence:
`versioned_task_routes_to_the_versioned_subject_and_parks`,
`untagged_task_keeps_its_subject_and_has_no_parking`,
`resume_recomputes_the_same_versioned_subject`,
`long_worker_groups_use_the_existing_digest_form_before_the_version`,
`suspended_v1_run_resumes_on_the_v1_subject`, and
`version_transport_vectors_preserve_declaration_and_announce`.

### Parking and wake

A versioned task that has been dispatched and not acquired stays pending with
an unchanged lease version. Its task record carries a `parked` object:

| Field | Meaning |
| --- | --- |
| `reason` | `version_unavailable`. The engine has no subscriber counts, so this means no compatible worker has claimed the dispatch, not that capacity is absent. |
| `function` | The required `workflow:fn`. |
| `version` | The required `workflow:fn-version`. |
| `subject` | The execute subject, including the version token. |
| `dispatchCount` | Number of execute intents built for the current parking episode. It saturates. |
| `lastDispatchAt` | Engine time of the latest execute intent. |

`run.inspect` reports the same facts for the root or a child ID, with
`reason.kind` equal to `version_unavailable`, the function, version, subject,
dispatch count, and last dispatch time. A run whose child is parked reports
the child ID. Evidence:
`versioned_task_routes_to_the_versioned_subject_and_parks`,
`inspect_parks_are_bounded`, and
`parked_task_reports_version_unavailable_and_announce_wakes_it` in
[live version admission tests](../tests/version_admission_live_test.rs).

A worker announces itself with `worker.announce` (NATS) or
`WorkerService.Announce` (HTTP/Connect), carrying its group and the same
declaration list. The engine immediately re-offers parked tasks whose
required function, version, and derived subject match that announcement. The
declaration is a wake signal only; no roster is stored. One announce re-offers
at most 256 tasks and reports `truncated` when more matches remain. Repeated
announces rotate through older dispatches instead of starving the same
suffix. Evidence:
`announce_wakes_matching_parked_tasks_and_keeps_the_versioned_subject`,
`announce_reoffer_is_bounded_and_rotates`,
`announce_vectors_match_the_engine`, and
`parked_task_reports_version_unavailable_and_announce_wakes_it`.

Without an announce, a versioned task is re-offered by a fixed 30 second
backstop. The backstop replaces the ordinary retry interval for versioned
tasks; `nextRetryAt` still wins when an application retry is not due. Legacy
tasks keep the configured retry interval. The backstop timeout is armed in
the same origin transition as the execute intent. Evidence:
`versioned_task_routes_to_the_versioned_subject_and_parks`,
`untagged_task_keeps_its_subject_and_has_no_parking`, and
`resume_recomputes_the_same_versioned_subject`.

A declaration carries at most 256 pairs. A task record written before this
field existed decodes with no parking and keeps its previous behavior.
`engine.info` advertises `task.version_admission.v1` and
`task.version_routing.v1`, so an SDK can refuse to opt in against an engine
that lacks them. Evidence: `declaration_lists_are_bounded`,
`pre_change_task_record_decodes_without_parking`, and
`engine_advertises_version_admission_and_routing`.

Out of scope: a worker roster or registration inventory, operator adoption
of existing runs, dynamic registration after worker start, and version
ordering or automatic selection of a newer version.
