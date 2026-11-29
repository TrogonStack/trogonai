//! What a command without a terminal accumulates while it runs.
//!
//! Lines are what a watcher is given, because a partial line redrawn by the next
//! chunk is what a terminal does and this is the boundary that has no terminal. A
//! stream that writes a long run without a newline is still handed over once it
//! reaches [`CHUNK_EMIT_THRESHOLD_BYTES`], so a command that prints a progress
//! bar is not silent until it exits.

use crate::command_output::Stream;

mod constants;
pub use constants::CHUNK_EMIT_THRESHOLD_BYTES;

/// Which bytes a watcher is handed.
///
/// A recorder that will replay the run needs what the command actually wrote; a viewer that
/// will print the bytes needs the version that no terminal obeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CallbackProjection {
    /// The projected text, with controls and undecodable bytes spelled out.
    #[default]
    ModelSafe,
    /// The bytes the command wrote, verbatim.
    Raw,
}

/// A run of bytes handed over while the command is still running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveChunk {
    /// Which of the command's two streams wrote the bytes.
    pub stream: Stream,
    /// The bytes themselves.
    pub bytes: Vec<u8>,
}

impl LiveChunk {
    fn new(stream: Stream, bytes: Vec<u8>) -> Self {
        Self { stream, bytes }
    }
}

/// What one read of a running command produced for whoever is watching it.
///
/// Here the reads are values the caller delivers, so a caller watching nothing pays for nothing
/// and a caller watching two things does not have to reconcile two error sets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delivery {
    /// Every byte the budget admitted, verbatim, for whoever records the run.
    pub accepted: Option<LiveChunk>,
    /// Whole lines, projected as configured, for whoever displays the run.
    pub watched: Vec<LiveChunk>,
}

/// The projected text of a command that ran without a terminal, and the counts
/// that describe what projecting it cost.
///
/// [`add_projection_stats`](Self::add_projection_stats) is separate from
/// [`append`](Self::append) because a reader projects across the chunk boundary
/// and only knows its totals once its stream has ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectOutput {
    projection: CallbackProjection,
    stdout: String,
    stderr: String,
    stdout_pending: Vec<u8>,
    stderr_pending: Vec<u8>,
    stdout_bytes: usize,
    stderr_bytes: usize,
    escaped_controls: usize,
    escaped_invalid: usize,
}

impl DirectOutput {
    /// A fresh accumulator handing watchers the bytes named by `projection`.
    #[must_use]
    pub fn new(projection: CallbackProjection) -> Self {
        Self {
            projection,
            ..Self::default()
        }
    }

    /// Records one read of `stream`, and says what it produced for a watcher.
    ///
    /// `raw` is what the command wrote and `projected` is what it was projected
    /// to. The end of a stream arrives as an empty `raw` with whatever the
    /// projector held back, which is why an empty read is not the same as no
    /// read.
    pub fn append(&mut self, stream: Stream, raw: &[u8], projected: &str) -> Delivery {
        let accepted = (!raw.is_empty()).then(|| LiveChunk::new(stream, raw.to_vec()));
        match stream {
            Stream::Stdout => {
                self.stdout_bytes += raw.len();
                self.stdout.push_str(projected);
            }
            Stream::Stderr => {
                self.stderr_bytes += raw.len();
                self.stderr.push_str(projected);
            }
        }
        let bytes = match self.projection {
            CallbackProjection::ModelSafe => projected.as_bytes(),
            CallbackProjection::Raw => raw,
        };
        let watched = self.emit(stream, bytes, false);
        Delivery { accepted, watched }
    }

    /// Hands over whatever is left in either stream, complete line or not.
    pub fn finish(&mut self) -> Vec<LiveChunk> {
        let mut chunks = self.emit(Stream::Stdout, &[], true);
        chunks.extend(self.emit(Stream::Stderr, &[], true));
        chunks
    }

    /// Adds what one reader's projector spelled out to the totals for the run.
    pub fn add_projection_stats(&mut self, escaped_controls: usize, escaped_invalid: usize) {
        self.escaped_controls += escaped_controls;
        self.escaped_invalid += escaped_invalid;
    }

    /// The projected standard output collected so far.
    #[must_use]
    pub fn stdout(&self) -> &str {
        &self.stdout
    }

    /// The projected standard error collected so far.
    #[must_use]
    pub fn stderr(&self) -> &str {
        &self.stderr
    }

    /// How many bytes the command actually wrote to standard output.
    #[must_use]
    pub const fn stdout_bytes(&self) -> usize {
        self.stdout_bytes
    }

    /// How many bytes the command actually wrote to standard error.
    #[must_use]
    pub const fn stderr_bytes(&self) -> usize {
        self.stderr_bytes
    }

    /// How many control characters were spelled out across both streams.
    #[must_use]
    pub const fn escaped_controls(&self) -> usize {
        self.escaped_controls
    }

    /// How many undecodable bytes were spelled out across both streams.
    #[must_use]
    pub const fn escaped_invalid(&self) -> usize {
        self.escaped_invalid
    }

    fn emit(&mut self, stream: Stream, bytes: &[u8], flush: bool) -> Vec<LiveChunk> {
        let pending = match stream {
            Stream::Stdout => &mut self.stdout_pending,
            Stream::Stderr => &mut self.stderr_pending,
        };
        pending.extend_from_slice(bytes);

        let mut chunks = Vec::new();
        while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
            chunks.push(LiveChunk::new(stream, pending.drain(..=newline).collect::<Vec<u8>>()));
        }
        let hand_over = if flush {
            !pending.is_empty()
        } else {
            pending.len() >= CHUNK_EMIT_THRESHOLD_BYTES
        };
        if hand_over {
            chunks.push(LiveChunk::new(stream, std::mem::take(pending)));
        }
        chunks
    }
}
