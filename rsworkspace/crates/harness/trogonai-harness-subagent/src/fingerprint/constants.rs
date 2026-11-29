/// What everything hashed as a request is prefixed with.
pub(super) const REQUEST_DOMAIN: &[u8] = b"trogonai.subagent.operation-request.v1\0";

/// What everything hashed as an effect is prefixed with.
pub(super) const EFFECT_DOMAIN: &[u8] = b"trogonai.subagent.operation-effect.v1\0";
