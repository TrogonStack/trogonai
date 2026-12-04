/// The system clock reads before the Unix epoch, so no expiry can be computed or checked.
#[derive(Debug, thiserror::Error)]
#[error("the system clock reads before the Unix epoch")]
pub struct ClockError(#[source] std::time::SystemTimeError);

impl ClockError {
    pub(crate) fn new(source: std::time::SystemTimeError) -> Self {
        Self(source)
    }
}
