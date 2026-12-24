#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum TerminalCloseState {
    Open,
    Closing,
    BackendClosed,
}
