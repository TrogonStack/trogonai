/// A device URL is invalid or outside the accepted wire bounds.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum DeviceUrlError {
    #[error("device URL must be 1 to {max} bytes")]
    InvalidLength { max: usize },
    #[error("device URL is invalid")]
    InvalidUrl,
}
