/// An InstaBox API key was refused.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum InstaboxApiKeyError {
    #[error("an InstaBox API key is required")]
    Empty,
    #[error("the InstaBox API key cannot be sent in an HTTP header")]
    NotAHeader,
}
