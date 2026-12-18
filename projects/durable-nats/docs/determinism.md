# Determinism

Why a durable function must be deterministic, what the language SDKs can check, and how the Wasm worker prototype enforces the host-call boundary. The mechanics referenced here are specified in [`replay-semantics.md`](./replay-semantics.md).

## Why it matters

durable-nats never snapshots a running function. When a run resumes after a crash, a suspension, or a retry, the worker calls the function again from the top and feeds it the outcomes stored in its journal. Each `ctx` call is matched to a stored child by its position: the first call gets `<parent>/0`, the next `<parent>/1`, and so on.

That only works if the function makes the same calls, in the same order, every time it runs with the same inputs and the same stored outcomes. Anything that changes the sequence of calls between attempts breaks the match between code and journal.

## Sources of nondeterminism

Inside a workflow body, these change behavior between attempts and must stay out of control flow that decides which `ctx` calls happen:

- Wall-clock time and timers outside `ctx.sleep`.
- Random numbers and generated identifiers.
- Network, filesystem, and database reads.
- Environment variables, configuration, and feature flags read at run time.
- Iteration order of unordered collections, and races between concurrent tasks started outside `ctx`.
- Code changes deployed while runs are in flight.

Use `ctx.now()` for the current time and `ctx.random()` for a random number; both are recorded once and replayed afterwards. Move everything else into a step (`ctx.step` / `ctx.run`) for the same effect, or read it before the run starts and pass it in as a parameter.

Side effects that are not about control flow still matter: the body runs again on every resume, so an effect performed directly in the body (charging a card, sending an email) happens once per attempt. Put effects in steps.

## What is checked today

The SDKs cannot stop nondeterministic code from running, but they detect the consequences:

| Check | What it catches | Result |
|---|---|---|
| Determinism lint | Direct clock, random, environment, filesystem, network, or sleep calls written in a workflow body | A warning at build or lint time pointing at the ctx replacement; opt out per function |
| Call identity | A call at a position whose stored child came from a different function, or a step where a sleep was recorded | Nondeterminism error; the task is released, not failed, so a fixed deploy can resume the run |
| Arguments | A call to the same function with different arguments at the same position | Nondeterminism error, handled like an identity mismatch |
| Unconsumed journal | Code that returns while stored children remain past its last call, such as an early return under new code. Not checked when a context call failed transiently, and the attempt is then released instead of settled | Nondeterminism error, handled like an identity mismatch |
| Interrupted effects | A function registered as not idempotent whose previous attempt started and left no outcome | Interrupted error delivered to the caller instead of a second execution |
| Versioning | Code changes made safe through `ctx.version` | Old runs keep the old branch; new runs take the new one |
| Replay debugger | Divergence, new effects, or a different result when current code is replayed against a stored run | A report without SDK writes to the journal |

## What is not checked

Native SDK replay runs application code in an ordinary process. The SDK
can replay calls through `ctx`, but a helper can still open a file, read
the clock or send a request directly, even during a replay. Other limits
depend on what the journal records.

- The lint only sees calls written in the body itself. It cannot follow helpers, resolve aliases or see effects reached through a library.
- Divergence that changes only plain computation in the body, without changing which calls are made or their arguments, is not detected. The function returns a different result and nothing flags it.
- Children written before the argument check existed carry no digest and are only checked for identity.
- Identity covers the function name and the timer kind, not the code itself. A step whose implementation changed keeps returning its stored outcome, which is usually what you want, but it is not a check.

### Running the lint

| SDK | How |
|---|---|
| Rust | Built into `#[function]`: each hit is a compiler warning. Opt out with `#[function(allow_nondeterminism)]` |
| TypeScript | `durable-nats-lint [--strict] <paths>` (needs `typescript` installed). Opt out with `// durable-nats-allow-nondeterminism` above the function |
| Python | `python -m durable_nats_sdk.lint [--strict] <paths>`. Opt out with `# durable-nats: allow-nondeterminism` on the `def` line |
| Elixir | `mix durable_nats.lint [--strict] [paths]`. Opt out with `@durable_nats_allow_nondeterminism true` before the `def` |

The command-line linters exit 0 by default; `--strict` fails on any finding, for use in CI.

Run the replay debugger against production runs before deploying a change to a workflow body; together with the lint it is the closest thing to enforcement available in the language SDKs.

## When to opt into the Wasm worker

Use the [Wasm prototype](wasm-runtime.md) when a workflow can express all
its effects through the [`worker` world](../runtimes/wasm-worker/wit/worker.wit).
It shares the engine and task protocol with native workers. The live host
provides no WASI, filesystem, environment, raw sockets or debug imports.
Existing core modules use the separate `durable` interface. A guest that
requires an unavailable import fails to instantiate.

Wasmtime starts each attempt in a fresh store, canonicalizes NaNs and
disables relaxed SIMD and threads. The host journals steps, timers, HTTP,
child calls, waits and version decisions through the Rust SDK. It batches
clock and random values into the next child or flush marker and records
the final batch with a successful result. A crash before a flush can
discard values that have had no durable effect.

The boundary ends at the host. A native child can perform direct I/O, and
a provider can accept a write before the worker records the reply. Use a
[stable key and provider lookup](wasm-runtime.md#recover-an-interrupted-http-request)
to reconcile an interrupted write. Replay alone cannot establish its outcome.

Treat support as specific to a tested guest, host and deployment.
`WasmWorker::start` pins the exact guest bytes in `workflow:module`. A
different guest releases the task, but the prototype accepts unpinned roots
and leaves module distribution to the operator. Native and Wasm journals
can assign different positions to the same operations. Sharing the protocol
does not establish that another worker kind can resume a run.

Fuel per attempt and the size of each linear memory are hard limits. A
breach or guest trap rejects the run and preserves earlier children. These
limits do not bound total process memory or host I/O time. Wasmtime upgrades
can change fuel costs. Require [release evidence](release-gate.md#verify-opt-in-wasm-support)
for retained runs, replacement and rollback before claiming compatibility.
