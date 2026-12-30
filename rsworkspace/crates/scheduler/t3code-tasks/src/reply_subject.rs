use async_nats::Subject;

use crate::constants::RESERVED_REPLY_PREFIXES;

/// The reply subject of a request, unless replying there would write into a
/// stream or bucket. The service publishes with its own permissions, so a caller
/// could otherwise have it store a reply as a task event or a read model row.
/// Checked before a request runs, because a refusal could not be sent either.
pub(crate) fn safe_reply(reply: Option<Subject>) -> Option<Subject> {
    let reply = reply?;
    if RESERVED_REPLY_PREFIXES.iter().any(|prefix| reply.starts_with(prefix)) {
        tracing::warn!(%reply, "ignoring a request whose reply subject is reserved");
        return None;
    }
    Some(reply)
}
