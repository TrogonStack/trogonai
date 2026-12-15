//! Request-local server-sent event framing.

use thiserror::Error;
use trogonai_harness_host::cancel::CancelToken;

/// Why framing stopped before the next event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SseError {
    /// The source reported a read failure, or sent a line that is not UTF-8.
    #[error("SSE read failed")]
    ReadFailed,
    /// Cancellation was observed before the next event finished.
    #[error("SSE read cancelled")]
    Cancelled,
    /// One assembled event exceeded the byte budget.
    #[error("SSE event too large")]
    EventTooLarge,
    /// Ignored wire plus payload exceeded the stream budget.
    #[error("SSE stream too large")]
    StreamTooLarge,
}

enum LineKind {
    Boundary,
    Data(Vec<u8>),
    Ignored,
}

/// Pulls one complete SSE event at a time from a byte source.
#[derive(Debug, Default)]
pub struct SseReader {
    max_event_bytes: usize,
    max_total_bytes: Option<usize>,
    line: Vec<u8>,
    data: Vec<u8>,
    total_bytes: usize,
    first_line: bool,
    skip_lf: bool,
}

impl SseReader {
    /// Opens a reader with the given per-event limit and optional stream limit.
    #[must_use]
    pub const fn new(max_event_bytes: usize, max_total_bytes: Option<usize>) -> Self {
        Self {
            max_event_bytes,
            max_total_bytes,
            line: Vec::new(),
            data: Vec::new(),
            total_bytes: 0,
            first_line: true,
            skip_lf: false,
        }
    }

    /// How many wire bytes have been consumed so far.
    #[must_use]
    pub const fn total_wire_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Replaces the stream byte budget checked while the next event is read.
    pub fn set_max_total_bytes(&mut self, max_total_bytes: usize) {
        self.max_total_bytes = Some(max_total_bytes);
    }

    /// Reads through one blank-line delimiter without waiting for the next
    /// event. Cancellation is checked before reads; blocked I/O remains
    /// source-owned.
    pub fn next<S: SseSource>(&mut self, source: &mut S, cancel: &CancelToken) -> Result<Option<&str>, SseError> {
        self.data.clear();
        let mut saw_data = false;
        while self.read_line(source, cancel)? {
            let kind = {
                let raw = std::str::from_utf8(&self.line).map_err(|_| SseError::ReadFailed)?;
                let line = if self.first_line {
                    raw.strip_prefix('\u{feff}').unwrap_or(raw)
                } else {
                    raw
                };
                self.first_line = false;
                classify(line)
            };
            match kind {
                LineKind::Ignored => {}
                LineKind::Boundary => {
                    if saw_data {
                        return std::str::from_utf8(&self.data)
                            .map(Some)
                            .map_err(|_| SseError::ReadFailed);
                    }
                }
                LineKind::Data(value) => {
                    if saw_data {
                        if self.data.len() == self.max_event_bytes {
                            return Err(SseError::EventTooLarge);
                        }
                        self.data.push(b'\n');
                    }
                    if value.len() > self.max_event_bytes - self.data.len() {
                        return Err(SseError::EventTooLarge);
                    }
                    if !saw_data && !self.line.is_empty() {
                        self.line = value;
                        std::mem::swap(&mut self.line, &mut self.data);
                    } else {
                        self.data.extend_from_slice(&value);
                    }
                    saw_data = true;
                }
            }
        }
        Ok(None)
    }

    fn read_line<S: SseSource>(&mut self, source: &mut S, cancel: &CancelToken) -> Result<bool, SseError> {
        self.line.clear();
        loop {
            if cancel.is_cancelled() {
                return Err(SseError::Cancelled);
            }
            let chunk = match source.peek(1) {
                Ok(bytes) => bytes.to_vec(),
                Err(SseReadError::EndOfStream) => {
                    self.line.clear();
                    return Ok(false);
                }
                Err(SseReadError::Failed) => return Err(SseError::ReadFailed),
            };
            if cancel.is_cancelled() {
                return Err(SseError::Cancelled);
            }
            if self.skip_lf {
                self.skip_lf = false;
                if chunk.first() == Some(&b'\n') {
                    self.consume(source, 1)?;
                    continue;
                }
            }
            let end = line_end(&chunk);
            if end > self.max_event_bytes - self.line.len() {
                return Err(SseError::EventTooLarge);
            }
            if end < chunk.len() {
                self.skip_lf = chunk[end] == b'\r';
                self.consume(source, end + 1)?;
                self.line.extend_from_slice(&chunk[..end]);
                return Ok(true);
            }
            self.consume(source, end)?;
            self.line.extend_from_slice(&chunk);
        }
    }

    fn consume<S: SseSource>(&mut self, source: &mut S, count: usize) -> Result<(), SseError> {
        if let Some(limit) = self.max_total_bytes {
            if count > limit - self.total_bytes {
                return Err(SseError::StreamTooLarge);
            }
            self.total_bytes += count;
        }
        source.consume(count);
        Ok(())
    }
}

#[expect(dead_code, reason = "Retained for the owning runtime integration.")]
fn map_read_error(error: SseReadError) -> SseError {
    match error {
        SseReadError::EndOfStream => SseError::ReadFailed,
        SseReadError::Failed => SseError::ReadFailed,
    }
}

fn classify(line: &str) -> LineKind {
    if line.is_empty() {
        return LineKind::Boundary;
    }
    let colon = line.find(':').unwrap_or(line.len());
    if &line[..colon] != "data" {
        return LineKind::Ignored;
    }
    let mut value = if colon < line.len() { &line[colon + 1..] } else { "" };
    if value.starts_with(' ') {
        value = &value[1..];
    }
    LineKind::Data(value.as_bytes().to_vec())
}

fn line_end(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&byte| byte == b'\r' || byte == b'\n')
        .unwrap_or(bytes.len())
}

/// Why a byte source stopped yielding data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseReadError {
    /// No more bytes are available.
    EndOfStream,
    /// The source reported a failure.
    Failed,
}

/// Bytes for [`SseReader`] to frame.
pub trait SseSource {
    /// Returns the next bytes without consuming them.
    fn peek(&mut self, minimum: usize) -> Result<&[u8], SseReadError>;

    /// Drops the first `count` bytes from the source.
    fn consume(&mut self, count: usize);
}

/// A fixed payload read in bounded chunks, for tests.
#[derive(Debug)]
pub struct FixedSource<'a> {
    payload: &'a [u8],
    chunk: usize,
}

impl<'a> FixedSource<'a> {
    /// Reads `payload` in pieces of at most `chunk` bytes.
    #[must_use]
    pub const fn chunked(payload: &'a [u8], chunk: usize) -> Self {
        Self { payload, chunk }
    }
}

impl SseSource for &[u8] {
    fn peek(&mut self, _minimum: usize) -> Result<&[u8], SseReadError> {
        if self.is_empty() {
            Err(SseReadError::EndOfStream)
        } else {
            Ok(self)
        }
    }

    fn consume(&mut self, count: usize) {
        *self = &self[count.min(self.len())..];
    }
}

impl SseSource for FixedSource<'_> {
    fn peek(&mut self, _minimum: usize) -> Result<&[u8], SseReadError> {
        if self.payload.is_empty() {
            return Err(SseReadError::EndOfStream);
        }
        let end = self.chunk.min(self.payload.len());
        Ok(&self.payload[..end])
    }

    fn consume(&mut self, count: usize) {
        self.payload = &self.payload[count.min(self.payload.len())..];
    }
}

#[cfg(test)]
#[derive(Debug)]
struct FailingAfterEof<'a> {
    payload: &'a [u8],
}

#[cfg(test)]
impl SseSource for FailingAfterEof<'_> {
    fn peek(&mut self, _minimum: usize) -> Result<&[u8], SseReadError> {
        if self.payload.is_empty() {
            Err(SseReadError::Failed)
        } else {
            Ok(self.payload)
        }
    }

    fn consume(&mut self, count: usize) {
        self.payload = &self.payload[count.min(self.payload.len())..];
    }
}

#[cfg(test)]
mod tests;
