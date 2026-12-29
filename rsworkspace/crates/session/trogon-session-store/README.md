# Session creation, execution attempts, delegation and turn messages

This crate records Session creation, execution attempts, child delegation, user messages and
assistant starts and outcomes using the canonical Session protobuf facts
and decider stream traits. The caller owns launch and child scheduling.

`SessionRuntime` requires a `SessionAdmission` owner and a `SessionFactCodec`.
The application must supply authenticated caller and current resource policy,
registered immutable plan admission, original source authority, and canonical
sealed-content authentication bound to the Session key, concrete event type
and event identity. The crate supplies no permissive admission adapter or
plaintext production codec. The public test fixtures provide synthetic policy
and randomized envelopes, so those tests do not prove production authority or
cryptography.

## Creation and recovery

`create_session` consumes original `CreateSession` bytes and a stable
`CommandId`. It writes the concrete `SessionStarted` fact under `NoStream`.
`dispatch_delegation` consumes original `DispatchDelegation` bytes. It writes
`DelegationDispatched` under the exact parent head, retaining the original
child plan, checkout and optional candidate. Coordinator dispatch requires a
nonterminal parent and current owner authorization. It has no implicit Ready
prerequisite.

`recover_child` reads the original acknowledged parent dispatch and rechecks
current target admission. It copies the retained original nested encodings into
an atomic `[SessionStarted, ParentLinked]` batch under `NoStream`. The parent
fact's stable identity derives the child command identity. Duplicate success
requires the original creation prefix's event identities, concrete types and
exact original plaintext, including candidate presence and lineage, to match.
A failed precondition or duplicate identity receipt alone is insufficient.

After any append error, complete authenticated original-content evidence can
prove that the intended creation or dispatch already exists, even when another
reconciler sealed the same originals with a different nonce. Returning an
observed result does not attribute the write to the completing call. A completed
bounded read with no acknowledged occurrence returns `AppendUnknown`.
Authentication, source, authority and storage failures retain their typed
errors and also leave any preceding append unresolved. None causes an
automatic append retry. This rule applies to these stored intent facts and
makes no claim about external side effects.

Original source and admission leases remain live across sealing, persistence
and reconciliation. Their original deadlines and withdrawal futures remain in
force. Reauthorization cannot extend an already-held lease or the operation's
15-second deadline.

## Record an execution attempt

Give the execution service its own authenticated principal. A plan reader
cannot start a runner. Implement `ExecutionAttemptAuthority` for launch and
Ready, and `AttemptEndAuthority` for retirement. The managed plan adapter
delegates these decisions to `ManagedAttemptWriter` and
`ManagedAttemptEndWriter`. Each decision needs a live lease in addition to
the Session source and plan leases.

1. Call `start_execution_attempt` with the original `StartExecutionAttempt`
   bytes. Check the caller, host claim and launch measurements against the
   execution inventory in the admission owner. The result includes the
   SHA-256 digest of the recorded `ExecutionAttemptStarted` plaintext.
   Use that digest for supervisor attestation. The command and event use
   different field numbers for the host evidence.
2. After verifying the supervisor's publication against the exact start,
   call `mark_execution_attempt_ready` with the original
   `MarkExecutionAttemptReady` bytes. The Ready owner receives the original
   start bytes and must authenticate the claim independently.
3. On failure, cancellation or termination, call `end_execution_attempt`
   with the original `EndExecutionAttempt` bytes. A successor must use a
   fresh ID, the next number and the retired attempt's ID as predecessor.

Each transition writes at the observed stream position and reads back the
sealed history under the original leases. A receipt reports the observed
head. Retry an uncertain write with the same original bytes and authority.
Start and Ready retries require the same active attempt. An end retry
requires the same retired attempt with no successor. Retiring an attempt
does not close the Session or authorize any retry of a model request.

## Source and lifecycle limits

The supported history contains Session genesis, optional creation-time parent
lineage, delegation dispatches, child-delegation reservations, ordinary attempt
start, Ready and end facts, user messages, assistant starts and outcomes
after Ready, and Session terminal facts. Attempt fold checks preserve the monotonic attempt number,
exact predecessor, immutable plan and Ready-after-start relationship. The
admission owner receives the original attempt and Ready bytes. A Ready
reference alone cannot establish attestation.
Checkpoint restoration and other event families are refused by this profile.

`ReadyAttemptEvidence::new_turn_starts()` returns authenticated
`AssistantMessageStarted` facts for turns first seen in the current Ready
attempt. Ending an attempt clears its starts from the result. Message IDs
remain unique across the Session, and another start on a prior turn cannot
make it a new turn. Use `pending_turn_starts()` for managed dispatch.
It excludes turns with any start whose authenticated event ID does not
match the current attempt, even if the fact arrived after replacement.
It also excludes settled turns and turns with disputed outcomes.

## Record a single text turn

After Ready, call `SessionRuntime::record_user_message` with the authenticated
principal, Session key, current attempt ID, plan digest and original
`RecordUserMessage` bytes. The input requires a `UserMessageAuthority`
lease. Supply one nonempty text block, a user role, a creation timestamp
and a canonical non-nil message UUID. Omit citations, model and token usage.
Wait for confirmation before starting the generation with the same turn ID
and a distinct assistant message UUID.

`ReadyAttemptEvidence::prompt_digest(turn_id)` returns SHA-256 of the
exact UTF-8 text. The projection preserves whitespace and excludes
unrecorded turns, prior attempts and competing prompts, even if distinct
messages carry identical text. Keep this digest inside the authorization
boundary. A short prompt can be guessed from its digest.

Call `SessionRuntime::start_assistant_message` with the authenticated
principal, Session key, current attempt ID, plan digest and original
`StartAssistantMessage` bytes. The single-generation profile accepts a
fresh turn and a canonical non-nil UUID as the message ID. It requires
a separate `AssistantStartAuthority` lease alongside live source and
plan leases. The receipt is the observed stream position. Provider
access still requires a grant and live policy checks.

The event ID binds the Session subject, command type, issuing attempt,
message UUID and batch index. The writer appends with `Any` and reads
back the authenticated bytes under the same leases. Retry an uncertain
write with the same attempt and exact original bytes. Changed bytes or a
second message of the same role on a known turn conflict. Concurrent distinct starts
can both reach storage under `Any`. The single-prompt gateway refuses
ambiguous turns. Identical deliveries collapse on replay, and a delayed
write after the attempt ends cannot establish a new generation.

## Record a terminal result

Use `SessionRuntime::record_assistant_outcome` with the authenticated
outcome writer, Session key, current Ready attempt ID, plan digest and
one of the following commands.

- `AssistantOutcomeCommand::Complete` takes original
  `CompleteAssistantMessage` bytes. Supply the same message ID, turn ID
  and model as the start, the assistant role, one nonempty text block,
  a creation timestamp and the end-turn finish reason.
- `AssistantOutcomeCommand::Fail` takes original `FailAssistantMessage`
  bytes with the same message and turn IDs, a known failure reason and
  no free-form detail. Only record a failure the runtime can establish.

The outcome owner authorizes the original result independently on every
attempt, including retries. The writer checks for a matching start and
confirms the winning result by reading back the sealed history. Concurrent
completion and failure commands can both append with `Any`. The first
valid result in stream order wins. `assistant_outcome(message_id)` reports
that result. `has_outcome_anomaly(message_id)` flags an orphan, mismatch
or late competitor. An identical redelivery preserves the first result.
An uncertain provider response alone cannot establish a failure.

This profile does not yet support a full conversation history.

## Storage limits and recovery

Use `SessionStreamProfile::open_writer` for an authorized writer and
`open_read_only` for a reader. Both require an existing protected stream
and snapshot bucket. Configure workload permissions separately.

The native resolver validates the current protected stream configuration on
each access. The lifecycle reader accepts at most 1,024 facts, a 64 MiB aggregate
sealed history, 262,144 bytes per sealed fact and 131,072 bytes per original
plaintext fact. Plans remain bounded to 65,536 bytes. Unknown fields, repeated
singular fields, unsupported history and invalid digest material are refused.

Parent and child writes occur on separate subjects. Recovery checks the exact
parent source before and after child creation, but those checks are not a
cross-stream transaction. `SourceChanged`, authority loss or another
post-append error may leave a durable child creation. Such a child has no
execution attempt or Ready authority. Reconcile the original operation and
identity before any further action. Do not manufacture a new command identity
to bypass an uncertain result.

Execution launch, Ready production and attestation verification, cascade and
rewind reconciliation, operation settlement, privacy overlays, snapshots and
full Session-store conformance remain outside this profile.

## Validation

Run the crate tests from the Rust workspace:

```sh
mise exec -- cargo test -p trogon-session-store -- --test-threads=1
```

The tests use isolated NATS containers. When the Docker default bridge lacks
capacity, `TROGON_SESSION_TEST_NETWORK` may name an existing dedicated Docker
network for these fixtures. Hosted CI uses the default fixture network.
