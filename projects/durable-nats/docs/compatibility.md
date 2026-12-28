# Engine and SDK compatibility

Use this guide when upgrading the durable-nats engine, an SDK source build,
or worker capability settings. It identifies which side to change first and
what the recorded runs establish for workflows that are already waiting.

## Evidence labels

- **Tested** means the exact combination ran in the compatibility harness and
  its result is in [observed.json](../conformance/compatibility/observed.json).
- **Minimum contract** means the wire protocol, code, and named tests define
  the expected behavior, but the exact engine and SDK revision combination did
  not run. It is not an upgrade qualification.
- **Untested** means no run or named test covers the combination. Verify it
  before relying on it.

The live runs used NATS 2.14.6 with JetStream. The new engine source was
commit `60b435239c80df8c8f9d2e47ef14e48258a31d9f`. The current Python,
TypeScript, Rust, and Elixir SDK sources were the same commit. The old
engine and old Python SDK source were commit
`85e1b319a8cee8d6e8c48a8c744437437c1985c6`, a revision from before engine
discovery was added. The old engine uses wire protocol `2026-04-01` but has
no `engine.info` operation. The old Python SDK has no discovery or
capability API.

## Supported versions

Every artifact below has manifest version `0.1.0`. A source revision is part
of the version identity because the manifest version does not distinguish
these builds. The live cases used the current Python, TypeScript, Rust, and
Elixir SDK sources at `60b435239c80df8c8f9d2e47ef14e48258a31d9f` and the
old Python source at `85e1b319a8cee8d6e8c48a8c744437437c1985c6`. Other SDK
source revisions were not exercised.

| Engine build | Wire protocol | Python SDK `0.1.0` | TypeScript SDK `0.1.0` | Rust SDK `0.1.0` | Elixir SDK `0.1.0` |
| --- | --- | --- | --- | --- | --- |
| Old `85e1b319a8cee8d6e8c48a8c744437437c1985c6`, no discovery | `2026-04-01` | **Tested with new SDK source:** the default worker completed work. A worker requiring `engine.info.v1` was refused before user code. **Tested with old SDK source:** the worker suspended a retained run on the old engine before an upgrade. Completion was observed on the new engine, not the old one. | **Tested:** the default worker completed a step-and-child workflow. A worker requiring `engine.info.v1` was refused with `EngineIncompatibleError` before user code. External-wait and engine-timer runs were armed here and completed after the upgrade. | **Tested:** the default worker completed a step-and-child workflow. A worker requiring `engine.info.v1` was refused with `ClientError::EngineIncompatible` before user code. External-wait and engine-timer runs were armed here and completed after the upgrade. | **Tested:** the default worker completed a step-and-child workflow. A worker requiring `engine.info.v1` was refused with `EngineIncompatibleError` before user code. External-wait and engine-timer runs were armed here and completed after the upgrade. |
| New `60b435239c80df8c8f9d2e47ef14e48258a31d9f`, discovery enabled | `2026-04-01` | **Tested:** new-SDK default and capability-gated workers, mixed workers on one group, and an external-wait run retained across engine rollback. **Tested with old SDK source:** a default worker completed work, and a retained run completed after an old-to-new engine upgrade. **Tested for old-to-new SDK source replacement:** a new-SDK default worker completed one retained run written by the old SDK. | **Tested:** the retained external-wait run started on the old engine completed on the same worker after the engine replacement. The timer armed on the old engine resolved once on this engine and a replacement worker completed the run once. One default and one gated worker shared a group for new runs. | **Tested:** the retained external-wait run started on the old engine completed on the same worker after the engine replacement. The timer armed on the old engine resolved once on this engine and a replacement worker completed the run once. One default and one gated worker shared a group for new runs. | **Tested:** the retained external-wait run started on the old engine completed on the same worker after the engine replacement. The timer armed on the old engine resolved once on this engine and a replacement worker completed the run once. One default and one gated worker shared a group for new runs. |

The protocol constant is defined in [constants.rs](../src/constants.rs). Each
SDK pins the same value in its wire module. The conformance fixtures cover
reader behavior across the current SDKs; they do not turn an unexecuted skew
combination into a tested one. See [conformance fixtures](../conformance/README.md)
and the [cross-SDK interoperability matrix](../conformance/interop.md).

### Worker affinity is a separate contract

A run's live replay and worker takeover must stay on the SDK implementation
that wrote its journal. Each mixed-worker run in this guide used two workers
from one SDK, with the same SDK revision and codec. The old-to-new Python
source replacement is a same-language, same-codec source-revision change,
not mixed-language replay. Do not place different SDK implementations in the
worker group for an in-flight run. The observed journal and replay rules are in
[interop.md](../conformance/interop.md#run-affinity-rule).

## Discovery and capability requirements

The engine advertises `engine.info.v1`, `object.state.v1`, `object.turn.v1`,
`object.turn.fifo.v1`, `object.invoke.v1`, `object.coordination.v1`, `signal.inbox.v1`,
`run.cancellation.v1`, `run.compensation.v1`, `run.archive.v1`, and the optional record and task capabilities in
`ENGINE_CAPABILITIES`. Its discovery response has
`scope: "responding_instance"`. A response describes the process that
answered, not every engine process behind a load balancer or broker. The
engine implementation and its live transport test are
[engine.rs](../src/engine.rs) and
[engine_discovery_test.rs](../tests/engine_discovery_test.rs).

The [object capability](durable-objects.md) covers `object.get` and
`object.commit`. New engines read older origin records with an empty object
map. Upgrade every process that can write an origin before storing objects.
An older writer can drop the map when it rewrites that origin, even for
unrelated workflow work. Keep such writers off origins that contain objects
during rollback.

The [exclusive turn capability](durable-objects.md#exclusive-actor-turns)
adds `object.turn` and `object.turn.commit`. Upgrade all writers before
using turns. An engine supporting only `object.state.v1` can discard an
active lease and its token counter. Exclude those writers during rollback
as well. Discovery covers only the responding engine.

The four SDKs require `object.turn.fifo.v1` for exclusive calls. Upgrade
every engine writer first. A turn-aware engine without FIFO support can
drop the queue and holder's waiter ID when rewriting the origin. New
engines accept older records with no queue. A legacy `acquire` cannot jump
a live queue. New SDKs always request `enqueue`, so an older engine rejects
the call. Drain pending callers and owners before rolling back.

[Durable actor calls](durable-actors.md) require `object.invoke.v1` on
**every engine writer**. Older writers can drop the inbox, checkpoint,
result or a waiter's ordering relative to durable submissions on the next
origin write. Draining active work leaves retained records behind. Keep
incompatible writers out during rollback. New engines read older origins
with an empty inbox and treat existing live waiters as preceding new calls.

Some earlier `object.invoke.v1` writers imposed a five-minute deadline on
actor waits. Upgrade all writers before relying on [indefinite waits](durable-actors.md#wait-for-an-external-decision).
The new engine ignores old suspension deadlines when loading retained state.
Callers must send the original wait ID to resume an invocation.

[Actor coordination](durable-actors.md#compose-actor-work-with-other-durable-operations)
requires `object.coordination.v1` on every writer. Older records start with
no child dependency, an empty instruction queue and zero recorded lease
expirations. An older writer can drop these fields when rewriting an origin,
even if it handles a different operation. Keep it off that origin during
rollback. Upgrade handlers before sending ordered instructions. The original
`steer` action still uses the single next-claim slot.

The signal inbox capability covers `signal.send`, `signal.receive`,
`signal.bind`, `signal.receipt`, and `signal.close` over NATS and Connect-RPC.
It is additive: callers that do not use these operations keep the existing
promise and task behavior. See [signal inbox](signal-inbox.md).

The run cancellation capability covers `cancel.request`, `cancel.get`,
`cancel.ack`, and `cancel.reconcile` over NATS and Connect-RPC, plus the
heartbeat cancellation notice and `run.inspect` cancellation record. It is
additive and uses optional wire fields only. A writer that sends an
unsupported reason version receives 400 `unsupported_reason_version`. The
record's `ackDigest` and `reconcileDigest` fields are optional and appear
after their operation commits. Only `cancel.request` emits `created`. See
[cancellation](cancellation.md).

The run compensation capability covers `compensation.begin`,
`compensation.action_report`, `compensation.intervention_open`,
`compensation.resolve`, and `compensation.get` over NATS and Connect-RPC, plus
the `run.inspect` compensation record. It is additive and versioned: an
unsupported record version receives 400 `unsupported_compensation_version`.
Only `compensation.begin` emits `created`. The record retains action
outcomes and intervention state for the root record lifetime. It does not
change the promise state set and does not execute application actions. See
[compensation](compensation.md).

The run archive capability covers `archive.create`, `archive.get` and
`archive.delete` over NATS. Upgrade every writer first. An older engine keeps the
archive reference when it rewrites an origin, but it reports archived children
as missing, accepts new work under an archived run and exposes the reference as
a `workflow:archive` tag, which SDKs with payload protection reject. Once
the newer engine is back, reads recover for every child the older one did not
create again. See [run retention](run-retention.md).

For [settled run eviction](settled-run-retention.md#upgrade-every-writer-before-enabling-eviction),
set `--settled-run-retention 0s` on upgraded engines until every writer
preserves receipts and the task version floor. Once eviction starts, an
older writer can lose replay protection on any update. Keep incompatible
writers off these origins during rollback.

The SDK APIs accept other capability names. Such a name is not an available
engine capability until an engine actually reports it.

| SDK surface | Required by default | Optional discovery support | How a probe is enabled |
| --- | --- | --- | --- |
| TypeScript client | None | `engineInfo()` reads `engine.info.v1` on demand | Call `client.engineInfo()`. No startup probe. |
| TypeScript worker | None | `engine.info.v1`; callers may supply other names | Set `requiredCapabilities` or `optionalCapabilities`. A non-empty set probes over NATS before subscription. |
| Python client | None | `engine.info.v1` on demand through `client.engine_info()` | Call `engine_info()`. No startup probe. |
| Python worker | None | The supported optional constant is `engine.info.v1`; constructor defaults configure neither set | Pass `required_capabilities` or `optional_capabilities` to `client.worker()`. The probe uses the client's request transport. |
| Rust client | `RUST_CLIENT_REQUIRED_CAPABILITIES` is empty | `RUST_CLIENT_OPTIONAL_CAPABILITIES` contains `engine.info.v1` | Call `client.engine_info()`. `Client::connect` does not probe. |
| Rust worker | `RUST_WORKER_REQUIRED_CAPABILITIES` is empty | `RUST_WORKER_OPTIONAL_CAPABILITIES` contains `engine.info.v1` | Configure `required_capabilities` or `optional_capabilities` on `ClientConfig` or `WorkerConfig`. Admission runs before the NATS connection. |
| Elixir client | None | `engine.info.v1` on demand through `Client.engine_info/2` | Call `engine_info`. No startup probe. |
| Elixir worker | None | `engine.info.v1`; callers may supply other names | Pass `required_capabilities` or `optional_capabilities` to `Worker.start_link/3`. `discovery_transport` selects Connect or NATS. |

Sources: [TypeScript worker](../sdks/ts/docs/worker.md#engine-capability-admission),
[Python worker](../sdks/python/docs/worker.md#check-engine-capabilities-before-subscribing),
[Rust worker](../sdks/rust/durable-nats-sdk/docs/worker.md#engine-capability-admission),
and [Elixir README](../sdks/elixir/durable_nats_sdk/README.md#check-engine-capabilities-before-subscribing).

A required-capability failure is a startup refusal, not a routing fallback.
When an old engine answers discovery with 400, 404, or 501, the SDK reports
incompatibility. In the live Python run, the old Connect endpoint returned
501. The worker did not subscribe and its registered user function was not
called. The default Python worker then completed work on that same old
engine.

The TypeScript worker probes over NATS. In its live old-engine run, the
legacy response was 400 and the worker raised `EngineIncompatibleError`.
The Rust and Elixir workers probe over Connect. Their live old-engine runs
received 501 and reported `ClientError::EngineIncompatible` and
`EngineIncompatibleError`. All three cases recorded zero user-code calls.
Their default workers then completed work on that same old engine.

## Upgrade order

### Upgrade the engine first

The new engine adds discovery without changing the wire protocol version.
Default workers do not need a discovery probe, so they can continue serving
while the engine is replaced. The live default Python worker completed work
on both the old and new engines. The old Python SDK has no discovery API, so
its default worker has no probe to configure. That old-SDK worker completed a
run on the new engine. In the retained-run case it stayed subscribed across
the engine swap and completed the run after settlement on the new engine.

For TypeScript, Rust, and Elixir, the live harness cases now cover the same
default-worker shape on the old engine, startup refusal for a required
capability, and an external wait retained across the old-to-new engine
replacement. Each external-wait run stayed on the same worker process. The
run was pending after the new engine started, then resolved after settlement
through the new engine. The timer cases additionally armed an engine timer
on the old engine and completed once after the replacement. These cases do
not exercise the older TypeScript, Rust, or Elixir SDK sources.

### Verify every serving engine instance

Call discovery on each instance that can serve workers. Do not infer the
contract of a deployment from one response. The Connect endpoint is:

```sh
curl -sS -X POST http://127.0.0.1:8080/durable_nats.v1.EngineService/Info \
  -H 'content-type: application/json' \
  -d '{"origin":"operations"}'
```

The NATS request kind is `engine.info`. The response must contain
`protocolVersion: "2026-04-01"`, the expected `engineVersion`, and
`capabilities: ["engine.info.v1"]` before a worker requires that capability.
The endpoint mapping is in [rpc-protocols.md](rpc-protocols.md) and
[engine_discovery_test.rs](../tests/engine_discovery_test.rs).

### Then upgrade SDK workers

Start with empty capability sets. Confirm that default workers can acquire
and complete work. Enable `engine.info.v1` as required only after every engine
instance that can answer worker admission reports it. Keep each in-flight run
on the SDK implementation that wrote its journal. The tested Python
old-to-new source replacement used the same language and codec for one
retained LFC run.

The SDK-first direction is exercised for the new Python SDK with a default
worker on the old engine. The engine-first direction is exercised for the old
Python SDK with a default worker on the new engine. A Python worker that
requires discovery cannot start on the old engine. The old TypeScript, Rust,
and Elixir SDK sources were not exercised. For the current TypeScript, Rust,
and Elixir SDKs, the old-engine default worker, startup refusal, external
wait upgrade, and timer upgrade cases are recorded in
[observed.json](../conformance/compatibility/observed.json).

The retained old-to-new run used the same order. The old-SDK worker suspended
the run on the old engine, the engine was replaced on the same broker data,
and the same worker completed the run after settlement on the new engine. A
separate run stopped that old-SDK worker after the engine upgrade, started a
new-SDK default worker, and completed the same retained shape. That result
qualifies one same-language, same-codec source replacement, not a
mixed-language worker takeover.

### Shared-origin rollout rule for actors and objects

The actor and object fields are part of the retained origin snapshot. An older
engine can deserialize a snapshot that contains fields it does not know and
then write a snapshot without those fields. That write can erase actor inboxes,
object turns, message intents, receipts, or invocation checkpoints.

Before any actor or object request is enabled for an origin, stop or drain every
older engine process that can write that origin. Start the compatible engine
set, confirm that only those writers are subscribed to the origin's request
partition, and then enable actor or object traffic. Rollback follows the same
rule. Stop the newer writers before allowing an older writer to write retained
state. A mixed deployment is safe for read-only inspection only until every
writer understands the snapshot fields.

This is the minimum compatibility contract for `object.state.v1`,
`object.turn.v1`, `object.turn.fifo.v1`, `object.invoke.v1` and
`object.coordination.v1`. Discovery and
wire-version checks do not protect a shared origin from an older writer that
accepts the request kind, so use the writer rollout rule in addition to worker
capability admission.

### Object receipt retention and origin payload budget

Each object retains the latest 128 command receipts. A receipt is retained for
idempotent retries and can be read with `object.get` by its command ID. Once the
bound is exceeded, the oldest receipts by committed object version are removed.
Retries for an evicted command ID no longer have a replay receipt and must be
handled by the caller's normal conflict or recovery policy.

Receipt results are part of the origin snapshot and count against the broker
payload budget. The 128-entry bound limits unbounded history, but it does not
make an arbitrarily large result safe. Keep state and receipt results within
the configured payload limit and treat a `StateTooLarge` response as a failed
commit that did not advance the object version.

### Origin authorization boundary

Origin authorization is deployment-owned in this release. The engine does not
receive a caller principal in its NATS or Connect request contract, so it
cannot independently prove that an envelope's `workflow:origin` belongs to the
caller. Put the Connect listener and NATS credentials behind a trusted
front-end or broker policy that assigns origins. Do not treat the origin name
or subject partition as an authorization decision. A principal-bound request
contract remains future work.

### Suspended actor invocations

A suspended invocation waits indefinitely without a worker lease. At the
head of the queue, it blocks later work on the same key. Resume it with the
original wait ID to continue the same attempt. A missing or mismatched ID
leaves the wait unchanged.

If the decision is no longer needed or an application deadline passes,
cancel the invocation explicitly to let the next call run.

### Then change workflow code

Engine discovery does not version application code or payload formats. For a
change guarded by `ctx.version`, keep both branches until the version check
allows removal. The procedure is in
[removing-version-branches.md](removing-version-branches.md). Replay behavior
and divergence rules are in [replay-semantics.md](replay-semantics.md).

## Rollback

### Engine rollback with a retained external wait

The tested sequence was:

1. Start the run on the new engine with a default Python worker.
1. Let the run suspend on an external wait.
1. Stop the new engine.
1. Start the old engine on the same broker data.
1. Settle the external wait through the old engine.
1. Observe the default worker complete the run.

The run remained pending after the old engine started and resolved after the
external wait was settled. This is evidence for one external-wait shape on the
recorded Python SDK and engine builds. It is not evidence for timer waits,
child workflows, schedules, other SDKs, or different broker storage
configurations.

Before rolling the engine back, remove capability requirements from workers
and keep a default worker available. A capability-gated worker cannot fall
back to the old engine because that engine has no discovery operation.

### SDK rollback

Restore the previous SDK source build for new runs and keep workers in default
admission mode. Replay across Python source revisions was exercised in one
direction: an old-SDK writer and a new-SDK default worker completed the
retained LFC run. The reverse direction was not exercised. For an in-flight
rollback, preserve the SDK implementation that wrote the journal and verify
replay with the restored source before replacing its workers. The cross-SDK
rule and its evidence are in
[interop.md](../conformance/interop.md#run-affinity-rule).

### Rollback is not a timer migration test

Timer storage has additional migration and reconciliation behavior. Use
[timer-recovery.md](timer-recovery.md) when an installation contains older
timer subjects. The compatibility run did not exercise an overdue timer,
timer re-arming, cron schedules, or timer rollback.

The old-to-new timer cases in
[observed.json](../conformance/compatibility/observed.json) show one engine
timer for each of TypeScript, Rust, and Elixir. Each timer was created and
left pending on the old engine, the worker was stopped, and the engine was
replaced on the same broker data. On the new engine the timer promise
resolved once, the task carried exactly one resume entry for that timer, and
a replacement worker using the same SDK code completed the run once. These
cases do not show timer rollback, an overdue timer, timer re-arming, cron
schedules, migration of legacy timer subjects, or a different broker storage
configuration.

## Suspended and retained runs

A suspended run is retained in engine state. It does not require a worker
process to keep running while it waits. The wake-up is represented by retained
promise and callback state. A worker must replay the journal when the run
resumes. The external-wait tests include replacement after settlement with no
worker running in
[test_external_wait.py](../sdks/python/tests/test_external_wait.py).

The old SDK source has no external-wait effect. The old-SDK retained-run cases
use an LFC call whose deterministic child ID is pre-created as an external
promise. This exercises the same protocol-level suspension, callback, and
replay path. It does not exercise `ctx.external` on the old SDK because that
API is absent.

| Change | Evidence | Observed result or limit |
| --- | --- | --- |
| New engine to old engine, external wait | **Tested** | The task was suspended before rollback. The old engine read the retained pending run, accepted settlement, and the default Python worker completed it. See [observed.json](../conformance/compatibility/observed.json). |
| Old engine to new engine, external wait | **Tested** | The old Python SDK has no external-wait effect, so that run used an LFC call on a pre-created external promise. It stayed pending and the same old-SDK worker resolved it after settlement. The current TypeScript, Rust, and Elixir SDKs used `ctx.external`, kept the same worker process across the replacement, and resolved after settlement through the new engine. See [observed.json](../conformance/compatibility/observed.json). |
| New engine to old engine, durable timer | **Untested** | Timer wake-up and timer storage migration are separate behavior. Use [timer-recovery.md](timer-recovery.md) and the release gate. |
| Old engine to new engine, durable timer | **Tested for TypeScript, Rust, and Elixir** | Each timer was armed on the old engine, resolved once on the new engine, and a replacement worker completed the run once. This is not rollback or legacy timer subject migration. See [observed.json](../conformance/compatibility/observed.json) and [timer-recovery.md](timer-recovery.md). |
| Default worker to capability-gated worker on the new engine | **Tested for new runs in each SDK** | One default and one gated worker from the same SDK shared a group. Each run returned its own input exactly once. Python and Elixir use queue groups and require both workers to serve. TypeScript and Rust use plain subscriptions, so the engine's acquire decides which worker runs the handler and either worker can serve zero runs in a short sample; their cases record the split without requiring one. This does not qualify replay of a run started by the other worker, and it does not cover workers written with different SDKs sharing a group. |
| Default worker to capability-gated worker on the new engine | **Tested for new runs in each SDK** | One default and one gated worker from the same SDK shared a group. Each run returned its own input exactly once. Python and Elixir use queue groups and require both workers to serve. TypeScript and Rust use plain subscriptions, so the engine's acquire decides which worker runs the handler and either worker can serve zero runs in a short sample; their cases record the split without requiring one. The function does not suspend, so replay after suspension is not part of these cases. This does not qualify replay of a run started by the other worker, and it does not cover workers written with different SDKs sharing a group. |
| Capability-gated worker on the old engine | **Tested for startup refusal** | The Connect probes from Python, Rust, and Elixir received legacy status 501. The TypeScript worker's NATS probe received 400. Each SDK reported its documented incompatibility error and ran no user code. Default workers completed work on the old engine. |
| Retained run with capability-gated worker on the old engine | **Untested** | Startup refusal leaves no subscription. Do not infer retained-run behavior from the new-engine mixed-worker case. |
| Worker replacement across SDK languages | **Not supported for live replay** | Keep the writer SDK. Offline replay probes are diagnostics, not takeover qualification. See [interop.md](../conformance/interop.md). |
| SDK source upgrade for an in-flight run, old Python source to new Python source | **Tested** | The old-SDK worker suspended a retained LFC run on the old engine. After the engine upgrade, the old-SDK worker was stopped, a new-SDK default worker replayed the journal, and the run resolved after settlement. This covers one same-language, same-codec run shape. |
| SDK source rollback for an in-flight run, new Python source to old Python source | **Untested** | The reverse direction was not run. Keep the writer SDK implementation for an in-flight rollback. |

## Source and registry availability

The engine and SDKs are source builds in this repository. Nothing has been
published to a package registry as part of this compatibility evidence.
Do not use the manifest version as proof that an npm, PyPI, crates.io, or Hex
package is available.

| Component | Source location | Manifest version |
| --- | --- | --- |
| Engine | [Cargo.toml](../Cargo.toml) | `0.1.0` |
| TypeScript SDK | [package.json](../sdks/ts/package.json) | `0.1.0` |
| Python SDK | [pyproject.toml](../sdks/python/pyproject.toml) | `0.1.0` |
| Rust SDK | [Cargo.toml](../sdks/rust/durable-nats-sdk/Cargo.toml) | `0.1.0` |
| Elixir SDK | [mix.exs](../sdks/elixir/durable_nats_sdk/mix.exs) | `0.1.0` |

Build from the recorded commits. The engine SHA-256 values in
[observed.json](../conformance/compatibility/observed.json) identify the debug
binaries that ran. A rebuild in another directory produces a different digest,
so compare source revisions rather than binary digests. The source-tree
digests for the current SDK sources and the old Python source tree are
recorded in the same file. Registry publication requires separate release
evidence and is outside this guide.

## Reproduce the live evidence

Build the engine binaries in separate source checkouts so the current
checkout is not changed:

```sh
git clone --local --no-hardlinks <source-checkout> <new-checkout>
git -C <new-checkout> checkout --detach 60b435239c80df8c8f9d2e47ef14e48258a31d9f
(cd <new-checkout> && mise exec -- cargo build --locked --bin durable-nats)

git clone --local --no-hardlinks <source-checkout> <old-checkout>
git -C <old-checkout> checkout --detach 85e1b319a8cee8d6e8c48a8c744437437c1985c6
(cd <old-checkout> && mise exec -- cargo build --locked --bin durable-nats)
```

Build the SDK driver artifacts from the current SDK source checkout:

```sh
(cd <new-checkout>/sdks/ts && mise exec -- pnpm install --frozen-lockfile && \
  mise exec -- pnpm build)
(cd <new-checkout>/conformance/compatibility/rust_driver && \
  mise exec -- cargo build)
(cd <new-checkout>/sdks/elixir/durable_nats_sdk && \
  mise exec -- mix deps.get && mise exec -- mix compile)
```

Run the harness with the new clone's SDK environment. The old Python SDK
source is launched in its own subprocess from the old clone's SDK
environment, so the two source trees are never imported into one Python
process:

```sh
(cd <new-checkout>/sdks/python && mise exec -- uv run --frozen --extra dev python \
  <harness-checkout>/conformance/compatibility/run_compatibility.py \
  --case all \
  --new-engine <new-engine-binary> \
  --old-engine <old-engine-binary> \
  --python-sdk-source <new-python-sdk-src> \
  --old-python-sdk-source <old-python-sdk-src> \
  --ts-sdk-source <new-checkout>/sdks/ts \
  --rust-sdk-source <new-checkout>/sdks/rust/durable-nats-sdk \
  --elixir-sdk-source <new-checkout>/sdks/elixir/durable_nats_sdk \
  --new-revision 60b435239c80df8c8f9d2e47ef14e48258a31d9f \
  --old-revision 85e1b319a8cee8d6e8c48a8c744437437c1985c6 \
  --sdk-revision 60b435239c80df8c8f9d2e47ef14e48258a31d9f \
  --old-sdk-revision 85e1b319a8cee8d6e8c48a8c744437437c1985c6 \
  --strict)
```

The script starts a uniquely named NATS container on free local ports and
removes it afterward. It also stops every engine process it starts. It writes
[observed.json](../conformance/compatibility/observed.json) with sanitized
commands and artifact hashes. Use `--case` with a case identifier to rerun one
case. Use `--strict` to stop on the first failed observation.

| Case identifier | Observed result |
| --- | --- |
| `default-worker-on-new-engine` | Connect and NATS discovery returned protocol `2026-04-01` and `engine.info.v1`. The default Python worker completed the workflow without discovery metadata. |
| `old-engine-capability-gate` | The gated worker raised `EngineIncompatibleError` with legacy status 501 and zero user-code calls. The default worker returned `default-old`. |
| `mixed-workers-on-new-engine` | Both workers served the same function. The default worker served 8 invocations and the gated worker served 4. The harness requires each worker to serve at least one, and the split varies between runs. |
| `rollback-retained-run` | The run was suspended on the new engine, remained pending after the old engine started, and resolved after external settlement through the old engine. |
| `old-sdk-default-worker-on-new-engine` | The old SDK client started a run on the new engine. The old-SDK default worker completed it without discovery, and the client read the result. The final promise state was `resolved`. |
| `old-sdk-retained-run-old-to-new` | The old SDK has no external-wait effect, so the worker suspended on an LFC call to a pre-created external promise. The task stayed suspended and the wait stayed pending across the old-to-new engine replacement. The same old-SDK worker resolved the run after settlement through the new engine. |
| `old-sdk-to-new-sdk-retained-run` | The old-SDK worker suspended the retained LFC run on the old engine. After the engine replacement, the old-SDK worker was stopped, a new-SDK default worker replayed the journal, and the run resolved after settlement through the new engine. |
| `ts-default-worker-on-old-engine` | The default TypeScript worker completed a local step and a remote child on the old engine without a discovery probe. |
| `ts-old-engine-capability-gate` | The gated worker raised `EngineIncompatibleError` with legacy status 400 and zero user-code calls. The default worker completed the same step-and-child workflow. |
| `ts-external-wait-old-to-new` | The task suspended on the old engine, stayed pending after the new engine started, and the same worker completed it after settlement through the new engine. |
| `ts-timer-old-to-new` | The timer was pending on the old engine, resolved once on the new engine, and a replacement worker completed the run once. |
| `ts-mixed-workers-on-new-engine` | Both workers were admitted and subscribed. Twelve new runs each returned their own input and recorded one handler invocation. The default worker served 5 and the gated worker served 7 in the recorded run. TypeScript uses a plain subscription, so the split varies and the case does not require both workers to win an acquire. |
| `rust-default-worker-on-old-engine` | The default Rust worker completed a local step and a remote child on the old engine without a discovery probe. |
| `rust-old-engine-capability-gate` | The gated worker returned `ClientError::EngineIncompatible` with legacy status 501 and zero user-code calls. The default worker completed the same step-and-child workflow. |
| `rust-external-wait-old-to-new` | The task suspended on the old engine, stayed pending after the new engine started, and the same worker completed it after settlement through the new engine. |
| `rust-timer-old-to-new` | The timer was pending on the old engine, resolved once on the new engine, and a replacement worker completed the run once. |
| `rust-mixed-workers-on-new-engine` | Both workers were admitted and subscribed. Twelve new runs each returned their own input and recorded one handler invocation. The default worker served 4 and the gated worker served 8 in the recorded run. Rust uses a plain subscription, so the split varies and the case does not require both workers to win an acquire. |
| `elixir-default-worker-on-old-engine` | The default Elixir worker completed two durable child calls on the old engine without a discovery probe. |
| `elixir-old-engine-capability-gate` | The gated worker returned `EngineIncompatibleError` with legacy status 501 and zero user-code calls. The default worker completed the same workflow. |
| `elixir-external-wait-old-to-new` | The task suspended on the old engine, stayed pending after the new engine started, and the same worker completed it after settlement through the new engine. |
| `elixir-timer-old-to-new` | The timer was pending on the old engine, resolved once on the new engine, and a replacement worker completed the run once. |
| `elixir-mixed-workers-on-new-engine` | Both queue-group workers were admitted and subscribed. Twelve new runs each returned their own input and recorded one handler invocation. The default worker served 5 and the gated worker served 7 in the recorded run. The harness requires each worker to serve at least one, and the split varies between runs. |

## Named test evidence

The following tests support the capability statements. Except for the
compatibility harness, they do not establish engine-version skew.

| Surface | Named tests |
| --- | --- |
| Engine discovery over NATS and Connect | `engine_info_matches_over_nats_and_connect_for_one_responding_instance` in [tests/engine_discovery_test.rs](../tests/engine_discovery_test.rs) |
| TypeScript | `does not probe discovery for a default worker`, `refuses an engine that predates discovery`, and `lets an optional-only worker proceed when discovery is absent` in [engineDiscovery.test.ts](../sdks/ts/test/engineDiscovery.test.ts). The live same-revision test is [engineDiscoveryE2E.test.ts](../sdks/ts/test/engineDiscoveryE2E.test.ts). |
| Python | `test_worker_defaults_do_not_probe_discovery`, `test_missing_capability_fails_before_subscription_or_user_code`, and `test_legacy_engine_is_incompatible` in [test_engine_discovery.py](../sdks/python/tests/test_engine_discovery.py). |
| Rust | `worker_defaults_do_not_probe_discovery`, `legacy_nats_discovery_is_incompatible`, `legacy_connect_discovery_is_incompatible`, and `admitted_worker_completes_real_work_on_a_local_broker` in [engine_discovery_test.rs](../sdks/rust/durable-nats-sdk/tests/engine_discovery_test.rs). |
| Elixir | `default workers do not probe and subscribe normally`, `an old engine fails required admission before subscription`, and `a missing required capability fails before subscription or user code` in [engine_discovery_test.exs](../sdks/elixir/durable_nats_sdk/test/durable_nats/engine_discovery_test.exs). |
| TypeScript engine skew | `ts-default-worker-on-old-engine`, `ts-old-engine-capability-gate`, `ts-external-wait-old-to-new`, `ts-timer-old-to-new`, and `ts-mixed-workers-on-new-engine` in [observed.json](../conformance/compatibility/observed.json). |
| Rust engine skew | `rust-default-worker-on-old-engine`, `rust-old-engine-capability-gate`, `rust-external-wait-old-to-new`, `rust-timer-old-to-new`, and `rust-mixed-workers-on-new-engine` in [observed.json](../conformance/compatibility/observed.json). |
| Elixir engine skew | `elixir-default-worker-on-old-engine`, `elixir-old-engine-capability-gate`, `elixir-external-wait-old-to-new`, `elixir-timer-old-to-new`, and `elixir-mixed-workers-on-new-engine` in [observed.json](../conformance/compatibility/observed.json). |
| Cross-SDK invocation and replay | [conformance/interop.md](../conformance/interop.md) records same-revision invocation and replay evidence and the run-affinity rule. |
| Release evidence | [release-gate.md](release-gate.md) requires exact source revisions, artifact digests, broker configuration, and retained-data compatibility evidence. |

TypeScript, Rust, and Elixir ran in the compatibility harness. Their unit
and same-revision integration tests support the API behavior; the harness
cases named above establish the recorded old-engine and upgrade combinations.
