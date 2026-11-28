//! Staying connected to a process rather than running it and leaving.
//!
//! [`crate::process::ProcessSpawn`] answers "what did this command produce",
//! which is the wrong question for a server the runtime talks to for the length of a
//! session: the conversation is the point, and it goes both ways. What that
//! needs is a child whose standard input stays open to be written to and whose
//! standard output arrives as it is written, which is this.
//!
//! Ending the child is a method rather than a consequence of dropping the
//! handle. A caller that has decided the server is not answering has to be able
//! to say so and then still wait for it, and a drop cannot be waited on.

use std::collections::VecDeque;
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;

use crate::process::{Command, ExitStatus, ProcessError};

/// Bytes a child wrote on its standard output, as they arrive.
///
/// The stream ends when the child closes its output, which is how a caller
/// learns the conversation is over without asking.
pub type ChildOutput = Pin<Box<dyn Stream<Item = Result<Bytes, ProcessError>> + Send>>;

/// How many bytes of a child's standard error are kept from the start of the
/// stream.
pub const STDERR_HEAD_CAPACITY: usize = 1024;

/// How many bytes of a child's standard error are kept from the end of the
/// stream.
pub const STDERR_TAIL_CAPACITY: usize = 3072;

/// A bounded head-and-tail capture of an unbounded byte stream.
///
/// A child that crashes says why near the start, and a child that is still
/// chattering says what it is doing now near the end, so both are kept and
/// whatever ran in between is dropped once both are full rather than letting
/// the capture grow with the child.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StderrCapture {
    head_capacity: usize,
    head: Vec<u8>,
    tail_capacity: usize,
    tail: VecDeque<u8>,
    total_len: u64,
}

impl StderrCapture {
    /// A capture that keeps `head_capacity` bytes from the start and
    /// `tail_capacity` bytes from the end.
    #[must_use]
    pub fn new(head_capacity: usize, tail_capacity: usize) -> Self {
        Self {
            head_capacity,
            head: Vec::new(),
            tail_capacity,
            tail: VecDeque::new(),
            total_len: 0,
        }
    }

    /// Takes `bytes` as the next bytes read off the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        self.total_len = self.total_len.saturating_add(bytes.len() as u64);
        let head_room = self.head_capacity.saturating_sub(self.head.len());
        if head_room > 0 {
            let take = head_room.min(bytes.len());
            self.head.extend_from_slice(&bytes[..take]);
        }
        if self.tail_capacity > 0 {
            for &byte in bytes {
                if self.tail.len() == self.tail_capacity {
                    self.tail.pop_front();
                }
                self.tail.push_back(byte);
            }
        }
    }

    /// The bytes kept from the start of the stream.
    #[must_use]
    pub fn head(&self) -> &[u8] {
        &self.head
    }

    /// The bytes kept from the end of the stream.
    #[must_use]
    pub fn tail(&self) -> Vec<u8> {
        self.tail.iter().copied().collect()
    }

    /// Whether anything read off the stream was neither head nor tail.
    #[must_use]
    pub fn omitted(&self) -> bool {
        self.total_len > (self.head_capacity as u64).saturating_add(self.tail_capacity as u64)
    }

    /// The stream as one text: head then tail, each byte once, with `marker`
    /// where the middle was dropped.
    ///
    /// The head and the tail are kept independently, so on a short stream they
    /// hold some of the same bytes; splicing them as they are would repeat
    /// those bytes.
    #[must_use]
    pub fn joined(&self, marker: &[u8]) -> Vec<u8> {
        let mut bytes = self.head.clone();
        if self.omitted() {
            bytes.extend_from_slice(marker);
            bytes.extend(self.tail.iter());
            return bytes;
        }
        let total = usize::try_from(self.total_len).unwrap_or(usize::MAX);
        let unseen = total.saturating_sub(self.head.len());
        let skip = self.tail.len().saturating_sub(unseen);
        bytes.extend(self.tail.iter().skip(skip));
        bytes
    }
}

/// What a host can say about a child's startup after the fact.
///
/// Attached by whoever started the child, so a startup failure is never left
/// explaining only that it failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildDiagnostics {
    /// What the child wrote to its standard error, bounded.
    pub stderr: StderrCapture,
    /// How the child ended, when it has.
    pub exit: Option<ExitStatus>,
}

/// A child the runtime is still talking to.
#[async_trait]
pub trait AttachedProcess: Send {
    /// Writes `bytes` to the child's standard input.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the input is closed or the write failed.
    /// Whether the bytes reached the child is not knowable from the failure,
    /// which is why the caller records that it tried before it calls this.
    async fn write(&mut self, bytes: &[u8]) -> Result<(), ProcessError>;

    /// Closes the child's standard input, telling it nothing more is coming.
    ///
    /// A server that ends when its input ends is stopped by this and by
    /// nothing else, so it comes before [`AttachedProcess::terminate`] rather
    /// than instead of it.
    async fn close_input(&mut self);

    /// Ends the child and everything it started.
    ///
    /// Which of the two a host uses is its own business; what this promises is that the child
    /// is on its way out.
    async fn terminate(&mut self);

    /// Waits for the child to exit and reaps it.
    ///
    /// Answers `None` when the host cannot say how it ended, which is not the
    /// same as it still running: a reaped child whose status was lost is still
    /// a reaped child.
    async fn reap(&mut self) -> Option<ExitStatus>;

    /// What the host can say about this child beyond the pipes it talks over.
    ///
    /// A host with nothing to add leaves this at its default rather than
    /// being made to implement it: most of what talks to a child never fails
    /// to start, so most implementors have nothing to say here.
    fn diagnostics(&self) -> ChildDiagnostics {
        ChildDiagnostics::default()
    }
}

/// A started child and the output it has not written yet.
///
/// Two halves rather than one object because they are held apart: whoever
/// writes to the child owns the handle, and whoever reads it owns the stream,
/// and a reader that had to borrow the handle could not read while a write was
/// outstanding.
pub struct Attached {
    /// What to write to, and what ends the child.
    pub process: Box<dyn AttachedProcess>,
    /// What the child writes back.
    pub output: ChildOutput,
}

/// Something that can start a process and stay connected to it.
///
/// Separate from [`crate::process::ProcessSpawn`] because a host may be able to
/// run a command to completion without being able to hold one open: a sandbox
/// that answers by replaying a recording has output but no input to write to.
#[async_trait]
pub trait ProcessAttach: Send + Sync {
    /// Starts `command` with its standard input and output held open.
    ///
    /// [`Command::stdin`] and [`Command::timeout`] are ignored: input is
    /// written through the handle, and a conversation has no total deadline.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the command could not be started, or when
    /// it started without the pipes this needs.
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError>;
}

/// A host that holds no process open.
///
/// What a WASM embedder is: it may still have a network and a filesystem, and
/// saying so in one place is cheaper than every caller asking.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAttachedProcesses;

#[async_trait]
impl ProcessAttach for NoAttachedProcesses {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        Err(ProcessError::SpawnFailed(format!(
            "this host cannot hold {} open",
            command.program
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_stream_joins_without_repeating_bytes_the_head_and_tail_share() {
        let mut capture = StderrCapture::new(8, 8);
        capture.push(b"0123456789AB");
        assert_eq!(capture.joined(b"|"), b"0123456789AB");
        let mut tiny = StderrCapture::new(64, 64);
        tiny.push(b"reason\n");
        assert_eq!(tiny.joined(b"|"), b"reason\n");
    }

    #[test]
    fn a_long_stream_joins_head_marker_and_tail() {
        let mut capture = StderrCapture::new(4, 4);
        capture.push(b"head-middle-tail");
        assert_eq!(capture.joined(b"|"), b"head|tail");
    }

    #[test]
    fn a_host_that_holds_nothing_open_says_which_command_it_refused() {
        let refused = futures_executor::block_on(NoAttachedProcesses.attach(Command::new("mcp-server")));
        let Err(ProcessError::SpawnFailed(message)) = refused else {
            panic!("a host with no processes refuses the spawn");
        };
        assert!(message.contains("mcp-server"), "{message}");
    }

    #[test]
    fn a_capture_within_both_budgets_keeps_everything_and_omits_nothing() {
        let mut capture = StderrCapture::new(16, 16);
        capture.push(b"boom");
        assert_eq!(capture.head(), b"boom");
        assert_eq!(capture.tail(), b"boom");
        assert!(!capture.omitted());
    }

    #[test]
    fn a_capture_past_both_budgets_keeps_the_start_and_the_newest_end() {
        let mut capture = StderrCapture::new(4, 4);
        capture.push(b"abcdefghijklmnop");
        assert_eq!(capture.head(), b"abcd");
        assert_eq!(capture.tail(), b"mnop");
        assert!(capture.omitted());
    }

    #[test]
    fn a_capture_fed_one_byte_at_a_time_keeps_the_same_ends() {
        let mut capture = StderrCapture::new(4, 4);
        for byte in b"abcdefghijklmnop" {
            capture.push(&[*byte]);
        }
        assert_eq!(capture.head(), b"abcd");
        assert_eq!(capture.tail(), b"mnop");
    }

    #[test]
    fn a_child_nobody_overrides_diagnostics_for_has_nothing_to_say() {
        struct Silent;

        #[async_trait]
        impl AttachedProcess for Silent {
            async fn write(&mut self, _bytes: &[u8]) -> Result<(), ProcessError> {
                Ok(())
            }
            async fn close_input(&mut self) {}
            async fn terminate(&mut self) {}
            async fn reap(&mut self) -> Option<ExitStatus> {
                None
            }
        }

        assert_eq!(Silent.diagnostics(), ChildDiagnostics::default());
    }
}
