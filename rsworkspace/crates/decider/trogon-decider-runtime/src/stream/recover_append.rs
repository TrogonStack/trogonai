use super::{AppendStreamRequest, AppendStreamResponse, StreamAppend, StreamRead};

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

/// Recover an uncertain conditional append from its original request.
pub async fn recover_append<S, Id>(
    _store: &S,
    _original: &AppendStreamRequest<'_, Id>,
) -> Result<AppendStreamResponse, AppendRecoveryError<<S as StreamRead<Id>>::Error, <S as StreamAppend<Id>>::Error>>
where
    Id: std::fmt::Display + Sync + ?Sized,
    S: StreamRead<Id> + StreamAppend<Id>,
{
    Err(AppendRecoveryError::InvalidRequest)
}
