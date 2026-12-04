/// Why a publish registry setting is not usable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PublishTargetError {
    /// The setting has no repository prefix after the registry host.
    #[error(
        "{0:?} has no repository prefix: expected host[:port]/prefix, because the registry needs two path segments"
    )]
    NoPrefix(String),
    /// The registry host or the prefix is empty.
    #[error("{0:?} has an empty registry host or prefix")]
    Empty(String),
}
