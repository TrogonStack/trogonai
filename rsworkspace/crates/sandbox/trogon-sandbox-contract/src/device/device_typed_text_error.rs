/// Typed text is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceTypedTextError {
    #[error("typed text exceeds {max} bytes")]
    TooLarge { max: usize },
}
