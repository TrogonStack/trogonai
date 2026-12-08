#[derive(Debug, thiserror::Error)]
pub(crate) enum ContentError {
    #[error("destination content collides with the transfer source")]
    Collision,
    #[error("transfer content state changed concurrently")]
    Stale,
    #[error("transfer content has not been prepared")]
    NotPrepared,
    #[error("transfer content append did not settle")]
    Busy,
    #[error("invalid transfer content state")]
    InvalidState,
}
