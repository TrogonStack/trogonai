use std::collections::VecDeque;

use trogon_sandbox_contract::{OutputRetention, OutputStream, OutputTruncation};
use trogon_sandbox_protocol::CappedOutput;

/// The bytes of one stream a command's reply carries.
#[derive(Debug)]
pub(crate) enum KeptOutput {
    /// Both ends, with the middle dropped past the limit.
    Ends(CappedOutput),
    /// The last bytes only. A stream-only command was read while it ran, so what is missing here is no truncation.
    Tail { bytes: VecDeque<u8>, max: usize },
}

impl KeptOutput {
    pub(crate) fn new(stream: OutputStream, retention: OutputRetention, max_bytes: usize) -> Self {
        let max = match (retention, stream) {
            (OutputRetention::Buffer, _) => return Self::Ends(CappedOutput::new(max_bytes)),
            (OutputRetention::StreamOnly, OutputStream::Stdout) => 0,
            (OutputRetention::StreamOnly, OutputStream::Stderr) => OutputRetention::STREAM_ONLY_STDERR_TAIL_BYTES,
        };
        Self::Tail {
            bytes: VecDeque::new(),
            max,
        }
    }

    pub(crate) fn push(&mut self, data: &[u8]) {
        match self {
            Self::Ends(ends) => ends.push(data),
            Self::Tail { bytes, max } => {
                bytes.extend(data);
                let excess = bytes.len().saturating_sub(*max);
                bytes.drain(..excess);
            }
        }
    }

    pub(crate) fn finish(self) -> (Vec<u8>, OutputTruncation) {
        match self {
            Self::Ends(ends) => {
                let truncation = ends.truncation();
                (ends.into_bytes(), truncation)
            }
            Self::Tail { bytes, .. } => (bytes.into(), OutputTruncation::Complete),
        }
    }
}

#[cfg(test)]
mod tests;
