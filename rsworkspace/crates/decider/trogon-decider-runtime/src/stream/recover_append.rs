use std::collections::HashSet;

use super::{
    AppendStreamRequest, AppendStreamResponse, ReadFrom, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead, StreamWritePrecondition,
};
use crate::EventId;

/// Why recovery could not confirm the original append.
#[derive(Debug, thiserror::Error)]
pub enum AppendRecoveryError<R, A> {
    /// Recovery needs a nonempty batch of distinct event IDs and an exact guard.
    #[error("cannot recover an empty, unguarded or ambiguous batch")]
    InvalidRequest,
    /// A different write occupied the original position.
    #[error("the original write guard has been superseded")]
    Superseded,
    /// History contradicts the retained stream or the original batch.
    #[error("cannot establish the original batch in retained history")]
    InconsistentHistory,
    /// A full read failed. The outcome remains unknown.
    #[error("cannot read the retained stream")]
    Read(#[source] R),
    /// The guarded resend failed and its commit could not be confirmed.
    #[error("the append outcome remains unknown")]
    Unconfirmed(#[source] A),
}

/// Recover an uncertain conditional append on a fully retained stream.
///
/// Supply the exact original request, including its event IDs, envelopes and
/// guard. Persist it before sending if recovery must survive a process restart.
/// The store must implement atomic conditional append, immutable history and
/// complete reads, with unique event IDs and positions that are never reused.
///
/// Returns the original batch's last position even if later events exist.
/// When the guard is still current, resends the unchanged batch at most once.
/// A delayed original can race that resend, so a failed resend needs another
/// read before its outcome is known. Never re-decides the command.
pub async fn recover_append<S, Id>(
    store: &S,
    original: &AppendStreamRequest<'_, Id>,
) -> Result<AppendStreamResponse, AppendRecoveryError<<S as StreamRead<Id>>::Error, <S as StreamAppend<Id>>::Error>>
where
    Id: std::fmt::Display + Sync + ?Sized,
    S: StreamRead<Id> + StreamAppend<Id>,
{
    let ids: HashSet<_> = original.events.iter().map(|event| event.id).collect();
    if ids.is_empty() || ids.len() != original.events.len() {
        return Err(AppendRecoveryError::InvalidRequest);
    }
    let guard = match original.stream_write_precondition {
        StreamWritePrecondition::At(position) => Some(position),
        StreamWritePrecondition::NoStream => None,
        StreamWritePrecondition::Any | StreamWritePrecondition::StreamExists => {
            return Err(AppendRecoveryError::InvalidRequest);
        }
    };
    let read = || {
        store.read_stream(ReadStreamRequest {
            stream_id: original.stream_id,
            from: ReadFrom::Beginning,
        })
    };
    let check = |history: ReadStreamResponse| inspect(original, &ids, guard, history);
    if let Some(committed) = check(read().await.map_err(AppendRecoveryError::Read)?)? {
        return Ok(committed);
    }
    let resend = AppendStreamRequest {
        stream_id: original.stream_id,
        stream_write_precondition: original.stream_write_precondition,
        events: original.events.clone(),
    };
    match store.append_stream(resend).await {
        Ok(committed) => Ok(committed),
        Err(source) => {
            check(read().await.map_err(AppendRecoveryError::Read)?)?.ok_or(AppendRecoveryError::Unconfirmed(source))
        }
    }
}

fn inspect<Id: std::fmt::Display + ?Sized, R, A>(
    original: &AppendStreamRequest<'_, Id>,
    ids: &HashSet<EventId>,
    guard: Option<super::StreamPosition>,
    history: ReadStreamResponse,
) -> Result<Option<AppendStreamResponse>, AppendRecoveryError<R, A>> {
    let stream_id = original.stream_id.to_string();
    let events = &history.events;
    if history.current_position != events.last().map(|event| event.stream_position)
        || events.iter().any(|event| event.stream_id != stream_id)
        || !events
            .windows(2)
            .all(|pair| pair[0].stream_position < pair[1].stream_position)
    {
        return Err(AppendRecoveryError::InconsistentHistory);
    }
    let suffix = match guard {
        None => events.as_slice(),
        Some(position) => {
            let index = events
                .binary_search_by_key(&position, |e| e.stream_position)
                .map_err(|_| AppendRecoveryError::InconsistentHistory)?;
            &events[index + 1..]
        }
    };
    let matches = events.iter().filter(|event| ids.contains(&event.event.id)).count();
    if matches == 0 {
        return if suffix.is_empty() {
            Ok(None)
        } else {
            Err(AppendRecoveryError::Superseded)
        };
    }
    if matches != original.events.len()
        || !suffix
            .iter()
            .take(matches)
            .map(|event| &event.event)
            .eq(&original.events)
    {
        return Err(AppendRecoveryError::InconsistentHistory);
    }
    Ok(Some(AppendStreamResponse {
        stream_position: suffix[matches - 1].stream_position,
    }))
}
