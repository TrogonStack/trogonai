/// A swipe path is outside the accepted gesture bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceSwipePathError {
    #[error("a swipe must contain at least two points")]
    TooShort,
    #[error("a swipe must contain at most {max} points")]
    TooLong { max: usize },
}
