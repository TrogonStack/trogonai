#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum HoldIdError {
    #[error("hold id must not be empty")]
    Empty,
    #[error("hold id must be at most {max} bytes")]
    TooLong { max: usize },
    #[error("hold id must contain only ASCII letters, digits, '_' or '-'")]
    InvalidCharacter,
}
