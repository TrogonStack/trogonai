/// A device model is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceModelError {
    #[error("device model must be 1 to {max} bytes")]
    InvalidLength { max: usize },
}
