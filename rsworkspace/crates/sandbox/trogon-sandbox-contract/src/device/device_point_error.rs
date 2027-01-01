/// A device point is outside the accepted screen coordinate bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DevicePointError {
    #[error("device point coordinates must be between 0 and {max}")]
    OutOfRange { max: u32 },
}
