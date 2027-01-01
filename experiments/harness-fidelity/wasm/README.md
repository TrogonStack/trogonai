# Run the WASM composition experiment

Use this experiment to see what changes when TrogonAI, Pi, FreeHand and a
mixed agent run the same configuration task. The [goal](../GOAL.md) defines
the acceptance criteria. The [plan results](plan-results.md) show the
external configuration test. The [registry results](registry-results.md)
cover durable revisions and production plan admission in WASM. The
[extended trials](extended-results.md) cover independent launches, the
live provider, signed registration, shell behavior and interrupted turns.

## Add an agent without rebuilding

Use the repository mise tools, the Rust `wasm32-unknown-unknown` target,
Python 3.10 or later, Buf with the repository plugins, wasm-tools, WAC
and Wasmtime. From the repository root, build once and run an external
registration.

```sh
cd experiments/harness-fidelity/wasm
mise exec -- ./build.sh
mise exec -- python3 -B run.py --no-build --agent hybrid.json
mise exec -- python3 -B prove.py
```

[The external registration](hybrid.json) combines Pi's opening and file
tools, FreeHand's Bash presentation, transcript and fallback history, and
the TrogonAI completion check. It has no entry in [the catalog](agents.json).
To create another combination, save a copy under a new name, change
`agent`, select settings and pass the file to `--agent`. Use a new
positive revision for each change to an existing agent. This command
isolates each registration. For persistent identities use the registry
commands below.

| Setting | Effect |
| --- | --- |
| `opening` | `Builtin`, `Pi` or `FreeHand` supplies the base prompt, provider presentation and step policy. |
| `command` | `Workspace` supplies the workspace shell. `Pi` and `FreeHand` select a Bash schema, validation and result rendering. |
| `file_tools` | Add Pi read, edit and write around the selected Bash tool. The workspace shell rejects this combination. |
| `history` | `Builtin` sheds older history, `Pi` summarizes it and `FreeHand` uses fallback compaction. This also selects the summary prompt and cache policy. |
| `transcript` | Enable the FreeHand transcript hook. |
| `system_guidance` | Put workspace guidance in the system prompt when true or in the first user message when false. |
| `completion` | Require the independent workspace check before the edit task can succeed. |

These settings configure behavior. The workload supplies live grants
separately. The edit task uses automatic permission decisions and
revokes mutation on reopen. The isolated protocol replay uses the
preauthorized fixture workspace, the matching Pi or FreeHand guidance
placement and no edit-task completion contract. Unsupported bindings fail.

[The proof driver](prove.py) changes the agent name, then the Bash choice,
without rebuilding. It compares edits, read-only restarts, permissions,
transcript edits and premature completion in both orders. It also tries
substituted registrations, plans and checkpoints. To check history
separately with the private archive described below, run
`mise exec -- python3 -B pressure.py`. This control varies only the
history setting under a long scripted conversation.

## Register an agent in JetStream

From the repository root, build the native storage adapter and the WASM
component. The proof requires Docker. It provisions a disposable JetStream
server through the repository test support and leaves configured streams
alone.

```sh
(cd rsworkspace && mise exec -- cargo build --locked -p trogon-session-plan --example agent_registry_io)
cd experiments/harness-fidelity/wasm
mise exec -- ./build.sh
mise exec -- uv run --no-project registry.py prove
```

The hosted commands use uv to install pinned Wasmtime Python bindings
and signing dependencies. The [driver](registry.py) registers the external agent, edits the file,
activates a new revision and launches it. It then resumes both sessions
in fresh WASM instances. It checks the Bash schema on each new session
and verifies that neither restart writes again.

### Use an existing protected registry

Use a dedicated registry for this experiment. The operator must authorize
the identity, placement and proposal before invoking the trusted writer.
The driver takes an Ed25519 `did:key` as the identity. The JSON `agent`
field supplies the display name at provisioning. No private key goes into
the registration. The placement is `harness-fidelity`.

Set `NATS_URL` and the repository's NATS client authentication settings
for the storage process. Set `AGENT_REVISION_STREAM`,
`AGENT_REVISION_PREFIX`, `AGENT_CONFIGURATION_STREAM`,
`AGENT_CONFIGURATION_PREFIX` and `AGENT_REGISTRY_REPLICAS` explicitly.
If the operator needs to provision these streams, run the following
from this directory after building the adapter.

```sh
../../../rsworkspace/target/debug/examples/agent_registry_io --provision </dev/null
```

The registry owner controls the process, policy file, signer endpoints
and the storage connection. Restrict access to them. Launching the adapter
directly grants storage access. Never expose it as a public command handler.

The policy is a UTF-8 JSON object up to 16 KiB. Set `project` to
`harness-fidelity`, `agent`, `caller` and `approver` to public Ed25519
`did:key` values and `artifact` to the lowercase SHA-256 hex digest of
`hosted.wasm`. Set `operations` to the allowed subset of `provision`,
`activate`, `resolve` and `launch`. Set `expires` to a Unix time in seconds
and `generation` to a positive integer. Increase the generation on each
replacement. Publish by atomically replacing the policy while holding an
exclusive flock on the same path with `.lock` appended. The owner holds a
shared lock through each append and lookup. A launch needs both resolve
and launch permission. Registration needs resolve for readback.

Point the following variables at local Unix sockets. Each signer receives
one JSON line with a `message` string. It must independently authorize the
exact request, then return the 64-byte Ed25519 signature as 128 hex digits
and a newline. The signed UTF-8 string contains five newline-separated
fields with no trailing newline. They are `trogon.registry.v1`, the role
(`caller`, `identity` or `approval`), a fresh 32-byte nonce in hex, the
SHA-256 hex digest of the exact policy bytes, and the JSON request. The
request binds the agent, linked artifact, history position, event count
and action including any proposed settings, proposal ID or restart bytes.
The approval signer must be independent of both caller and agent. A new
challenge is issued for every operation. Signers must refuse requests they
cannot validate. Keep private keys outside the driver and guest.

Use an approved `AGENT_DID` and revision 1 for provisioning. The second
command reloads that revision by identity. The last command activates
the next revision from a separate JSON file.

```sh
mise exec -- uv run --no-project registry.py --policy "$POLICY" --caller-socket "$CALLER_SOCKET" --identity-socket "$IDENTITY_SOCKET" register "$AGENT_DID" hybrid.json
mise exec -- uv run --no-project registry.py --policy "$POLICY" --caller-socket "$CALLER_SOCKET" run "$AGENT_DID"
mise exec -- uv run --no-project registry.py --policy "$POLICY" --caller-socket "$CALLER_SOCKET" --approval-socket "$APPROVAL_SOCKET" register "$AGENT_DID" next.json --proposal "$PROPOSAL_ID"
```

Keep the linked component for any revision you need to run. Rebuilding
to different bytes changes the implementation pin. Reusing a revision
or proposal fails. If confirmation fails after writing, inspect the
protected history before retrying. Another writer may have advanced it.

## Replay the recorded FreeHand and Pi scenarios

Use [the replay results](replay-results.md) to see what matches the pinned
agents. Each scenario asks a specific question. For example, after the model
asks Pi to edit a file, does the next request contain the same tool result,
and did the same bytes change on disk? In this test the disk is a guest
memory filesystem.

The comparison needs the private [paired host inputs v2 recordings](../live/README.md#run-with-paired-host-inputs).
The reference directory contains `ref-1` through `ref-4`, each with one
JSON file per case. If you used the live guide's `reference-1` through
`reference-4` directory names, point `ref-1` through `ref-4` symlinks at
them inside a separate private directory and use it as `REFERENCE_DIR`.
The driver can discover a single local archive in the checkout.
Otherwise pass `--references "$REFERENCE_DIR"`. The public fixtures
alone cannot establish a match against upstream.

From the repository root, build once, run a short comparison, then run the
full inventory. Use the same tools as the composition trial below.

```sh
cd experiments/harness-fidelity/wasm
mise exec -- ./build.sh
mise exec -- python3 -B replay.py fh.bash.exit-footer pi.edit.edits-array --trials 1
mise exec -- python3 -B replay.py --jobs 6
```

Rebuild after changing guest sources. For faster diagnosis use
`--skip-budget` to omit the 1,000-step FreeHand loop. The summary reports
both the selected cases and inventory size. Each selected case must pass
every selected repeat. A missing recording, failed execution, unsupported
command or difference exits unsuccessfully. Run the observer tests with
`mise exec -- python3 -B -m unittest test_run test_replay`.

The [fixture loader](fixtures.py) verifies the starting tree, frozen case,
script and launch inputs against the archived pair. The guest receives only
inputs, including the model's scripted replies. The [replay guest](src/replay.rs)
runs the production turn loop, style, tools, session and Responses adapter.
Its [offline peer](src/replay/wire.rs) observes the encoded POST before
returning scripted HTTP errors or server-sent events. Its
[command interpreter](src/replay/commands.rs) executes the fixture grammar
against guest state. Neither path calls a host shell or a network service.
The separate WIT provider and utility used by the composition trial are
linked but idle on this path.

The [observer](replay.py) starts a new Wasmtime process per prompt and
forwards the guest checkpoint and receipt for a continuation. It compares
requests and outcomes after execution. Inspect `comparison.first_difference`
in the private JSON Lines capture under `.trogonai/analysis/`. The path
locates the first different request field. Read `turns` for tool events,
command captures, workspace digests, stop outcomes and errors. Keep the
capture private.

## Exercise independent launches, live inference and recovery

Run these after building both components. The stock comparison expects
four stock reference directories in the same layout as the paired archive.
Pi reports the fixture's system Bash path on an independent launch and
the private alias on a paired launch. Use `--references` to override
automatic discovery. A mismatch returns
exit code 1 and remains in the denominator. The shell and recovery probes
use the closed component and need no archive.

```sh
mise exec -- python3 -B stock.py --jobs 6
mise exec -- python3 -B shell_proof.py
mise exec -- python3 -B recovery.py
mise exec -- uv run --no-project --with wasmtime==46.0.1 --with cryptography==51.0.1 --with base58==2.1.1 python -B -m unittest test_run test_replay test_stock test_hosted
```

Start a model server on IPv4 loopback with an OpenAI Responses endpoint
that accepts streaming and tools. Substitute its port and model alias.

```sh
mise exec -- uv run --no-project live.py --local-port 41327 --model qwen3
```

The [live probe](live.py) sends a fixed synthetic prompt from an empty
guest workspace in both style orders. It expects a nonempty answer,
one request and no tools or writes. It reports exact answer agreement
separately. The guest gateway encodes the POST and decodes SSE. The
transport permits one bounded response up to 2 MiB and buffers it before
delivery. It follows no redirects. Only explicit `--openai` in place of
`--local-port` sends requests to the hosted OpenAI service using
`OPENAI_API_KEY` in the transport. That option may incur charges.

## Run the composition trial

From the repository root, run the following commands.

```sh
cd experiments/harness-fidelity/wasm
mise exec -- python3 -B run.py
```

The driver builds the locked workspace, checks the WIT surfaces, reproduces
the link byte for byte and runs the trials serially. To inspect just the
four configurations, pass their names.

```sh
mise exec -- python3 -B run.py ordinary pi freehand mixed
```

The last column counts guest turns. Each successful edit uses a fresh
process for the edit and another for the restart. An additional guest
invocation prepares the plan for each trial. A negative control passes when the guest observes its
specified refusal. The driver exits unsuccessfully if a guest fails, a
binding differs or the source changes. Finish building before running any of the drivers. Each driver checks
that relinking reproduces the loaded bytes.

The private JSON Lines capture lives under the checkout's
`.trogonai/analysis/`. The first line pins source revision, local source
changes, component digests, runtime, fuel and stack limits. Two records
describe the incomplete links. Each trial has its own `turns` array.
Read `requests` in order, then compare `reviews`, `events`, `captures`
and `facts`. The session ID is deterministic and reused in isolated stores.
Use the capture, trial index, session, turn and call ID together. Keep
captures local. They contain the full conversations and checkpoints.

## What executes where

- [The driver](run.py) passes the selected registration, workspace,
  session and linked component digest to a fresh guest. The guest
  [packs typed settings](src/plan.rs) as
  [HarnessSettings](proto/trogonai/harness/fidelity/v1alpha1/harness_settings.proto)
  inside Trogon Proto's [AgentConfiguration](../../../proto/trogonai/agents/agents/v1alpha1/agent.proto).
  It returns a framed configuration and
  [SessionExecutionPlan](../../../proto/trogonai/session/plans/v1alpha1/session_execution_plan.proto).
  JSON is the editable input format. The settings carried in the plan
  are Protobuf bytes.
- Both [composition](src/lib.rs) and [protocol replay](src/replay.rs)
  send the plan to [the same admission code](src/admission.rs) before
  opening the [ACP runtime](src/runtime.rs). It matches both frames
  against the trusted registration, session, working directory and
  artifact pin using the [production decoder and source checks](../../../rsworkspace/crates/session/trogon-session-plan/src/source.rs).
  It decodes the effective settings from the admitted plan.
  Every reopen must also match the exact plan in the checkpoint.
  The inline controls supply isolated registrations. The persistent
  [registry path](src/registry.rs) folds protected history inside WASM
  and loads the recorded configuration bytes. The storage adapter and
  loader must be trusted. The hosted guest checks [signed operations
  and a local policy lease](src/authority.rs). The platform owner controls
  publication of local policy and access to storage.
- [The composition](src/compose.rs) selects the prompt, tools, instruction
  placement and hook. The launch uses a fixed offline model, zero transport
  retries and automatic permissions. The [scripted provider](provider/src/lib.rs)
  sees offered tools and messages over [WIT](wit/trial.wit). It requests a
  read, an edit, verification and a final answer. Without file tools it
  requests equivalent shell operations. Separate review requests receive
  caution. The guest answers resulting permission prompts using live grants.
- [The shell](src/shell.rs) recognizes the shipped command wrappers and
  uses [WASM utilities](utility/src/lib.rs) for literal `echo`, `cat`,
  `sed -i`, `grep -F` and `-Fx`, `head` and `tail` with `-n`, `wc` with
  `-l` or `-c`, `true` and `false`. Quoting, escapes, pipelines, `&&`,
  `||` and `;` work within eight steps, 4 KiB of script and 256 KiB of
  data per stream. It checks the root, file and write grant. There is no host process, startup script or general Bash parser.
  Unsupported commands fail. The completion checker compares every workspace
  file with a fresh expected fixture independently of command output.
- [Event projection](src/events.rs) joins serial calls with observed
  results and file bytes. It round-trips generated session Protobufs and
  stores raw output replay separately from rendered text. A file receipt
  pins the old and new bytes. [Recovery](src/store.rs) carries the canonical
  session, journal and accepted transcript across processes. The receipt
  detects blob substitution under trusted storage. It cannot authenticate
  an untrusted loader that changes both blob and digest.
- [The guest checks](src/verify.rs) require the expected tools, guidance,
  completion outcome, actual command evidence and exact workspace. A
  resumed session has no mutation grant. It must recall the change with
  one provider request and no tool work. [The checkpoint](src/checkpoint.rs)
  covers completed text turns and a controlled interruption before
  the final reply. [Same-turn recovery](src/recovery.rs) verifies the open
  journal and all three tool results before resuming without a new prompt.
  Power loss before persistence and image attachments need separate tests.

## Reproduce a control

The default suite runs each pair in both orders with fresh state. Timing
includes process startup and compiler cache effects. Use it for diagnostics
only. The controls compare behavior.

| Question | Baseline and treatment |
| --- | --- |
| Which command schema, argument validation and footer apply? | `mixed`, `pi-command` |
| Which parts of a long capture reach the model? | `long-mixed`, `long-pi` |
| Which message carries the guidance? | `mixed`, `user-guidance` |
| Does the next request adopt a valid edit and reject malformed JSON? | `valid`, `malformed` |
| Can an offered edit run after permission is refused? | `file-allowed`, `file-denied` |
| Can the shell write with the mutation grant revoked? | Each configuration and its `-denied` variant |
| Can the same premature answer finish the task? | `unchecked`, `early` |
| Does an overlapping second edit leave the original file intact? | `pi`, `overlap` |
| Can a missing tool, unknown contract or changed component run? | `mixed` against `missing-tool`, `bad-plan` and `bad-pin` |

Two additional probes repeat FreeHand long output and Pi's explicit
`/compact` operation. Run the native helper tests separately with
`mise exec -- cargo test --workspace --locked --lib`. These tests are
development checks. Only Wasmtime invocations supply candidate evidence.
