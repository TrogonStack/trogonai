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
