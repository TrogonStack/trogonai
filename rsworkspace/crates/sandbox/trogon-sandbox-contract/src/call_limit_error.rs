/// A request rule's call limit that [`CallLimit`](crate::CallLimit) refuses.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum CallLimitError {
    #[error("a call limit allows at least one request")]
    NoCalls,
    #[error("a call limit's window lasts from 1 to {max} seconds")]
    Window { max: u32 },
}
