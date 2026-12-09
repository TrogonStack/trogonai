use tokio::sync::oneshot;
use trogon_sandbox_contract::RequestDecideResponse;

/// One reserved hold: where its verdict goes and the body bytes it keeps.
#[derive(Debug)]
pub(super) struct Waiting {
    pub(super) verdict: oneshot::Sender<RequestDecideResponse>,
    pub(super) bytes: usize,
}
