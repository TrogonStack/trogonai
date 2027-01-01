/// A device runtime version is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceRuntimeError {
    #[error("device runtime must be 1 to {max} bytes")]
    InvalidLength { max: usize },
}
