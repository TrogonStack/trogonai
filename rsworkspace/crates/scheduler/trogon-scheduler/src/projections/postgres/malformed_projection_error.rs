/// A projection that cannot be turned into a row, or a row that cannot be turned back.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct MalformedProjectionError(pub(super) String);
