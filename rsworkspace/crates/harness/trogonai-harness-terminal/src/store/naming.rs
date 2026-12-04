//! The file names a store gives the state it persists, and reading one back.

use trogonai_harness_types::SessionId;

use crate::cursor::RawCursor;

use super::JournalFile;

fn make_name(prefix: &str, session_id: &SessionId, suffix: &str) -> String {
    format!("{prefix}-{session_id}{suffix}")
}

/// The name a session's [`super::Record`] is filed under.
pub fn record_name(session_id: &SessionId) -> String {
    make_name("record", session_id, ".json")
}

/// The name a session's [`super::AuthorityWire`] is filed under.
pub(crate) fn authority_name(session_id: &SessionId) -> String {
    make_name("authority", session_id, ".json")
}

/// The name a session's holder proof is filed under.
pub(crate) fn proof_name(session_id: &SessionId) -> String {
    make_name("proof", session_id, ".bin")
}

/// The name one generation of a session's saved screen is filed under.
pub(crate) fn checkpoint_name(session_id: &SessionId, generation: u64) -> String {
    format!("checkpoint-{session_id}-{generation}.bin")
}

/// The name a session's monitor set is filed under.
pub(crate) fn monitors_name(session_id: &SessionId) -> String {
    make_name("monitors", session_id, ".json")
}

/// The name a session's in-flight monitor transaction is filed under.
pub(crate) fn monitor_transaction_name(session_id: &SessionId) -> String {
    make_name("monitor-transaction", session_id, ".json")
}

/// The name a session's in-flight close transaction is filed under.
pub(crate) fn close_transaction_name(session_id: &SessionId) -> String {
    make_name("close-transaction", session_id, ".json")
}

/// The name one segment of a session's raw output journal is filed under.
pub(crate) fn journal_name(session_id: &SessionId, segment: u64) -> String {
    format!("journal-{session_id}-{segment}.bin")
}

/// The name one durable event is filed under.
pub(crate) fn event_name(session_id: &SessionId, event_id: u64) -> String {
    format!("event-{session_id}-{event_id}.json")
}

/// The journal file covering `cursor`, if the session's journal files reach
/// that far.
///
/// `cursor` sitting exactly on a boundary between two files resolves to the
/// later one, since that is where its next byte actually is; every other
/// cursor resolves to whichever file's range contains it.
pub(crate) fn find_journal_file(files: &[JournalFile], cursor: RawCursor) -> Option<usize> {
    for (index, file) in files.iter().enumerate() {
        if cursor.segment() != file.range.start().segment() {
            continue;
        }
        if cursor.offset() < file.range.start().offset() {
            return None;
        }
        if cursor.offset() < file.range.end().offset() {
            return Some(index);
        }
        if cursor.offset() == file.range.end().offset()
            && index + 1 < files.len()
            && files[index + 1].range.start() == cursor
        {
            return Some(index + 1);
        }
    }
    None
}

/// The session id a [`super::Record`]'s name resolves to, if `name` is one and
/// the id inside it is well-formed.
pub(crate) fn terminal_id_from_record_name(name: &str) -> Option<SessionId> {
    let id = name.strip_prefix("record-")?.strip_suffix(".json")?;
    SessionId::new(id).ok()
}

/// The session id one of a session's artifacts is named for, whichever of the
/// shapes [`record_name`], [`authority_name`], [`monitors_name`],
/// [`monitor_transaction_name`], [`close_transaction_name`], [`proof_name`],
/// [`checkpoint_name`], [`journal_name`] or [`event_name`] built `name`.
pub(crate) fn terminal_id_from_artifact_name(name: &str) -> Option<SessionId> {
    const FIXED: [(&str, &str); 6] = [
        ("record-", ".json"),
        ("authority-", ".json"),
        ("monitors-", ".json"),
        ("monitor-transaction-", ".json"),
        ("close-transaction-", ".json"),
        ("proof-", ".bin"),
    ];
    for (prefix, suffix) in FIXED {
        if let Some(id) = name.strip_prefix(prefix).and_then(|rest| rest.strip_suffix(suffix))
            && let Ok(id) = SessionId::new(id)
        {
            return Some(id);
        }
    }

    const INDEXED: [(&str, &str); 3] = [("checkpoint-", ".bin"), ("journal-", ".bin"), ("event-", ".json")];
    for (prefix, suffix) in INDEXED {
        let Some(body) = name.strip_prefix(prefix).and_then(|rest| rest.strip_suffix(suffix)) else {
            continue;
        };
        let Some(separator) = body.rfind('-') else {
            continue;
        };
        if separator == 0 || separator + 1 == body.len() {
            continue;
        }
        if body[separator + 1..].parse::<u64>().is_err() {
            continue;
        }
        if let Ok(id) = SessionId::new(&body[..separator]) {
            return Some(id);
        }
    }
    None
}

/// Whether `name` is the raw output or the saved screen of some session,
/// rather than its record, authority, monitors or an event.
pub(crate) fn is_payload_artifact_name(name: &str) -> bool {
    name.ends_with(".bin") && (name.starts_with("journal-") || name.starts_with("checkpoint-"))
}

/// The segment, generation or event id a name built by [`journal_name`],
/// [`checkpoint_name`] or `event_name` carries, if `name` is `kind` built for
/// `session_id` in that shape.
pub(crate) fn indexed_artifact_id(name: &str, kind: &str, session_id: &SessionId, suffix: &str) -> Option<u64> {
    let rest = name
        .strip_prefix(kind)?
        .strip_prefix('-')?
        .strip_prefix(session_id.as_str())?
        .strip_prefix('-')?;
    let digits = rest.strip_suffix(suffix)?;
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests;
