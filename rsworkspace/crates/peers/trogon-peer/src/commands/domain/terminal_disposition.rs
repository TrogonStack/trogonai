#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalDisposition {
    Expired,
    Unavailable,
    Cancelled,
}
