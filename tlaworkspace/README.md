# TLA+ workspace

Formal models of protocols the code depends on, checked with TLC. A model
covers the design, not the Rust: a passing check means the design holds under
every interleaving within the model's bounds, and the code still needs its own
tests. TLA+ has its own toolchain (TLC), which is why it gets a workspace of its
own ([ADR#0005](../docs/adr/0005-polyglot-workspace-layout.md)).

## Checking

```sh
mise run --skip-tools tla:check                                   # every model config
mise run --skip-tools tla:check tlaworkspace/acp-commands/SharedFloor_TwoHosts.cfg
```

TLC runs in a container (`eclipse-temurin`, pinned by digest) with a pinned,
checksummed `tla2tools.jar` cached under `~/.cache/trogonai/tla`, so no host
needs Java. It uses whatever `docker` points at: OrbStack on macOS, or rootless
Podman on a Linux box. CI (`.github/workflows/ci-tla.yml`) checks each config
in its own job whenever a spec, a config or the check changes.

Each `.cfg` states its expected result on its first line, and the check fails
when TLC finds anything else:

```
\* expect: pass
\* expect: violation NoStrandedCommand
\* expect: violation liveness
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
covers the other. The broker now follows the passing design: a driver renews
its claim every `CLAIM_RENEW_EVERY` while it runs, an owner id names its
replica so startup recovery takes only that replica's claims, and the
lifecycle verbs run inside a fence of their claim (`core::operation_fence`).
Creates fence their worker send through `save_dispatch`.

### `targeted-dispatch`: handing a lease to one worker and taking it back

A broker replica admits a lease in its attempt journal, sends the dispatch to
the worker it picked, and commits the grant with a compare-and-swap. A
timeout leaves the lease Pending for any replica to redrive the same attempt,
and a refusal, a release or the deadline cancels it: Cancelling, a cleanup
request, Released once the worker confirms (`trogon-sandbox-broker`,
`core::dispatch_transaction`). The worker keeps one ledger row per attempt and
never deletes it (`trogon-sandbox-protocol`, `AttemptLedger`), and its
authority guard purges a lease the broker no longer confirms
(`AuthorityGuard`). `TargetedDispatch.tla` models one lease on one worker
with two broker replicas, a worker restart, request timeouts at any moment
and stale puts to the active-lease index. It checks
`NoLivePurge` (the guard never purges a lease the broker still owns),
`ReleasedMeansGone` (a Released lease has no sandbox), `RunningIsServed` (a
running lease's row stays Ready) and `EventuallyGone` (every lease ends
Released with nothing left on the backend).

| Design | Result | Config |
| --- | --- | --- |
| The epoch comes from a second registry query | Purges a live lease. The dispatch carries an epoch only if that query still lists the chosen worker, which it does not once a newer heartbeat shows the worker full; the record always stores epoch 1, so the guard never confirms the lease. With the guard enforcing, it purges the sandbox; under the default `warn`, it reports a live lease as unconfirmed. | `Code_EpochRace_LivePurge` |
| Cleanup finds the sandbox by a receipt recorded once the backend has named it (Daytona, Vercel, E2B) | A failed launch leaves a Starting row with no receipt. Its cleanup is refused on every retry, so the lease stays Cancelling and its quota is never refunded. When the launch's best-effort delete of a sandbox it could not start also fails, that sandbox is never removed: the guard reports only rows with a receipt. | `Code_ReceiptAfter_Stuck` |
| By a receipt for an id the worker chose, recorded before the backend call (ACA) | The same loop, for an allocation that fails before it records the receipt. | `Code_ReceiptFirst_Stuck` |
| Receipt first, and a started attempt with no receipt is confirmed with no teardown | Holds for every property, liveness included: with the receipt recorded before the backend call, no receipt means nothing was created. | `ReceiptFirstAck` |
| A restart reopens Ready rows for cleanup (`AttemptLedger::open`) | A running lease loses its Ready row on a worker restart: the worker stops serving it, while the broker keeps it Running until its deadline. Workers that adopt coherent rows (`open_for_adoption`) keep it. | `Open_RestartUnserved` |
| The worker loses its ledger file | A cleanup for the lost row is recorded with no teardown, so the lease is Released with its sandbox still running, and the guard has no row to report. | `LostLedger_Orphan` |
| The epoch always sent, cleanup by lease id, adopting restarts | Holds for every property, liveness included. | `Fixed` |

The races the protocol is built for hold in every design: a redrive racing a
cancel, a grant arriving after a cancel, a dispatch sent after its journal
write lost to a cancel, and stale index puts. The worker's row does the work:
it is never deleted, a cleanup that arrives first records the attempt
Cleaned so a later dispatch is refused, and an allocation a cleanup overtook
is torn down once it releases the lease's gate.

### E2B pause admission after worker replacement

The E2B worker records a native pause or resume on the exact targeted assignment
before sending it. The issuing worker clears its JetStream revision after a
definitive reply. A replacement that finds the marker retains the lease for exact
cleanup. A point-in-time provider inspection cannot prove that an earlier HTTP
request will never arrive.

`e2b-pause-transition/LateAdmission.cfg` allows the replacement to ignore the
marker and reproduces an older pause undoing its acknowledged resume.
`DurableFence.cfg` checks that a resumed sandbox stays running and a released
sandbox stays absent. Its progress property assumes exact cleanup is eventually
requested and succeeds for a held lease. The model assumes native sandbox IDs
are never reused.
