# Debugging with replay

`replay()` re-runs a stored execution with the code you have registered right
now, without writing anything. Use it to answer "would this patch break the
runs that are in flight?" before deploying, and to find where a stuck run is
waiting.

For an operator-facing first look, use `handle.inspect()` or
`durable-nats promises inspect <root-id>`. It does not need a registry. It
reports the retained timer, approval callback, child or interrupted-effect
evidence, and returns explicit `unknown` when the backend cannot identify a
blocker. Replay remains the authoritative check for whether a particular code
change matches recorded history.

```ts
import { FunctionRegistry, replay } from "@durable-nats/sdk";

const registry = new FunctionRegistry();
registry.register("checkout", patchedCheckout);

const report = await replay({ network, registry, rootId: "order-1042" });
process.stdout.write(`${JSON.stringify(report.outcome)}\n`);
```

`network` is any `Network` that can read the execution, such as the one behind
a connected `Client` or a `LocalNetwork` in a test. `registry` can hold patched
code.

## What replay does

1. Loads the root promise and its journal.
2. Runs the registered function for the root's `workflow:fn` tag (falling back
   to `workflow:invoke`, then `workflow:target`) with the stored param. The
   function must be a generator.
3. Checks every `ctx` call against the journal. A settled child returns its
   stored outcome, as in a live run, and inline children are not re-run.
4. `ctx.version` reads markers but never writes; a missing marker is decided by
   the versioning rules.
   `ctx.now` and `ctx.random` return their stored values and are reported as
   calls of kind `now` and `random`; one with no stored child is a `new-effect`.
5. Stops at the first call that would write, create a promise, or wait. Signal
   calls are live effects: `ctx.signalBind` and `ctx.signalReceive` halt with a
   `new-effect` outcome and a call kind of `signal-bind` or `signal-receive`
   before any signal request is sent.

Replay only issues `promise.get` requests. The read-only network wrapper
rejects anything else, so a bug in replay cannot mutate server state, and it
never contacts a worker. `report.providerCalls` counts every request the
replay attempted through that wrapper, including a rejected write. The
wrapper and the counter are pinned by `test/replayProviderCalls.test.ts`
(`rejects writes at the replay network boundary`, `counts every provider
call during replay`).

## Ambient authority of the replay process

The wrapper constrains SDK requests. It is not a sandbox for workflow code.
Replay executes the registered functions in the current Node process, so the
code can still read environment variables, call an ambient provider directly,
read the filesystem, open network connections, and use the wall clock and
random source with the process credentials. `providerCalls` observes only
requests through the replay network; it does not observe those ambient calls.
`test/replayProviderCalls.test.ts` pins environment access (`leaves ambient
process authority available to workflow code`) and a direct provider call
(`does not sandbox ambient provider calls`).

## Reading the report

`report.calls` lists every call the code made, in order, with the child ID, the
kind, the function name and what the journal holds for it (`absent`, `pending`,
`resolved` with the value, or `rejected` with the error).

`report.outcome` is one of:

| `type` | Meaning |
|---|---|
| `completed` | The function returned `value`. `matchesStored` says whether it equals the stored root value, and is `undefined` while the root is still pending. |
| `failed` | The function threw `error`. `matchesStored` compares against a stored rejection. |
| `diverged` | A call did not match the stored child, or the function returned with stored children left; `error` is the `NondeterminismError` and `error.mismatch.kind` is `identity`, `args` or `unconsumed`. |
| `new-effect` | The code made a call past the end of the journal, or into a gap. Patched code may not perform new effects without a version guard. |
| `frontier` | The code reached the child at `childId`, which is still pending. This is where a live run is waiting. |

```ts
switch (report.outcome.type) {
  case "diverged": {
    const { childId, message } = report.outcome.error;
    console.error(`${childId}: ${message}`);
    break;
  }
  case "new-effect":
    console.error(`add ctx.version around the call at ${report.outcome.childId}`);
    break;
}
```

## Check pending runs before deploying

`replayPending()` checks the recorded history of pending runs of one function
against the code in your registry. It lists the runs with
`promise.search` (state `pending`, tag `workflow:fn` equal to the function name),
follows the cursors, and replays each run with `replay()`. Replay executes the
workflow code and restricts SDK requests to `promise.search` and `promise.get`.

Point it at a live server by connecting a `ConnectNetwork` and passing the
registry that holds the code about to be deployed:

```ts
import { ConnectNetwork, FunctionRegistry, replayPending } from "@durable-nats/sdk";

const network = new ConnectNetwork("nats://127.0.0.1:4222", "http://127.0.0.1:8080", "my-group");
const registry = new FunctionRegistry();
registry.register("checkout", patchedCheckout);

const summary = await replayPending({ network, registry, fnName: "checkout", pageSize: 200 });
process.stdout.write(`${JSON.stringify(summary.counts)} ${summary.safeToDeploy}\n`);

for (const run of summary.runs) {
  if (run.outcome.type === "diverged" || run.outcome.type === "new-effect") {
    console.error(run.rootId, run.outcome);
  }
}
if (summary.truncated || !summary.safeToDeploy) process.exit(1);
```

The summary has the `ReplayReport` of every run in `runs`, a count per outcome
type in `counts`, and `safeToDeploy`, which is true when no run is `diverged` and
no inspected run is `new-effect`. `completed`, `failed`, and `frontier` are
compatible outcomes for the recorded history. `limit` caps how many runs are
replayed and sets `truncated` when runs were left unchecked. A release check
that requires complete coverage should use a stable inventory and reject a
truncated or `inventoryUncertain` report. Duplicate, out-of-order, and
full-page-without-cursor responses are marked uncertain. The server's
revision-bound `promise.search` inventory token is carried across pages and
missing or inconsistent token metadata is marked uncertain. The status
aggregate has no equivalent token yet. A frontier covers only the history
recorded so far.

Only root runs are replayed. A root has no `workflow:parent` tag; steps, rpc
children, detached children, version markers, in-flight markers and recorded
`now` and `random` values all carry it, so they are skipped. Detached runs are
therefore not checked by their parent's function name.

## Rehearsing a versioned change

Wrap new effects in `ctx.version` and replay both a finished run and an
in-flight one. A finished run should come back `completed` with
`matchesStored: true` and a `version` call stored as `absent`; an in-flight run
should reach `frontier` at the same child as before the patch. See
[Versioning code changes](workflows.md#versioning-code-changes).

## Tracing a replay

Pass a `TraceCollector` as `trace` to receive the usual `spawn`, `return` and
`reject` events for the replayed run. See [observability.md](observability.md).

## Testing with replay

Replay works against `LocalNetwork`, so a regression test can run a workflow,
patch it, and assert the outcome:

```ts
const report = await replay({ network, registry: patched, rootId: "wf-1" });
expect(report.outcome.type).toBe("completed");
```
