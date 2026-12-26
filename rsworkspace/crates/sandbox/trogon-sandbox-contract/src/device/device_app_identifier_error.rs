/// An application identifier is outside the accepted wire grammar.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceAppIdentifierError {
    #[error("application identifier must be 1 to {max} bytes")]
    InvalidLength { max: usize },
    #[error("application identifier must contain only ASCII letters, digits, '.', '-' or '_'")]
    InvalidCharacters,
}
