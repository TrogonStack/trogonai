/// The text is not a [`GuestPath`](crate::GuestPath).
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum GuestPathError {
    #[error("the path is empty")]
    Empty,
    #[error("the path holds a NUL byte")]
    Nul,
}
