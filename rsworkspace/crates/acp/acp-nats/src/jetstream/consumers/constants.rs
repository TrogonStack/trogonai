use std::time::Duration;

/// Durable name of the agent side's consumer on the COMMANDS stream.
///
/// The stream is already prefix-scoped (`{PREFIX}_COMMANDS`), so the name does
/// not repeat the prefix. Agent hosts serving one prefix share this consumer:
/// a restart resumes after the last acked command, and more than one host
/// splits commands instead of each receiving all of them (ADR#0055,
/// "Subscriptions and scaling").
pub const COMMANDS_CONSUMER_DURABLE: &str = "AGENT_COMMANDS";

/// How long JetStream waits for the agent side to settle a command before it
/// delivers the command again.
///
/// Long-running prompts send an in-progress ack every 15 s, so a long
/// `ack_wait` costs nothing while the host is reachable. It matters when acks
/// cannot get through: during a network partition the keepalives are lost, and
/// with the 30 s default a partition of a minute redelivered a running prompt
/// twice. Five minutes rides out partitions and NATS failovers well beyond
/// that.
///
/// The price is a slower redelivery when a host stops while holding a
/// command: the command waits up to five minutes before another host runs it.
/// Clients wait up to two hours for a prompt, so that delay stays inside their
/// window. Nothing nacks held commands on shutdown yet, so this applies to a
/// clean stop as well as a crash.
pub const COMMANDS_ACK_WAIT: Duration = Duration::from_secs(5 * 60);

/// How many times an agent host runs a COMMANDS command that never settles.
///
/// A command is delivered again when the host holding it stops (it hands the
/// command back) or crashes (`ack_wait` runs out). One that takes its host
/// down every time, such as a prompt that runs it out of memory, would
/// otherwise go round the hosts forever. The delivery after the last run is
/// answered with an error and removed from the stream without running.
///
/// The agent side enforces it when it dispatches a command
/// (`acp-nats-agent`), not the consumer's `max_deliver`: on a `WorkQueue`
/// stream a command past `max_deliver` stays stored and is never answered.
///
/// A clean stop counts as a run, so a long prompt survives this many rolling
/// restarts less one. The count lives in the durable, so a command can get
/// this many runs again after the durable is lost and recreated.
pub const COMMANDS_MAX_RUNS: u64 = 5;
