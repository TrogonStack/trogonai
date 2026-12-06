use board_runtime::{
    connector_admission::ConnectorAdmission,
    pull_watchers::{InboxLease, PullWatcherError},
};

use super::*;

fn header<'a>(headers: &'a HeaderMap, name: &str, max: usize) -> Result<Option<&'a str>, ReadError> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else { return Ok(None) };
    if values.next().is_some() {
        return Err(INVALID);
    }
    let value = value.to_str().map_err(|_| INVALID)?;
    if value.is_empty() || value.len() > max || !value.bytes().all(|byte| byte.is_ascii_graphic() && byte != b',') {
        return Err(INVALID);
    }
    Ok(Some(value))
}

pub(super) fn parse(headers: &HeaderMap) -> Result<Option<InboxLease<'_>>, ReadError> {
    match (
        header(headers, "x-board-inbox-id", 128)?,
        header(headers, "x-board-inbox-lease", 64)?,
    ) {
        (None, None) => Ok(None),
        (Some(id), Some(lease)) => Ok(Some(InboxLease { id, lease })),
        _ => Err(INVALID),
    }
}

pub(super) async fn authorize(
    reads: &Reads,
    caller: &Caller,
    proof: &InboxLease<'_>,
    key: &str,
    source: &Source,
) -> Result<ConnectorAdmission, ReadError> {
    verify(reads, caller, proof, key, source).await?;
    reads
        .gateway
        .store
        .admit_connector_source(&reads.board, caller, key, &source.channel, &source.thread)
        .await
        .map_err(writes::write_error)
}

pub(super) async fn verify(
    reads: &Reads,
    caller: &Caller,
    proof: &InboxLease<'_>,
    key: &str,
    source: &Source,
) -> Result<(), ReadError> {
    let store = &reads.gateway.store;
    let queue = store.pull_watchers().await.map_err(|_| ReadError::UNAVAILABLE)?;
    let event = queue
        .verify_inbox_lease(
            &reads.board,
            &caller.access.principal,
            key,
            InboxLease {
                id: proof.id,
                lease: proof.lease,
            },
            super::super::watchers::milliseconds()?,
        )
        .await
        .map_err(|error| {
            if matches!(
                error.downcast_ref::<PullWatcherError>(),
                Some(PullWatcherError::NoRegistration | PullWatcherError::NoMatch | PullWatcherError::StaleLease)
            ) {
                return FORBIDDEN;
            }
            writes::write_error(error)
        })?;
    if source.key != key || event.key != key || event.channel != source.channel || event.thread != source.thread {
        return Err(FORBIDDEN);
    }
    Ok(())
}
