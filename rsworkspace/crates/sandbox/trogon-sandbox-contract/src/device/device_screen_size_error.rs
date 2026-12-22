/// A device screen size is outside the accepted pixel bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceScreenSizeError {
    #[error("device screen dimensions must be between 1 and {max} pixels")]
    OutOfRange { max: u32 },
}
