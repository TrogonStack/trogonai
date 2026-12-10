use std::time::Duration;

/// Subject subtree holding all gateway binding and ingress streams.
pub const GATEWAY_INGRESS_SUBJECT_SCOPE: &str = "trogonai.board.v1.events.tenant.gateway_ingress";
/// Prefix of a provider-location binding stream id.
pub const GATEWAY_BINDING_STREAM_PREFIX: &str = "binding-";
/// Prefix of an integration poison-record stream id.
pub const GATEWAY_POISON_STREAM_PREFIX: &str = "poison-";
/// How long a poison record stays listed before it is pruned.
pub const DEFAULT_GATEWAY_POISON_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Largest delivery body a poison event keeps inline. A larger body is read
/// back from the gateway stream on replay.
pub const MAX_RETAINED_POISON_PAYLOAD_BYTES: usize = 256 * 1024;
/// Most expired records one decision prunes. Every decision is one atomic
/// append, and the store caps how many events one append may carry, so a
/// large backlog is pruned over several sweeps. The cap leaves room for the
/// event the command itself writes.
pub const MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION: usize = 500;
