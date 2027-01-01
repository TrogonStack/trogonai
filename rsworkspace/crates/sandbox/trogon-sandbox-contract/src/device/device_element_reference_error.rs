/// A device element reference is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceElementReferenceError {
    #[error("element reference must be 1 to {max} bytes")]
    InvalidLength { max: usize },
    #[error("element reference must contain only ASCII letters, digits, '-' or '_'")]
    InvalidCharacters,
}
