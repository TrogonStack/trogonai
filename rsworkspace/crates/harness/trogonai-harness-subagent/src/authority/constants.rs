/// How far up a parent chain the runtime will walk before calling the tree malformed.
pub(super) const MAX_ANCESTRY_DEPTH: usize = 1024;

/// How many times a resolution is retried when the tree moved underneath it.
pub(super) const RESOLVE_ATTEMPTS: usize = 3;

/// What everything hashed into a host authority generation is prefixed with.
pub(super) const HOST_AUTHORITY_DOMAIN: &[u8] = b"trogonai.subagent.host-authority.v1\0";

/// What everything hashed into a live authority generation is prefixed with.
pub(super) const LIVE_AUTHORITY_DOMAIN: &[u8] = b"trogonai.subagent.live-authority.v1\0";
