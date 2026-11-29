---
number: "0100"
slug: acp-commands-is-a-work-queue
status: draft
date: 2026-11-28
---

# ADR#0100: The ACP COMMANDS Stream Is a Work Queue, and Every Agent Durable Delivers What It Holds

## Context

Agent hosts pull ACP commands from one durable consumer on the COMMANDS
stream (`acp-nats-agent`, `serve_js`). COMMANDS was a `Limits` stream kept for
`max_age`, like every other ACP stream, so it kept every command whether or not
a host had run it. Only the durable's ack state said which commands were
settled.

A durable can disappear under running hosts, and its ack state goes with it.
The recreating host then had to pick a start position from what it knew: after
the highest sequence it saw, then (#1493) at the oldest command it was still
running. A host that started while the durable was gone created it at new
commands. A TLA+ model of these designs (`tlaworkspace/acp-commands`) finds
that every start position computed from one host's state skips or repeats
commands: a backlog older than the host's subscription, a command a crashed
host held, and a settled command replayed after a redelivery of an older one.
Recording the ack floor in a shared bucket fixes that, at the cost of a bucket,
a recording loop and two pruning rules.

COMMANDS is consumed once, by one durable. [ADR#0055](0055-nats-subject-design-jsonrpc-bindings.md) gives consume-once streams
`WorkQueue` or `Interest` retention.

## Decision

COMMANDS uses `WorkQueue` retention. An ack deletes a command, so the stream
holds exactly the commands no host has settled, and the agent durable delivers
all of them (`DeliverPolicy::All`, the only policy `WorkQueue` accepts).

- A host creates the durable with the same config at startup and after a loss.
  Nothing about where to start depends on what a host has seen: a backlog, a
  command a crashed host held and commands published while the durable was gone
  are all still in the stream.
- An ack can be lost: sent to a durable that is gone, or to a recreated one
  before it delivered that command again. A successful double ack proves
  nothing here, because while no durable exists NATS 2.14 answers it and keeps
  the command. So a host keeps tracking a command it settled until the stream
  shows it deleted (below its first sequence, or among its deleted sequences),
  checked periodically and after every recreate. A delivery of a command it
  still tracks as settled is acked again without running it.
- Provisioning refuses a stream whose retention differs from the declared one,
  since NATS cannot change retention in place and recreating it would drop what
  it holds. An operator deletes the stream and provisions again.

## Consequences

- TLC checks that this design neither strands a command nor runs one twice on a
  host, on one and two hosts with crashes, restarts and restarts that create the
  durable, within the model's bounds (three commands, one loss, one crash). It
  also shows that trusting the double ack runs a command twice
  (`WorkQueue_OneHost_TrustDoubleAck`).
- COMMANDS no longer keeps settled commands, so they cannot be read back from
  it. Nothing reads them today.
- A command published before any agent host ever ran is work, not history: the
  first host runs it.
- A command another host is running can run again after a recreate, as it would
  after that host's `ack_wait`.
- Upgrading an existing installation means deleting its COMMANDS stream once,
  losing the commands it holds. After the first release, a retention change
  needs a migration instead:
  a mirror starting after the durable's ack floor, promoted once the old stream
  gives up its subjects (NATS 2.12+), which works on 2.14.

## References

- [ADR#0055](0055-nats-subject-design-jsonrpc-bindings.md): retention per stream class.
- `tlaworkspace/acp-commands`: the designs compared and what TLC finds.
- `rsworkspace/crates/acp/acp-nats-agent/src/connection.rs`: `serve_js`,
  `Deliveries`.
- [NATS retention policies](https://docs.nats.io/learn/jetstream/retention-policies),
  [mirrors and sources](https://docs.nats.io/learn/jetstream/mirrors-and-sources).
