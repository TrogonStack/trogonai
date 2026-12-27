/// The duration is not a [`TimeLimit`](crate::TimeLimit).
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum TimeLimitError {
    #[error("a time limit is at least one millisecond")]
    Zero,
    #[error("the time limit does not fit in 64 bits of milliseconds")]
    TooLong,
}
