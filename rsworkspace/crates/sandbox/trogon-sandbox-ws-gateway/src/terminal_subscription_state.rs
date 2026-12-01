use tokio::sync::oneshot;

pub(crate) enum TerminalSubscriptionState {
    Waiting(oneshot::Receiver<()>),
    ExitForwarded,
    ForwarderStopped,
}
