# TLA+ workspace

Formal models of protocols the code depends on, checked with TLC. A model
covers the design, not the Rust: a passing check means the design holds under
every interleaving within the model's bounds, and the code still needs its own
tests. TLA+ has its own toolchain (TLC), which is why it gets a workspace of its
own (ADR#0005).

## Checking

```sh
mise run --skip-tools tla:check                                   # every model config
mise run --skip-tools tla:check tlaworkspace/acp-commands/SharedFloor_TwoHosts.cfg
```

TLC runs in a container (`eclipse-temurin`, pinned by digest) with a pinned,
checksummed `tla2tools.jar` cached under `~/.cache/trogonai/tla`, so no host
needs Java. It uses whatever `docker` points at: OrbStack on macOS, or rootless
Podman on a Linux box.

Each `.cfg` states its expected result on its first line, and the check fails
when TLC finds anything else:

```
\* expect: pass
\* expect: violation NoStrandedCommand
```

A known gap stays as an expected violation, so fixing it shows up as a changed
result.

## Models

### `acp-commands`: agent hosts consuming COMMANDS

Agent hosts pull commands from one shared JetStream durable
(`acp-nats-agent`, `serve_js`). When the durable is lost, a host recreates it,
and where the recreated durable starts decides whether commands are skipped or
run twice. `AcpCommands.tla` describes the five designs it compares and its two
properties: `NoStrandedCommand` (no command is left that no host will ever
receive) and `NoDoubleRunOnAHost` (one host incarnation never runs a command
twice).

With N = 3 commands, one durable loss and one host crash, TLC finds:

| Design | Result | Config |
| --- | --- | --- |
| `LastSeen` (before #1493) | Strands a command still running when the durable is lost, once its host crashes. | `LastSeen_OneHost_NoRestart_Stranded` |
| | Runs a command another host settled again. | `LastSeen_TwoHosts_DoubleRun` |
| `OldestRunning` (#1493) | Holds on one host without restarts. | `OldestRunning_OneHost_NoRestart_Stranded` |
| | Strands a backlog published before the host subscribed: with nothing seen, the recreate starts at the subscribe time. | `OldestRunning_OneHost_Stranded` |
| | Strands a command a crashed host held: its pending state went with the durable. | `OldestRunning_TwoHosts_NoRestart_Stranded` |
| | Runs a settled command again on one host: it is pruned while nothing older runs, a redelivery of an older command then starts, and a recreate from that older command replays it. | `OldestRunning_OneHost_DoubleRun` |
| `AckFloor` | Holds on one host, and strands nothing on two. | `AckFloor_OneHost`, `AckFloor_TwoHosts_Stranded` |
| | A host recreating from a floor it read long ago replays commands another host settled and pruned since. | `AckFloor_TwoHosts_DoubleRun` |
| | A host starting while the durable is gone creates it at new commands (`DeliverPolicy::New`), skipping the backlog. | `AckFloor_TwoHosts_RestartCreates` |
| `SharedFloor` | Holds, for both properties, on two hosts with restarts and restarts that create the durable. | `SharedFloor_TwoHosts` |
| `WorkQueue` | Holds the same way, with COMMANDS on WorkQueue retention: acks delete commands and every durable starts at the beginning. A host must track a settled command until it sees it deleted; without that, a lost ack runs it twice. | `WorkQueue_OneHost`, `WorkQueue_TwoHosts` |
| | A successful double ack is no proof of deletion: while no durable exists, NATS 2.14 answers it and keeps the command. Trusting it runs a command twice. | `WorkQueue_OneHost_TrustDoubleAck` |

Configs whose results another one implies are left out: a one-host run is a
two-host run where the second host never acts, and turning an action off only
removes behaviours.

`SharedFloor` holds because of two details, the second found by TLC: a host
records the floor in the shared store before it prunes by it, and the recreate
starts at the shared floor alone rather than at the oldest command the
recreating host still runs.

`WorkQueue` holds with less machinery: the stream itself is the record of what
is unsettled, so there is no floor to keep. What it still needs is lost acks
handled: an ack can go to a durable that is gone, and an ack sent to a lost
durable may or may not delete the command, so a host keeps a settled command
until a double ack confirms it.

### `sandbox-operations`: broker replicas driving durable operations

Broker replicas drive sandbox operations (pause, resume, suspend, wake,
delete, rollback, create) by claiming their KV records
(`trogon-sandbox-broker`, `operations::ledger` and `core::operation_driver`).
A claim stamps `(owner, generation, renewed_at)`; another driver takes it over
once it is older than `STALE_CLAIM_AFTER`, and a starting broker takes over
claims at once during recovery. `SandboxOperations.tla` compares renewing the
claim or not, three startup rules, and fencing effects on the lease or not,
against two properties: `NoLiveTakeover` (a claim is never taken from a driver
that has not stopped since it claimed) and `NoLateEffect` (no effect lands on
the lease after its operation is done or a newer claim acted). The passing
design also checks `AllDone`, that every operation finishes.

With two brokers and two operations on one lease, TLC finds:

| Design | Result | Config |
| --- | --- | --- |
| The code: no renewal, startup takes every foreign claim, verbs unfenced | Takes a claim from a driver still working, with no crash or stall: `renewed_at` is written only by `claim`, so a claim reads as stale 60s after it was taken while a dispatch may run for 600s. | `Code_TwoBrokers_LiveTakeover` |
| | Lands the taken-over driver's effect after the operation finished, again with no fault: a pause from the first driver can undo the resume that followed. | `Code_TwoBrokers_LateEffect` |
| Fencing alone | Keeps the lease right with restarts and stalls, but drivers still run the same attempt side by side. | `Fenced_NoRenew` |
| Renewal, startup takes every foreign claim | A broker restart takes the claims of live peers: owner ids are per process, so every other owner looks like the previous process. | `Renew_StartupAll_LiveTakeover` |
| Renewal, startup takes only its own replica's claims, unfenced | Takes claims only from stopped drivers, but a driver that stalls past the timeout can lose its claim after it resumes, before it renews, and then act anyway. | `Renew_StartupOwn_Unfenced_LateEffect` |
| Renewal, own-replica startup, fenced | Holds for both properties, and every operation finishes, with a restart and a stall. | `Renew_StartupOwn_Fenced` |

So renewal is what stops healthy drivers from losing claims, and fencing is
what keeps a driver that did stall from acting on a superseded claim; neither
covers the other. The create path already fences its worker send:
`save_dispatch` checks the generation first. The lifecycle verbs run through
`execute_verb` with no claim token.

### `sandbox-worker-delivery` — delayed pause and resume requests

This companion to `sandbox-operations` splits a worker request into send, receipt,
effect and acknowledgment. One broker may take over a pause from another. A resume
can start after the current pause is acknowledged. Each request can wait in the
transport and again inside the worker. TLC checks that once the worker resumes
the sandbox, an older pause can never undo it (`ResumePreserved`). The passing
configurations also require both operations to finish under fair delivery and
processing (`BothFinish`).

Every configuration checks the claim at send. The worker variants compare the
operation's position on this lease and its claim generation. The production
freeze request carries only a lease ID. The passing durable design assumes
that the worker records the highest accepted pair atomically with applying
the effect. On worker restart the sandbox survives, queued work can be
redelivered, and only the volatile variant forgets the pair. The model covers
one lease, two operations, at most one takeover and at most one worker restart.
It omits request loss, duplicate deliveries of one attempt and a crash midway
through applying an effect and recording the pair.

| Where ordering is checked | Restart allowed | TLC result |
| --- | --- | --- |
| Broker checks only at send | No | An earlier, validly sent pause can take effect after the resume. |
| Worker checks on receipt | No | A pause already admitted to the worker's queue can run after the resume. |
| Worker checks when applying, remembers in memory | No | The resume is preserved and both operations finish. |
| Worker checks when applying, remembers in memory | Yes | A restart forgets the resume's position and admits the delayed pause. |
| Worker checks when applying, remembers durably | Yes | The resume is preserved and both operations finish. |

### E2B pause transition during worker restart

`e2b-pause-transition` refines the delayed worker effect into a pause waiting for
provider admission and a pause committed to a native transition. The original
worker disconnects once. A replacement then pauses and resumes the same sandbox.
E2B's public tests cover cancellation before and after transition acquisition,
and its connect handler waits for an in-progress transition. These sources motivate
the assumptions about cancellation and serialization. [Cancellation tests](https://github.com/e2b-dev/runtime/blob/75d4fae5065c4a0ebf3a2c4dfeb28f79d8fd9d99/packages/api/internal/orchestrator/pause_context_test.go#L82) · [Connect handler](https://github.com/e2b-dev/runtime/blob/75d4fae5065c4a0ebf3a2c4dfeb28f79d8fd9d99/packages/api/internal/handlers/sandbox_connect.go#L152-L185)

| Configuration | Assumptions and expected result |
| --- | --- |
| `CommittedWaits` | Disconnect cancels waiting work. Already committed work finishes and replacement calls wait for it. The acknowledged resume persists, and under weak fairness recovery finishes. |
| `CommittedCanOverlap` | Disconnect still cancels waiting work. Allowing the replacement to overtake a committed pause lets that pause undo the resume. |
| `LateAdmission` | Committed transitions serialize. A request still in transit at disconnect can first reach admission after the replacement has resumed, then pause the sandbox. |

The model combines each successful replacement call and its reply in one step.
It checks ordering for one sandbox. HTTP conflicts and failed state inspections
are exercised separately by the E2B worker tests.
