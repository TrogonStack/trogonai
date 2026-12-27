# Replay semantics

The contract every durable-nats SDK implements for replaying a durable function: how a resumed run matches its stored children, what happens when it does not, how an interrupted effect is reported, how code changes are versioned, and how a run is replayed offline for debugging. The SDKs implement these rules using ordinary promises and tags.

## Journal

A durable function's journal is the set of promises whose ID starts with its own promise ID:

| ID | Kind | Created by |
|---|---|---|
| `<parent>/<seq>` | Child (step, rpc, detached, sleep) | Every `ctx` call that claims a sequence number |
| `<parent>/version/<change_id>` | Version marker | `ctx.version` |
| `<parent>/inflight/<n>` | In-flight marker | The worker, before running a function registered as not idempotent |

The layout above uses `/` as written by the Rust, Python, and Elixir SDKs. An SDK may keep its own established separator (the TypeScript SDK uses `.`) because a journal is only ever read by the SDK that wrote it; what every layout must guarantee is that marker IDs never collide with child IDs or the child probe. Changing an SDK's layout breaks its in-flight runs.

`<seq>` starts at 0 and increases by one per call in the order the calls are made. Version and in-flight markers never consume a sequence number, so adding them to existing code does not shift the IDs of existing children.

On every attempt the worker loads the journal by probing `<parent>/0`, `<parent>/1`, ... until the first 404. Both settled and pending children are kept. The number of children found is the journal length.

A batched `promise.get` can include later children in `journalTail`. If the
reply exceeds the NATS payload limit, the server drops both that tail and
`journalComplete`. The TypeScript worker also ignores a completion flag
without a nonempty tail from older servers. It checks the next position so
an interrupted, non-idempotent step cannot look like a new call.

## Call identity

Every child records which call created it, using tags it already carries:

| Call | Identity |
|---|---|
| `step`, `rpc`, `detached` | The function name: `workflow:fn` when the child carries it, otherwise `workflow:target` (SDKs that put a routing address in `workflow:target` record the name in `workflow:fn`) |
| `sleep` | `workflow:timer` equals `true` |
| `now`, `random` | `workflow:fn` equals the reserved name `durable-nats:now` or `durable-nats:random` |
| `flush` (Rust SDK, used by the Wasm runtime) | `workflow:fn` equals the reserved name `durable-nats:flush`; the child only carries a batch of recorded values in its param headers |

Names starting with `durable-nats:` are reserved; registering a user function with such a name is rejected.

A stored child that carries neither identity, such as one written before these rules existed, is not checked.

When a call claims `<parent>/<seq>` and a child with that ID exists (from the loaded journal, or returned by an idempotent `promise.create`), the SDK compares the identity of the call with the identity stored on the child before using the child in any way.

## Arguments

A call that passes arguments (`step`, `rpc`, `detached`) writes the tag `workflow:args` on the child it creates: the lowercase hex SHA-256 of the arguments encoded as JSON, taken before any base64 or encryption step. Each SDK canonicalizes its encoding so equal arguments always produce the same digest; the digest is only ever compared by the SDK that wrote it.

On replay, after the identity check passes, a stored child carrying `workflow:args` whose digest differs from the digest of the current call's arguments is a divergence. A stored child without the tag is not checked.

## Duplicate deliveries

The server publishes `execute` messages on core NATS, so the same message can arrive more than once, for example when the server restarts between publishing and clearing its outbox. A worker identifies a delivery by the task id and the task version in the message and keeps the deliveries it is handling in a set, removing an entry when the attempt ends with any outcome. A message for a delivery already in the set is dropped without calling `task.acquire` and without running the function. A redelivery with a higher version is a new attempt and always runs. Every SDK worker follows this rule.

## Unconsumed journal

When a durable function returns, with a value or an error, the SDK compares the last sequence position it claimed with the journal length. Stored children past that position mean the code took a shorter path than the stored run, and that is a divergence: the expected identity is the first unconsumed child's, and the found identity is "returned". Version and in-flight markers are not part of the journal length and never trigger it. The check applies to inline children as well as to the root. It is skipped when the function ended because a context call failed transiently (a server error, network error, or timeout): the call never reached the stored child, so the failure is reported as itself and the task is released for retry, never as a divergence.

### Server, network and timeout failures

A context call or journal load that fails with a server error, network error, or timeout is infrastructure failure, not a failure of the function. Once an attempt has seen one, the attempt is aborted and its outcome is never settled, whatever the function does afterwards:

- The worker releases the task without consuming the retry policy, the same as a transient error.
- If the function caught the failure and returned a value or raised another error, that outcome is discarded and the task is released, so the attempt retries instead of committing a result that skipped a call.
- A suspension is still a suspension and is not released.
- An inline or detached child that is aborted is left unsettled and aborts its parent.
- Only transport failures count: an error raised by the function's own code, such as a missing file, is a function failure.

SDKs whose engine never hands a failed call back to the function (TypeScript, and Wasm guests, where a failed host call traps) cannot be swallowed, and release the task as soon as the failure leaves the engine.

## Divergence

A mismatch of identity or arguments, or an unconsumed journal, is a nondeterminism error. It carries the child ID, the expected identity (from the stored child), the found identity (from the current call), and which of those checks failed, and it is reported in every SDK as a distinct error type, never as a plain string.

A nondeterminism error is not a failure of the function, and the worker must not settle the promise because of it:

- It is not retried against the retry policy and does not consume attempts.
- The worker releases the task, so a corrected deploy can resume the run where it stopped.
- The worker logs it at error level with the task ID, child ID, expected and found identities.
- An inline child that diverges propagates the error to its parent unchanged, so the parent is released, not rejected.

The SDK never rejects or resolves a stored child because of a divergence.

## Interrupted effects

See [Recover an interrupted payment](external-effect-recovery.md) for retry
settings in all four SDKs and how to handle an inconclusive provider lookup.

A function is idempotent by default, which keeps today's behavior: an interrupted attempt is simply run again. A function registered as not idempotent declares that running it twice is unsafe. For such a function, an attempt that started but left no recorded outcome is reported to the caller as an interrupted error instead of being run again.

Interrupted is a rejection whose value carries the header `workflow:error` equal to `interrupted`. Every SDK maps a rejected child with that header to a distinct interrupted error type that includes the child ID, so workflow code can tell "the effect failed" apart from "the effect may or may not have happened".

How "started without an outcome" is detected depends on how the function runs:

- **Inline child** (a locally registered function run by `step` inside the parent): the child promise is the marker. If the child was already in the loaded journal and still pending when the parent reaches it, a previous attempt opened it and never settled it. The SDK rejects the child as interrupted and returns the interrupted error without running the function.
- **Task** (a function delivered to a worker on its own task): before running it, the worker probes `<promise>/inflight/0`, `/1`, ... until a 404. If the last marker found is still pending, a previous attempt left an unknown outcome: the worker fulfills the task as rejected with the interrupted value, then resolves the marker only after that rejection is acknowledged, and never runs the function. Otherwise it creates the next marker as pending (tag `workflow:marker` equal to `inflight`, no `workflow:target`, so the server creates no task, and the never-expires timeout so it stays pending until resolved) and runs the function. Success and final rejection close the marker only after task fulfillment is acknowledged. An explicit application retry or confirmed suspension may close it before continuing. Infrastructure errors, lease loss, replay divergence, and unacknowledged fulfillment leave it pending, so redelivery cannot silently repeat a possibly completed effect. Idempotent functions still release on divergence so corrected code can resume.

## Versioning

`ctx.version(change_id, latest)` returns the version of a code change a run should follow. `latest` is a positive integer. `0` means "the code as it was before this change existed".

1. If `<parent>/version/<change_id>` exists and is resolved, return its stored value.
2. Otherwise, if the current sequence position is less than the journal length, the run already went past this point under old code: the version is `0`.
3. Otherwise the run reaches this point for the first time: the version is `latest`.
4. In cases 2 and 3, persist the decision by creating the marker (tag `workflow:version` equal to `change_id`, the decided version as its param, never-expires timeout) and resolving it with the version as JSON data. If the marker already exists but is still pending, a previous attempt crashed between the two writes: resolve it with the version from its param, so later attempts read the same answer.

Failing to read or write a version marker is a transient error, not a function failure: the worker releases the task, the same way it handles a failed journal load.

The marker's resolved value is the decimal version encoded the same way the SDK encodes any JSON value. Once no run that can return `0` is still in flight, the `0` branch and later the `ctx.version` call itself can be deleted. `durable-nats versions check` tells an operator when that holds; see [How to remove a `ctx.version` branch](removing-version-branches.md).

## Recorded time and randomness

`ctx.now()` returns wall-clock time as integer milliseconds since the Unix epoch, and `ctx.random()` returns a float in [0, 1). Each call claims the next sequence number and is journaled as an ordinary child with its reserved identity. The calling worker creates and resolves the child inline in the same attempt, with no task and no target, and the value is encoded as a JSON number. On replay the stored value is returned. The first attempt also returns the value read back from the journal, so a value never differs between the first run and a replay.

## Replay debugger

Every SDK exposes a replay entry point that re-runs a stored execution with the code currently registered, without writing anything:

- Input: the root promise ID and a registry, which can hold patched code.
- It loads the root promise and its journal, then runs the registered function for the root's `workflow:fn` (falling back to `workflow:target`) with the stored param.
- Every `ctx` call is checked against the journal. A settled child returns its stored outcome, as in a live run. Inline children are not re-run.
- `ctx.version` reads markers but never writes; a missing marker is decided by the rules above.
- Any call that would write (create a promise, settle a child, suspend) stops the replay.

The report lists each call with its sequence number, child ID, kind, function
name and stored outcome. One-time waits use `external` and timers use `sleep`.
Rust uses the enum names `External` and `Sleep` in its JSON reports.

An external wait does not advance the child sequence. Python and TypeScript
report no sequence number for the wait. Rust and Elixir report the position
of the next child. Each replay has exactly one outcome.

| Outcome | Meaning |
|---|---|
| Completed | The function returned; includes its value and whether it equals the stored root value when the root is settled |
| Failed | The function returned an error; same comparison against a stored rejection |
| Diverged | A call's identity or arguments did not match the stored child, or the function returned with stored children left unconsumed |
| New effect | The code made a call past the end of the journal, or into a gap; patched code may not perform new effects |
| Frontier | The code reached a child that is still pending; this is where a live run is waiting |

Replay never contacts a worker and never mutates server state.

### Replaying every pending run

Every SDK also exposes a batch entry point that runs the replay debugger over all pending runs of one function on a live server, for use before a deploy:

- Input: a network connected to the server, a registry with the code about to be deployed, the function name, a page size, and an optional limit on the number of runs.
- It lists runs with `promise.search` on state `pending` and the tag `workflow:fn`, following cursors, and drops journal entries so only root runs are replayed.
- Each run is replayed as above, so the batch only issues `promise.search` and `promise.get`.
- The result holds one report per run, a count per outcome, and a verdict: safe to deploy when no run Diverged and none made a New effect.
- In a protected origin, a run whose stored Values cannot be authenticated or decrypted gets the outcome `corrupt`. The batch continues past it, counts it, and is not safe to deploy. The corrupt outcome carries only the stable error type and reason, never plaintext, ciphertext, or a raw crypto error. Rendered and exported reports redact every protected value, but a report held in process keeps the values the replay decoded before it reached the corrupt one, so keep it as private as the keys that decoded them.

Roots and children carry the same function tags, so each SDK tells them apart with what its own journal layout guarantees: the TypeScript SDK by the `workflow:parent` tag on every child, the Rust SDK by the branch, version, marker, and timer tags every child carries, and the Python and Elixir SDKs by a child ID ending in a sequence number. The server-side equivalent for listing runs and reading a journal is described in [`inspect-a-run.md`](./inspect-a-run.md).

## Compensation children

A compensation action executes as an ordinary recorded child at the reserved
id returned by `compensation.begin`:

```
<run>/compensation/<digest>
```

The `compensation` segment is not a sequence number, so journal replay does
not probe it as a numbered child. The compensation record stores the mapping
from action id to this child id outside `lastSettlementSeq` and outside the
journal's contiguous child sequence. The SDK reads the mapping from the
record, executes or replays that child through the normal machinery, and
reports its outcome. A nested child run derives its own reservation under
its own run id, so parent and child action ids cannot collide.
