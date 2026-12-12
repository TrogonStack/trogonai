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
| Replay debugger | Divergence, new effects, or a different result when current code is replayed against a stored run | A report, without writing anything |

## What is not checked

These are the gaps a sandbox would close and the SDKs cannot:

- Effects performed directly in the body are invisible at run time. The lint only sees calls written in the body itself: it does not follow helper functions, resolve aliases, or see effects reached through a library.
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

## Enforced determinism

Enforcement means the runtime makes nondeterminism impossible rather than detectable. It needs control over everything the code can reach, which a library running inside an ordinary Rust, TypeScript, Python, or BEAM process does not have.

The prototype in [`runtimes/wasm-worker`](../runtimes/wasm-worker) runs workflow code compiled to WebAssembly in a sandbox whose only host imports are journaled operations. Code that imports anything else cannot be instantiated. The runtime also canonicalizes NaNs and disables relaxed SIMD and threads.

The runtime is a new worker kind on top of the existing engine, not a replacement for it:

- It speaks the same protocol as the language SDKs, so the server, the promise and task model, and the existing SDKs are unchanged.
- Coarse host calls (HTTP, child functions, sleep, external promises) map onto the journal as child promises, with the identity and interrupted rules from [`replay-semantics.md`](./replay-semantics.md).
- Fine-grained host calls (clock reads, random numbers) are batched into the next coarse child's param headers. The implemented mapping and its test coverage are in [`wasm-runtime.md`](./wasm-runtime.md).
- Each run is pinned to the hash of its module, so versioning and patched replay can tell which code produced a journal.

Language SDK workers still depend on developer discipline backed by detection. The Wasm worker restricts what guests can reach, but its replay tail, patched-module reporting, wait identity, and upgrade questions remain documented in [`wasm-runtime.md`](./wasm-runtime.md#open-questions).
