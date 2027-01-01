/// A gesture duration is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceDurationError {
    #[error("device duration must be between {min} and {max} milliseconds")]
    OutOfRange { min: u32, max: u32 },
}
