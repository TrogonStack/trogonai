# Interoperability qualification

The SDKs can share object state and command receipts. Client-to-worker
invocation and signal delivery each have their own codec rules. Workflow
replay still requires the SDK that wrote the journal.

## Evidence and revision

- `matrix.json` declares the supported combinations and the run-affinity rule.
- `observed.json` records the last real-engine run: per-scenario results,
  transport, writer, reader, engine revision, skip counts, replay probes, and
  journal layout snapshots.
- `harness/run_matrix.py` regenerates `observed.json` against a disposable
  NATS 2.14.6 broker and the local engine.
- `observed.json` names the engine commit, protocol version and task retry
  TTL of the recorded run, and states whether the working tree was clean.
  When it was not, a working-tree SHA-256 binds the evidence to those bytes.
  `observed.json` also records SHA-256 and byte size for the engine binary,
  Rust harness binary, TypeScript `dist`, and each harness source.
- All SDK package versions were `0.1.0`. The engine was
  `target/debug/durable-nats`; the Rust harness was
  `sdks/rust/durable-nats-sdk/target/debug/examples/interop_harness`.

The run's acceptance rollup is `passed: true`: all 17 invocation combinations
met their expected outcomes, all 61 signal scenarios met theirs, and all four
same-SDK replay probes completed.
That report predates the object scenarios.

## Durable objects

Run the [object contract](../docs/durable-objects.md) and actor checks from the
project root with Docker running and the SDK dependencies installed.

```sh
mise exec protoc@36.2 -- python3 conformance/interop/harness/run_matrix.py --objects-only
```

For each ordered pair of Rust, Python, TypeScript and Elixir, the harness
writes over NATS and reads over Connect, then repeats with the transports
reversed on a fresh key. Every SDK uses its native object API with unpadded
base64url JSON. No worker or workflow journal participates.

1. The writer deposits 10 and 5 under distinct command IDs.
2. A new reader process sees 15. It retries the first command and gets 10,
   then changes the input under the same ID and gets `command_conflict`.
3. The reader deposits 2. A new writer process retries that deposit and
   confirms both the receipt and the current balance are 17.

For the same transport and language pairs, the exclusive test starts a
second process after the first process enters its handler. A 1,600 ms
handler outlasts its initial 1,000 ms lease. The test checks the gap between
handler entries spans at least the original lease, both writes succeed in
sequence, and retrying the first command returns 10 without a second handler
entry. The final view must still read 15. Per-SDK live tests also hold a turn
open while checking an independent key, a competing caller and a view.

The FIFO test holds one key while Rust, Python, TypeScript and Elixir
each register a deposit of 1. A temporary entry verifies queue depth after
each registration and withdraws immediately. Releasing the holder must give
the four callers balances of 1, 2, 3 and 4 in registration order. A second
run reverses the transport for every SDK.

The object-only command exits nonzero on any failed row. Pass `--output`
with a separate path to save the report. By default this mode leaves
`interop/observed.json` untouched. A full run includes `objectRows`, `turnRows`,
`fifoRows` and `actorRows`. All four checks must pass.

## Durable actors

Run the [actor recovery](../docs/durable-actors.md) cases alone with Docker
and all four SDKs installed. The command starts a disposable broker and
engine. It leaves the historical report untouched.

```sh
mise exec protoc@36.2 -- python3 conformance/interop/harness/run_matrix.py --actors-only --output target/interop/actors.json
```

Eight cases rotate the submitter, worker, replacement and observer through
Rust, Python, TypeScript and Elixir. Each rotation runs with NATS and Connect
in both directions. The submitter queues A and B and exits. A second client
retries A and exits. A increments a counter four times and B increments it
three times. Before each increment the worker appends the ID, attempt and
step to a separate file. It checkpoints after each increment. After step
three of A, the worker waits. The observer verifies A is running, B is
queued and another claim is idle. The harness
kills the worker process group and waits out the two-second lease.

A different SDK must resume A at step four on attempt two with result 4
before taking B. B finishes on attempt one with result 7. A fresh client
reads both results. The harness checks all seven ledger entries in order,
including the transition from A's first attempt to its second.
The test exercises explicit checkpoints with a shared JSON schema. Workflow
journal replay has separate compatibility rules. The report records each
case under `actorRows` and the aggregate in `acceptance.actors`.

Each rotation also inspects A's recorded lease expiry and runs a child
actor scenario. Look under `actorRows[].coordination` in the new report.

1. The caller submits a parent, a follow-up on the same key and two ordered
   instructions. The worker checkpoints the instructions, submits a child
   on another key and waits. The worker process exits.
1. The observer retries the first instruction and adds another. A page of
   size one must show the child address, one pending instruction and a
   cursor for the queued follow-up. The observer runs the child. Its
   terminal result makes the parent eligible without an explicit resume.
1. The replacement reads the checkpoint and remaining instruction. It
   returns the child's result and instructions in sequence order on the
   original attempt. The harness then runs the follow-up, checks the
   independent effect log and reads both final results in a fresh process.
   Retrying the last instruction after completion must return the same
   result and leave the instruction queue empty.

The engine must advertise `object.coordination.v1`. The SDKs use their
public actor APIs and the same JSON data shape without codec adapters.
The historical `observed.json` describes its recorded revision only.

## Terms

- `native` means the SDK's documented high-level start path and default codec
  work without harness adaptation.
- `wire-adapted` means the same operation works when the caller deliberately
  supplies the receiver's required wire shape or codec. It is not a native
  compatibility claim.
- `native-low-level` means a supported lower-level SDK transport path, used
  here for the NATS request row.
- `writer` is the SDK whose worker wrote the run journal. `reader` is the SDK
  invoking or observing the run.
- For signal rows, `writer` is the sending SDK and `reader` is the SDK that
  receives, observes, or conflicts with the message. `origin` scopes the
  logical inbox.
- `skips` counts scenario cells not exercised in that row. It does not count
  unqualified combinations, which are reported separately.
- `external` is external settlement of a durable remote child. The worker's
  `wait` function creates a remote `gate` child and suspends; the client
  settles that child and the parent resumes with `awake`. This uses the
  engine's settlement/callback path in every SDK. The matrix uses this uniform
  child mechanism and makes no claim about each SDK's public external-wait
  helper, which is covered by that SDK's own tests.
- `unknown` is a caller-side outcome: the worker runs a 120 s function, the
  caller applies a 2 s deadline, and the root remains `pending`. It is not an
  engine `InterruptedError` or an effect-uncertainty claim.

## Client-to-worker invocation

High-level clients send requests over Connect-RPC HTTP. Workers receive
execute messages over NATS. The low-level NATS request row uses Python's public
`NatsNetwork`; worker delivery remains NATS.

`observed.json` has one row per combination. The table below is the last run.
`skips` is 2 for combinations that ran only `resolve` and `external`, 3 for the
NATS-only row, and 0 for the same-SDK diagonal that ran all four scenarios.

| Client | Worker | Request | Delivery | Qualification | Resolve | Reject | Unknown | External | Skips |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Rust | Rust | Connect | NATS | native | resolved | rejected | unknown | resolved | 0 |
| Rust | Python | Connect | NATS | wire-adapted | resolved | - | - | resolved | 2 |
| Rust | TypeScript | Connect | NATS | wire-adapted | resolved | - | - | resolved | 2 |
| Rust | Elixir | Connect | NATS | wire-adapted | resolved | - | - | resolved | 2 |
| Python | Rust | Connect | NATS | wire-adapted | resolved | - | - | resolved | 2 |
| Python | Python | Connect | NATS | native | resolved | rejected | unknown | resolved | 0 |
| Python | Python | NATS | NATS | native-low-level | resolved | - | - | - | 3 |
| Python | TypeScript | Connect | NATS | native | resolved | - | - | resolved | 2 |
| Python | Elixir | Connect | NATS | native | resolved | - | - | resolved | 2 |
| TypeScript | Rust | Connect | NATS | wire-adapted | resolved | - | - | resolved | 2 |
| TypeScript | Python | Connect | NATS | native | resolved | - | - | resolved | 2 |
| TypeScript | TypeScript | Connect | NATS | native | resolved | rejected | unknown | resolved | 0 |
| TypeScript | Elixir | Connect | NATS | native | resolved | - | - | resolved | 2 |
| Elixir | Rust | Connect | NATS | wire-adapted | resolved | - | - | resolved | 2 |
| Elixir | Python | Connect | NATS | native | resolved | - | - | resolved | 2 |
| Elixir | TypeScript | Connect | NATS | native | resolved | - | - | resolved | 2 |
| Elixir | Elixir | Connect | NATS | native | resolved | rejected | unknown | resolved | 0 |

`-` means the scenario was not exercised in that row. The 27 invocation skips
are those cells, not failed or hidden tests.

### Why six native combinations need wire adaptation

The default payload codecs are not identical:

| SDK | Default payload encoding | Accepted by |
| --- | --- | --- |
| Rust | JSON, padded standard base64 | Rust, Python, TypeScript |
| Python | JSON, base64url without padding | Python, TypeScript, Elixir |
| TypeScript | JSON, base64url without padding | Python, TypeScript, Elixir |
| Elixir | JSON, base64url without padding | Python, TypeScript, Elixir |

Elixir rejects the standard `+`/`/` alphabet and padding. Rust's standard
reader rejects URL-safe `-`/`_` and unpadded input. Consequently:

- Rust native to Python or TypeScript can send the request, but cannot decode
  the worker's URL-safe result with its default codec. The harness decodes the
  result explicitly.
- Rust native to Elixir cannot send the request either. The harness supplies a
  URL-safe request `Value` and decodes the result explicitly.
- Python, TypeScript, or Elixir native to Rust cannot have the Rust worker
  decode their URL-safe param. The harness uses the standard-base64 codec for
  both request and result.

Worker argument shapes also differ:

| Worker | Param shape the function receives |
| --- | --- |
| Rust | With `workflow:args`, the param is decoded as an array of `Value` arguments. Without that tag, the whole param is passed as one `Value`. The harness `echo` accepts both forms. |
| Python | A decoded `{func, args, kwargs}` object. |
| TypeScript | A decoded argument array. |
| Elixir | A decoded argument list. |

These are the qualified wire rules. They are not reasons to claim a universal
argument encoding. In particular, argument digests are SDK-local and are not
portable; see "Argument digests are not portable" in `conformance/README.md`.

## Signal inbox

The signal plane drives logical inboxes through the SDK signal clients against
the same engine. It uses Connect-RPC `SignalService` and a unique origin per
scenario. No worker participates, so this plane makes no journal replay
claim.

`native` means both SDKs share a payload codec family. `wire-adapted` means
the sender supplies the receiver's required payload wire shape. It is not a
native codec compatibility claim.

### Signal codec rule

The sender is the caller and the receiver is the observer, so adaptation is
sender-side:

| Sender | Receiver | Adapter |
| --- | --- | --- |
| Rust | Python, TypeScript, or Elixir | Encode the payload `Value` as URL-safe base64 without padding. |
| Python, TypeScript, or Elixir | Rust | Use padded standard-base64 payload encoding. |
| Rust | Rust | None. |
| Python, TypeScript, or Elixir | Python, TypeScript, or Elixir | None. |

The `sendReceive`, `roundRobin`, and `rollover` payloads carry a probe string
whose standard base64 contains
`+` and `/` at any byte alignment, so a payload sent in the wrong alphabet is
visible to a strict receiver. Only the Elixir receiver enforces the URL-safe
alphabet today. The Python and TypeScript decoders also accept standard
characters, which is an implementation detail rather than a contract, so the
Rust sender adapts for every non-Rust receiver.

The engine's dedupe hash covers the encoded payload data and sorted header
names. Two SDKs therefore need the same wire payload bytes for a duplicate.
Within one codec family the native encoding already agrees. Across families,
the dedupe scenarios use URL-safe no-pad as the common encoding for both
senders, which requires the Rust sender adapter.

### Signal scenarios

| Scenario | Coverage | Expected outcome |
| --- | --- | --- |
| `sendReceive` | All 16 ordered pairs | `received` |
| `roundRobin` | One inbox across all four SDKs | `chained-across-four-sdks` |
| `rollover` | All 16 ordered pairs | `rolled-over` |
| `dedupe` | All 16 ordered pairs | `duplicate-and-conflict` |
| `receiptClose` | All 12 ordered pairs with distinct SDKs | `closed` |

`sendReceive` checks the decoded payload, headers, `messageId`, sequence, and
delivery count at the receiver.

`roundRobin` drives one inbox from Rust to Python to TypeScript to Elixir and
back to Rust. Each receiver checks the preceding sender's payload and
`messageId` at the next cursor.

`rollover` binds generation 1, sends two messages, and consumes the first.
The other SDK binds generation 2 and receives the second message at sequence
2, proving that the logical cursor continues at the first unconsumed
sequence. Both SDKs then receive at generation 1, cursor 1, and must observe
`data.code = generation_closed`. Cursor 1 is deliberately used because it has
no assignment. Cursor 0 has a replay-stable assignment and would replay the
first message instead of reporting the closed generation.

`dedupe` sends the same `(inbox, signal, messageId)` and payload from two
SDKs. The second send must return `duplicate: true` with the original sequence
and payload hash. A different payload from the second SDK must return status
409 with `data.code = conflict`. Every SDK observes the conflict as the second
sender.

`receiptClose` has a different SDK than the sender read the receipt, close the
inbox, and read the retained receipt after compaction.

All 61 signal scenario rows passed. `observed.json` records the per-step
results, checks, commands, codecs, writer/reader SDKs, and engine revision.
Its `signalCodes` object shows `generation_closed` and `conflict` observed by
every SDK.

## Journal replay

Replay is a separate plane. The engine does not know which SDK wrote a journal
or which SDK should read it. Worker groups are only routing domains.

### Run-affinity rule

A run's live replay and worker takeover must stay on the SDK that wrote its
journal. A replacement worker for a run must be the same SDK. Do not mix SDKs
in the worker group that serves an in-flight run, and do not start a run in a
group that can deliver its tasks to a different SDK. Client language does not
change this rule: a cross-language client invokes a run, but the worker that
replays it remains the writer's SDK.

The offline replay probes below are diagnostics, not a takeover
qualification. They can complete on a narrow journal while still missing
argument-digest, identity, marker, or value-encoding semantics that a live
takeover needs.

### Observed replay matrix

Each cell is the offline replay probe outcome for the `wait` workflow. The
diagonal is qualified. Every off-diagonal cell is unqualified even when the
probe completed.

| Writer \\ Reader | Rust | Python | TypeScript | Elixir |
| --- | --- | --- | --- | --- |
| Rust | completed (qualified) | diverged | new-effect | completed (unqualified) |
| Python | diverged | completed (qualified) | new-effect | diverged |
| TypeScript | new-effect | new-effect | completed (qualified) | new-effect |
| Elixir | completed (unqualified) | diverged | new-effect | completed (qualified) |

Observed details worth preserving:

- TypeScript writes `<root>.<seq>`; Rust, Python, and Elixir write
  `<root>/<seq>`. A slash writer has no child at the TypeScript reader's dot
  probe, and a TypeScript writer has no child at a slash reader's probe.
- Slash writers and readers can still disagree. Python and Elixir probes
  diverged on the child argument digest. Rust and Python probes diverged on
  child identity or arguments.
- Elixir writer to Rust reader completed with `matches_stored: false`: the
  replayed value did not equal the stored value encoding. Rust writer to
  Elixir reader completed on this narrow workflow, which does not generalize
  to arbitrary journals or live takeover.
- Same-SDK replay completed for all four SDKs with one replayed call.

Journal snapshots in `observed.json` show the layout directly:

| Writer | Layout | Child |
| --- | --- | --- |
| Rust | slash | `<root>/0` |
| Python | slash | `<root>/0` |
| TypeScript | dot | `<root>.0` |
| Elixir | slash | `<root>/0` |

## Existing cases reused

The following pre-existing interop cases were run alongside the new harness:

| Command | Result |
| --- | --- |
| `cargo test --test nats_write_connect_read --test connect_write_nats_read --test connect_settle_sdk_get -- --ignored` | 3 passed |
| `DURABLE_NATS_E2E=1 uv run --directory sdks/python pytest tests/test_interop_with_rust_sdk.py -q` | 1 passed |
| `DURABLE_NATS_E2E=1 pnpm --dir sdks/ts test test/interop.test.ts` | 1 passed |

These cover Connect-RPC writes read through NATS, NATS writes read through
Connect-RPC, Connect settlement read by the Rust SDK, Python-to-Rust-CLI
visibility, and TypeScript-to-Python visibility. The new matrix adds worker
invocation, result outcomes, replay separation, and explicit qualification.

## Commands

Build the local artifacts, then run the whole matrix. The orchestrator starts
a disposable NATS container and engine, runs every row, and writes
`observed.json` plus logs under `target/interop/<run-id>/`.

```bash
cargo build --bin durable-nats
pnpm --dir sdks/ts build
cargo build --manifest-path sdks/rust/durable-nats-sdk/Cargo.toml --example interop_harness
python3 conformance/interop/harness/run_matrix.py
```

Add `--strict` to exit non-zero when an exercised acceptance expectation
fails. Commands stored in `observed.json` are relative to the project root.

Use existing services, or skip rebuilds after the first run:

```bash
python3 conformance/interop/harness/run_matrix.py \
  --nats-url nats://127.0.0.1:4222 \
  --engine-url http://127.0.0.1:8080 \
  --skip-build
```

Representative individual rows, from the project root:

```bash
# Native TypeScript client to Python worker, resolve.
node conformance/interop/harness/ts/ts_harness.mjs client \
  --nats nats://127.0.0.1:4222 --http http://127.0.0.1:8080 \
  --group workers-python --worker-sdk python --scenario resolve --id interop-demo

# Wire-adapted Python client to Rust worker, external settlement.
uv run --directory sdks/python python \
  conformance/interop/harness/python_harness.py client \
  --nats nats://127.0.0.1:4222 --http http://127.0.0.1:8080 \
  --group workers-rust --worker-sdk rust --scenario external --id interop-demo-rust \
  --codec standard

# Low-level NATS request transport, Python client and worker.
uv run --directory sdks/python python \
  conformance/interop/harness/python_harness.py client \
  --nats nats://127.0.0.1:4222 --http http://127.0.0.1:8080 \
  --group workers-python --worker-sdk python --scenario resolve \
  --id interop-demo-nats --request-transport nats

# Offline replay probe against a writer origin.
uv run --directory sdks/python python \
  conformance/interop/harness/python_harness.py replay \
  --nats nats://127.0.0.1:4222 --http http://127.0.0.1:8080 \
  --group workers-python --root-id interop-demo
```

Workers are started with the `worker` subcommand in each harness. The Rust
harness is the `interop_harness` example; the Elixir harness runs under
`mix run`; the TypeScript harness runs on Node against `sdks/ts/dist`.

## Gaps and non-claims

- No hosted CI run, published package, registry release, or installed
  distribution is covered here.
- Only NATS 2.14.6 and the recorded engine revision were exercised. Version
  skew and engine upgrades are separate qualification work, recorded in the
  [compatibility guide](../docs/compatibility.md).
- Cross-SDK live worker takeover was not exercised and is explicitly
  unqualified. The replay probes are offline diagnostics only.
- Rejection and unknown outcomes were exercised on the same-SDK diagonal.
  Cross-SDK rows covered resolve and external settlement. The NATS row
  covered resolve only.
- The `unknown` outcome is a caller deadline with a pending root. It does not
  establish interrupted-effect behavior, provider reconciliation, or
  `unknownOutcome` from a worker stop.
- For workflow invocation, low-level NATS requests were exercised from Python. Equivalent
  lower-level NATS construction in the other SDKs was not exercised. The
  existing raw Rust transport tests cover NATS/Connect bridging, not a full
  cross-SDK worker invocation.
- Signal scenarios use Connect-RPC `SignalService`. NATS signal transport,
  waiting receives, expiry, capacity, and `workflow_finished` are not part of
  this cross-SDK matrix; they are covered by the SDK signal tests.
- No Wasm worker, mixed-engine deployment, capability-gated routing, or
  multi-tenant origin is part of this matrix.
