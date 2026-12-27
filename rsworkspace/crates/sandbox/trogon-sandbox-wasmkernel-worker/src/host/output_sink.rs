use trogon_sandbox_contract::OutputStream;

/// Takes a command's output on the task that reads the host for the whole lease, so it must never wait and must bound
/// what it keeps.
pub(crate) trait OutputSink: Send + 'static {
    fn push(&mut self, stream: OutputStream, data: &[u8]);
}
