//! The standard streams, as the two seams the framing already asks for.

use std::io::{Read as _, Write as _};

use crate::jsonrpc::{ByteSource, FrameSink, Reader};

/// The process's standard input, read as a stream of frame bytes.
#[derive(Debug)]
pub struct StandardInput(std::io::Stdin);

impl StandardInput {
    /// A source over this process's standard input.
    #[must_use]
    pub fn new() -> Self {
        Self(std::io::stdin())
    }
}

impl Default for StandardInput {
    fn default() -> Self {
        Self::new()
    }
}

impl ByteSource for StandardInput {
    fn read(&mut self, destination: &mut [u8]) -> usize {
        self.0.read(destination).unwrap_or(0)
    }
}

/// The process's standard output, written one whole frame at a time.
#[derive(Debug)]
pub struct StandardOutput(std::io::Stdout);

impl StandardOutput {
    /// A sink over this process's standard output.
    #[must_use]
    pub fn new() -> Self {
        Self(std::io::stdout())
    }
}

impl Default for StandardOutput {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameSink for StandardOutput {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        let mut out = self.0.lock();
        out.write_all(frame.as_bytes())
            .and_then(|()| out.flush())
            .map_err(|err| err.to_string())
    }
}

/// A reader over this process's standard input.
#[must_use]
pub fn standard_reader() -> Reader<StandardInput> {
    Reader::new(StandardInput::new())
}
