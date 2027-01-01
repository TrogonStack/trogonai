/// An application source is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceAppSourceError {
    #[error("application source must be 1 to {max} bytes")]
    InvalidLength { max: usize },
}
