use trogon_sandbox_contract::OutputStream;

use crate::constants::MAX_SCRIPT_ERROR_BYTES;
use crate::host::OutputSink;

/// What a script of the worker's own printed. The guest belongs to the lease, so none of it can be trusted.
#[derive(Debug, Default)]
pub(crate) struct ScriptOutput {
    max_stdout_bytes: usize,
    pub(crate) exit_code: i32,
    pub(crate) stdout: Vec<u8>,
    /// Stdout went past its limit and the rest was dropped.
    pub(crate) stdout_cut: bool,
    stderr: Vec<u8>,
}

impl ScriptOutput {
    pub(crate) fn new(max_stdout_bytes: usize) -> Self {
        Self {
            max_stdout_bytes,
            ..Self::default()
        }
    }

    pub(crate) fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim_end().to_owned()
    }
}

impl OutputSink for ScriptOutput {
    fn push(&mut self, stream: OutputStream, data: &[u8]) {
        let (kept, max) = match stream {
            OutputStream::Stdout => (&mut self.stdout, self.max_stdout_bytes),
            OutputStream::Stderr => (&mut self.stderr, MAX_SCRIPT_ERROR_BYTES),
        };
        let room = max.saturating_sub(kept.len()).min(data.len());
        kept.extend_from_slice(data.get(..room).unwrap_or_default());
        self.stdout_cut |= stream == OutputStream::Stdout && room < data.len();
    }
}
