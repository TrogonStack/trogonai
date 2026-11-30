/// An Agent37 API key was refused.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum Agent37ApiKeyError {
    #[error("an Agent37 API key is required")]
    Empty,
    #[error("the Agent37 API key cannot be sent in an HTTP header")]
    NotAHeader,
}
