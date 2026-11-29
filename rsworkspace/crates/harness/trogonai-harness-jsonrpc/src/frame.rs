//! Cutting frames out of a child's standard output, and writing them back.
//!
//! JSON-RPC says nothing about where one message ends and the next begins; the
//! protocol on top does. [`Framing`] is that decision and nothing else, so the
//! reader that pulls bytes off the pipe, bounds what it holds and tells a clean
//! end from a torn one is written once.

use std::cell::Cell;

use futures_util::StreamExt;
use trogonai_harness_host::process::ProcessError;
use trogonai_harness_host::{AttachedProcess, ChildOutput};

use crate::connection::WritePhase;

/// Why no frame could be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum FrameReadError {
    /// More arrived than one frame may hold.
    #[error("the frame is larger than the agreed limit")]
    TooLarge,
    /// The child's output failed rather than ending.
    #[error("the child's output failed")]
    OutputFailed,
    /// The output ended between frames.
    #[error("the child's output ended")]
    Closed,
    /// The output ended partway through a frame.
    #[error("the child's output ended partway through a frame")]
    Incomplete,
    /// The bytes that should say how long the frame is do not.
    #[error("the frame header is malformed")]
    MalformedHeader,
}

/// One frame on its way out: what goes before the body, and what after.
#[derive(Debug)]
pub struct Encoded<'body> {
    /// Written before the body, when the framing needs anything there.
    pub header: Option<Vec<u8>>,
    /// The message itself.
    pub body: &'body str,
    /// Written after the body, when the framing needs anything there.
    pub trailer: &'static [u8],
}

/// Where one message ends and the next begins.
pub trait Framing: Send {
    /// Cuts one whole frame off the front of `buffer`, when one is there.
    ///
    /// Answers `None` when more bytes are needed. Whatever it learned about a
    /// frame it has not finished stays with it, because a read that was given up
    /// on partway resumes from the same buffer.
    ///
    /// # Errors
    ///
    /// Returns [`FrameReadError::TooLarge`] once the frame being assembled cannot
    /// fit in `max_frame_bytes`, and [`FrameReadError::MalformedHeader`] when the
    /// framing's own header cannot be read.
    fn take(&mut self, buffer: &mut Vec<u8>, max_frame_bytes: usize) -> Result<Option<Vec<u8>>, FrameReadError>;

    /// What to write for `body`.
    fn encode<'body>(&self, body: &'body str) -> Encoded<'body>;
}

/// One message per line, as the Model Context Protocol's stdio transport frames it.
///
/// Blank lines are skipped and trailing carriage returns dropped, so a server
/// writing `\r\n` is read the same as one writing `\n`.
#[derive(Debug, Default)]
pub struct NewlineFraming {
    searched_bytes: usize,
    #[cfg(test)]
    inspected_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl NewlineFraming {
    /// Framing with nothing searched yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Framing for NewlineFraming {
    fn take(&mut self, buffer: &mut Vec<u8>, max_frame_bytes: usize) -> Result<Option<Vec<u8>>, FrameReadError> {
        loop {
            let unsearched = &buffer[self.searched_bytes..];
            let newline = unsearched.iter().position(|byte| *byte == b'\n');
            #[cfg(test)]
            self.inspected_bytes.fetch_add(
                newline.map_or(unsearched.len(), |index| index + 1),
                std::sync::atomic::Ordering::Relaxed,
            );
            if let Some(index) = newline {
                let index = self.searched_bytes + index;
                self.searched_bytes = 0;
                // A line that arrived whole is held to the same ceiling as
                // one still arriving: the limit is on the frame, not on how
                // the pipe happened to chunk it.
                if index > max_frame_bytes {
                    return Err(FrameReadError::TooLarge);
                }
                let mut line = buffer.drain(..=index).collect::<Vec<u8>>();
                line.pop();
                while line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                return Ok(Some(line));
            }
            // Remembering how far the search got is what keeps a server that
            // never stops writing from making every new chunk rescan the ones
            // before it; the ceiling is checked against what has accumulated
            // for the same reason, rather than against a finished line.
            self.searched_bytes = buffer.len();
            if buffer.len() > max_frame_bytes {
                return Err(FrameReadError::TooLarge);
            }
            return Ok(None);
        }
    }

    fn encode<'body>(&self, body: &'body str) -> Encoded<'body> {
        Encoded {
            header: None,
            body,
            trailer: b"\n",
        }
    }
}

mod constants;
pub use constants::MAX_HEADER_BYTES;

/// A `Content-Length` header block in front of each message, as the Language
/// Server Protocol's base protocol frames it.
#[derive(Debug, Default)]
pub struct ContentLengthFraming {
    /// The header already read for the frame being assembled: how many bytes
    /// it took, and how long the body it announced is.
    announced: Option<(usize, usize)>,
}

impl ContentLengthFraming {
    /// Framing with no header read yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Framing for ContentLengthFraming {
    fn take(&mut self, buffer: &mut Vec<u8>, max_frame_bytes: usize) -> Result<Option<Vec<u8>>, FrameReadError> {
        let (header_bytes, body_bytes) = match self.announced {
            Some(announced) => announced,
            None => {
                let Some(end) = header_end(buffer) else {
                    if buffer.len() > MAX_HEADER_BYTES {
                        return Err(FrameReadError::MalformedHeader);
                    }
                    return Ok(None);
                };
                if end > MAX_HEADER_BYTES {
                    return Err(FrameReadError::MalformedHeader);
                }
                let body_bytes = content_length(&buffer[..end])?;
                if body_bytes > max_frame_bytes {
                    return Err(FrameReadError::TooLarge);
                }
                let announced = (end, body_bytes);
                self.announced = Some(announced);
                announced
            }
        };
        let frame_bytes = header_bytes + body_bytes;
        if buffer.len() < frame_bytes {
            return Ok(None);
        }
        self.announced = None;
        buffer.drain(..header_bytes);
        Ok(Some(buffer.drain(..body_bytes).collect()))
    }

    fn encode<'body>(&self, body: &'body str) -> Encoded<'body> {
        Encoded {
            header: Some(format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes()),
            body,
            trailer: b"",
        }
    }
}

/// Where the header block ends, counting its blank line.
///
/// Only the first `MAX_HEADER_BYTES` and the blank line after them are looked
/// at: a block that has not ended by then is malformed however much follows.
fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer[..buffer.len().min(MAX_HEADER_BYTES + 4)]
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

/// The body length a header block announces.
///
/// Field names are matched without regard to case, as HTTP-style headers are;
/// fields other than `Content-Length` are allowed and ignored, but a block that
/// names the length twice or not at all cannot be trusted to say where the body
/// ends.
fn content_length(block: &[u8]) -> Result<usize, FrameReadError> {
    let text = std::str::from_utf8(block).map_err(|_| FrameReadError::MalformedHeader)?;
    let mut length = None;
    for line in text.split("\r\n").filter(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':').ok_or(FrameReadError::MalformedHeader)?;
        if !name.trim().eq_ignore_ascii_case("content-length") {
            continue;
        }
        if length.is_some() {
            return Err(FrameReadError::MalformedHeader);
        }
        let value = value.trim();
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(FrameReadError::MalformedHeader);
        }
        length = Some(value.parse::<usize>().map_err(|_| FrameReadError::MalformedHeader)?);
    }
    length.ok_or(FrameReadError::MalformedHeader)
}

/// Reads whole frames off a child's standard output.
///
/// That eagerness is the point: a server that never stops writing must not be able to make the
/// reader hold an unbounded frame, so the ceiling is checked as bytes accumulate rather than
/// against the finished frame.
pub struct FrameReader<F> {
    output: ChildOutput,
    buffer: Vec<u8>,
    ended: bool,
    framing: F,
}

impl<F> std::fmt::Debug for FrameReader<F> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FrameReader")
            .field("buffered", &self.buffer.len())
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl<F: Framing> FrameReader<F> {
    /// Reads `output` framed by `framing`.
    #[must_use]
    pub fn new(output: ChildOutput, framing: F) -> Self {
        Self {
            output,
            buffer: Vec::new(),
            ended: false,
            framing,
        }
    }

    /// Whether the output has ended, cleanly or not.
    #[must_use]
    pub const fn ended(&self) -> bool {
        self.ended
    }

    /// The framing, for encoding what goes the other way.
    #[must_use]
    pub const fn framing(&self) -> &F {
        &self.framing
    }

    /// The next whole frame.
    ///
    /// Safe to give up on partway: everything read so far stays buffered, and
    /// the next call carries on from it.
    ///
    /// # Errors
    ///
    /// Returns [`FrameReadError`] when the frame is too large or its header is
    /// malformed, or when the output failed or ended before a frame was whole.
    pub async fn next_frame(&mut self, max_frame_bytes: usize) -> Result<String, FrameReadError> {
        loop {
            if let Some(frame) = self.framing.take(&mut self.buffer, max_frame_bytes)? {
                // A frame that is not valid UTF-8 is not a JSON-RPC message
                // either way, so it is let through as lossy text rather than
                // rejected here: the JSON parse after this is the one place
                // that records a rejected frame, and this keeps noisy, invalid
                // bytes converging on it the same way a valid-but-unparseable
                // banner would.
                return Ok(String::from_utf8_lossy(&frame).into_owned());
            }
            // A stream that has ended is not polled again: nothing promises it
            // is fused, and one that is not may panic or repeat itself.
            if self.ended {
                return Err(if self.buffer.is_empty() {
                    FrameReadError::Closed
                } else {
                    FrameReadError::Incomplete
                });
            }
            match self.output.next().await {
                Some(Ok(chunk)) => self.buffer.extend_from_slice(&chunk),
                Some(Err(_)) => {
                    self.ended = true;
                    return Err(FrameReadError::OutputFailed);
                }
                None => {
                    self.ended = true;
                    return Err(if self.buffer.is_empty() {
                        FrameReadError::Closed
                    } else {
                        FrameReadError::Incomplete
                    });
                }
            }
        }
    }

    /// Reads and discards everything until the output ends.
    ///
    /// Nothing reads a frame after this, so each chunk is dropped as it arrives:
    /// keeping it would let a child that talks all through its shutdown window
    /// grow the buffer for as long as that window lasts.
    pub async fn drain(&mut self) {
        if self.ended {
            return;
        }
        while let Some(chunk) = self.output.next().await {
            if chunk.is_err() {
                break;
            }
        }
        self.ended = true;
    }
}

/// Writes one encoded frame, recording how far it got in `phase`.
///
/// Each part is its own write, so a write that fails partway leaves `phase` at
/// [`WritePhase::Writing`], which is what tells the caller the pipe now holds
/// half a frame.
///
/// # Errors
///
/// Returns the [`ProcessError`] of the first write that failed.
pub async fn write_frame(
    process: &mut dyn AttachedProcess,
    encoded: Encoded<'_>,
    phase: &Cell<WritePhase>,
) -> Result<(), ProcessError> {
    phase.set(WritePhase::Writing);
    if let Some(header) = &encoded.header {
        process.write(header).await?;
    }
    process.write(encoded.body.as_bytes()).await?;
    if !encoded.trailer.is_empty() {
        process.write(encoded.trailer).await?;
    }
    phase.set(WritePhase::Committed);
    Ok(())
}

#[cfg(test)]
mod tests;
