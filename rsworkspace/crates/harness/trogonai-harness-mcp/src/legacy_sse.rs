//! Server-sent events, as the older MCP transports send them.
//!
//! Fields stay byte slices instead of strings: the bytes come from a server
//! that may send anything, and a stream that is not valid UTF-8 is a stream to
//! reject at the layer that reads it, not bytes to silently replace here.

mod constants;
pub use constants::MAX_RETRY_MS;

/// A stream that could not be parsed within its bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SseError {
    /// The whole response went past the byte budget.
    #[error("the SSE response exceeded its byte budget")]
    ResponseTooLarge,
    /// One event went past the per-event byte budget.
    #[error("an SSE event exceeded its byte budget")]
    SseEventTooLarge,
    /// The stream delivered more events than it was allowed to.
    #[error("the SSE stream delivered too many events")]
    TooManySseEvents,
    /// The stream ended in the middle of an event.
    #[error("the SSE stream ended mid-event")]
    BrokenSseStream,
}

/// One complete event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// The `event:` field, when the server named one.
    pub kind: Option<Vec<u8>>,
    /// The `data:` field, with multiple lines joined by newlines.
    pub data: Vec<u8>,
    /// The `id:` field, when the server sent one.
    pub id: Option<Vec<u8>>,
    /// The `retry:` field, clamped to [`MAX_RETRY_MS`].
    pub retry_ms: Option<u32>,
}

/// Reads an SSE stream one chunk at a time.
#[derive(Clone, Debug)]
pub struct Parser {
    line: Vec<u8>,
    data: Option<Vec<u8>>,
    kind: Option<Vec<u8>>,
    id: Option<Vec<u8>>,
    retry_ms: Option<u32>,
    total_bytes: usize,
    event_count: usize,
    max_total_bytes: usize,
    max_event_bytes: usize,
    max_events: usize,
    pending_cr: bool,
}

impl Parser {
    /// Opens a parser. A bound of zero means that bound is not enforced.
    #[must_use]
    pub const fn init(max_total_bytes: usize, max_event_bytes: usize, max_events: usize) -> Self {
        Self {
            line: Vec::new(),
            data: None,
            kind: None,
            id: None,
            retry_ms: None,
            total_bytes: 0,
            event_count: 0,
            max_total_bytes,
            max_event_bytes,
            max_events,
            pending_cr: false,
        }
    }

    /// Feeds one chunk, appending whatever events it completes.
    ///
    /// The chunk boundary carries no meaning: a `\r\n` split between two calls
    /// is still one delimiter.
    pub fn feed(&mut self, chunk: &[u8], events: &mut Vec<Event>) -> Result<(), SseError> {
        self.total_bytes = self
            .total_bytes
            .checked_add(chunk.len())
            .ok_or(SseError::ResponseTooLarge)?;
        if self.max_total_bytes != 0 && self.total_bytes > self.max_total_bytes {
            return Err(SseError::ResponseTooLarge);
        }

        for &byte in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if byte == b'\r' {
                self.process_line(events)?;
                self.pending_cr = true;
                continue;
            }
            if byte == b'\n' {
                self.process_line(events)?;
                continue;
            }
            if self.line.len() >= self.max_event_bytes {
                return Err(SseError::SseEventTooLarge);
            }
            self.line.push(byte);
        }
        Ok(())
    }

    /// Reports that the stream ended, and whether it ended in one piece.
    pub fn finish(&self) -> Result<(), SseError> {
        if self.line.is_empty() && !self.has_pending_event() {
            return Ok(());
        }
        Err(SseError::BrokenSseStream)
    }

    /// Changes the per-event byte budget mid-stream.
    pub const fn set_max_event_bytes(&mut self, value: usize) {
        self.max_event_bytes = value;
    }

    fn process_line(&mut self, events: &mut Vec<Event>) -> Result<(), SseError> {
        let line = std::mem::take(&mut self.line);
        let outcome = self.consume_line(&line, events);
        self.line = line;
        outcome?;
        self.line.clear();
        Ok(())
    }

    fn consume_line(&mut self, line: &[u8], events: &mut Vec<Event>) -> Result<(), SseError> {
        if line.is_empty() {
            if !self.has_pending_event() {
                return Ok(());
            }
            self.event_count = self.event_count.checked_add(1).ok_or(SseError::TooManySseEvents)?;
            if self.max_events != 0 && self.event_count > self.max_events {
                return Err(SseError::TooManySseEvents);
            }

            events.push(Event {
                kind: self.kind.take(),
                data: self.data.take().unwrap_or_default(),
                id: self.id.take(),
                retry_ms: self.retry_ms.take(),
            });
            return Ok(());
        }
        if line[0] == b':' {
            return Ok(());
        }

        let colon = line.iter().position(|&byte| byte == b':');
        let field = &line[..colon.unwrap_or(line.len())];
        let mut value = colon.map_or(&[][..], |index| &line[index + 1..]);
        if value.first() == Some(&b' ') {
            value = &value[1..];
        }

        match field {
            b"data" => {
                let separator_len = usize::from(self.data.is_some());
                let next_len = self
                    .data
                    .as_ref()
                    .map_or(0, Vec::len)
                    .checked_add(separator_len)
                    .and_then(|length| length.checked_add(value.len()))
                    .ok_or(SseError::SseEventTooLarge)?;
                if next_len > self.max_event_bytes {
                    return Err(SseError::SseEventTooLarge);
                }
                let current = self.data.get_or_insert_with(Vec::new);
                if separator_len == 1 {
                    current.push(b'\n');
                }
                current.extend_from_slice(value);
            }
            b"event" => self.kind = Some(self.checked_field(value)?),
            b"id" => {
                if value.contains(&0) {
                    return Ok(());
                }
                self.id = Some(self.checked_field(value)?);
            }
            b"retry" => {
                if let Ok(text) = str::from_utf8(value)
                    && let Ok(parsed) = text.parse::<u32>()
                {
                    self.retry_ms = Some(parsed.min(MAX_RETRY_MS));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn checked_field(&self, value: &[u8]) -> Result<Vec<u8>, SseError> {
        if value.len() > self.max_event_bytes {
            return Err(SseError::SseEventTooLarge);
        }
        Ok(value.to_vec())
    }

    fn has_pending_event(&self) -> bool {
        self.data.is_some() || self.kind.is_some() || self.id.is_some() || self.retry_ms.is_some()
    }
}

#[cfg(test)]
mod tests;
