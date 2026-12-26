use tokio_util::sync::CancellationToken;
use trogon_sandbox_wasmkernel_protocol::RequestId;

/// A detached command that has not ended.
#[derive(Debug, Clone)]
pub(crate) struct RunningCommand {
    pub(crate) request: RequestId,
    /// Its process in the guest, and its process group.
    pub(crate) pid: u32,
    /// Cancelled once its result can be polled.
    pub(crate) ended: CancellationToken,
}
