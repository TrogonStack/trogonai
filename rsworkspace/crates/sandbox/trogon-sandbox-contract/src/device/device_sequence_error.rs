/// A device operation sequence is outside the JSON-safe range.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceSequenceError {
    #[error("device sequence must be at most {max}")]
    OutOfRange { max: u64 },
}
