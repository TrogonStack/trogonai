//! Where `trogonai-agent ask` sends the things a person can see, when nothing is drawing
//! a terminal UI.
//!
//! What survives is the shape `AskContext` talks to, `Runtime.pushText`, `pushToolLifecycle`, `pushNotice`, `pushDiffBlock`, `semanticSink` and `finish`, captured here as the [`AskPresenter`] trait so `terminal` and `terminal_no_color` output modes still have somewhere to send their output.
//!
//! [`RawPresenter`] is the one implementation this build ships.
//!
//! `semantic_sink` returns a borrowed `Option<&dyn trogonai_harness_agent::assistant_stream::SemanticPresentationSink>`, matching `trogonai-harness-agent`'s own seam (`assistant_stream.rs`'s `semantic: Option<&'surface dyn SemanticPresentationSink>`) rather than an owned handle.

mod constants;

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use async_trait::async_trait;
use constants::MAX_TRACKED_TRAILING_NEWLINES;
use trogonai_harness_agent::assistant_stream::SemanticPresentationSink;
use trogonai_harness_agent::runtime_deps::TextEmission;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_types::ToolName;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::notice::SemanticNotice;

struct RunOutput {
    stdout: super::run::WriteFn,
    stderr: super::run::WriteFn,
    stderr_color: bool,
}

#[async_trait(?Send)]
impl PresenterOutput for RunOutput {
    async fn write_stdout(&self, bytes: &[u8]) -> Result<(), PresenterError> {
        let text = std::str::from_utf8(bytes).map_err(|error| PresenterError::WriteFailed(error.to_string()))?;
        (self.stdout)(text).map_err(|error| PresenterError::WriteFailed(error.to_string()))
    }

    fn write_stderr(&self, bytes: &[u8]) -> Result<(), PresenterError> {
        let text = std::str::from_utf8(bytes).map_err(|error| PresenterError::WriteFailed(error.to_string()))?;
        (self.stderr)(&shown_on_stderr(self.stderr_color, text))
            .map_err(|error| PresenterError::WriteFailed(error.to_string()))
    }
}

/// `text` as stderr may show it: as styled on a colour terminal, and without
/// ANSI sequences anywhere else, so a log or a script reading stderr gets
/// plain text.
pub(crate) fn shown_on_stderr(stderr_color: bool, text: &str) -> Cow<'_, str> {
    if stderr_color {
        Cow::Borrowed(text)
    } else {
        trogonai_harness_acp::prompt::text::strip_ansi(text)
    }
}

/// Why a presenter could not show something.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PresenterError {
    /// The underlying write failed.
    #[error("the presenter's output could not be written: {0}")]
    WriteFailed(String),
}

/// Where a presenter's bytes actually go.
///
/// Kept separate from [`AskPresenter`] itself so the production
/// implementation can be supplied once the entry point knows how this
/// process's real standard output and standard error are reached, without
/// `presenter.rs` reaching for `std::io` directly.
#[async_trait(?Send)]
pub trait PresenterOutput {
    /// Writes `bytes` to standard output, waiting until every byte lands.
    async fn write_stdout(&self, bytes: &[u8]) -> Result<(), PresenterError>;

    /// Writes `bytes` to standard error.
    ///
    /// Sync per Ruling 17: the only production writer
    /// (`write_real_stderr`) is `io::Write::write_all` underneath, and a
    /// tool-lifecycle event must be shown before the turn loop's next
    /// `await` on a permission decision, not after it.
    fn write_stderr(&self, bytes: &[u8]) -> Result<(), PresenterError>;
}

/// The seam `AskContext` draws through, for the output modes that show
/// something beyond raw or JSON capture.
#[async_trait(?Send)]
pub trait AskPresenter {
    /// Shows a piece of assistant or operational text.
    async fn push_text(&self, emission: &TextEmission) -> Result<(), PresenterError>;

    /// Shows a tool call moving through its lifecycle, synchronously.
    ///
    /// Sync per Ruling 17: `trogonai_harness_agent::tool_presentation::ToolLifecycleSink::push`
    /// is sync, and the turn loop opens a provisional row and then awaits a
    /// permission decision with no presenter output in between
    /// (`step_run.rs:449-476`, `step_dispatch.rs:660-673`), so a lifecycle
    /// event must be visible before that await, not buffered past it.
    fn push_tool_lifecycle_now(&self, event: &ToolLifecycleEvent) -> Result<(), PresenterError>;

    /// Shows a notice.
    async fn push_notice(&self, notice: &SemanticNotice) -> Result<(), PresenterError>;

    /// Shows a diff.
    async fn push_diff_block(&self, entry: &DiffEntryPayload) -> Result<(), PresenterError>;

    /// The sink a streamed answer's finished tables, code blocks and
    /// thematic rules are drawn through, or `None` when nothing is set up to
    /// draw them (see the module doc comment).
    fn semantic_sink(&self) -> Option<&dyn SemanticPresentationSink>;

    /// Settles anything the presenter was holding back until the run ended.
    async fn finish(&self) -> Result<(), PresenterError>;
}

/// The one [`AskPresenter`] this build ships: a plain-text approximation of
/// `OutputMode::raw`'s own writes, used for `terminal` and
/// `terminal_no_color` modes now that the real TUI is out of scope.
///
/// Assistant and operational text goes to standard output, run together with the same paragraph-boundary logic `writeRawAssistantBytes` uses so two pieces of text that arrive back to back neither collide mid-word nor pick up more than one blank line between them.
pub struct RawPresenter {
    output: Rc<dyn PresenterOutput>,
    has_output: Cell<bool>,
    boundary_pending: Cell<bool>,
    trailing_newlines: Cell<u8>,
}

impl RawPresenter {
    pub(crate) fn for_run(stdout: super::run::WriteFn, stderr: super::run::WriteFn, stderr_color: bool) -> Self {
        Self::new(Rc::new(RunOutput {
            stdout,
            stderr,
            stderr_color,
        }))
    }

    /// Builds a presenter that writes through `output`.
    ///
    /// `semantic_sink` always returns `None`; see the module doc comment.
    #[must_use]
    pub fn new(output: Rc<dyn PresenterOutput>) -> Self {
        Self {
            output,
            has_output: Cell::new(false),
            boundary_pending: Cell::new(false),
            trailing_newlines: Cell::new(0),
        }
    }

    fn request_boundary(&self) {
        if self.has_output.get() {
            self.boundary_pending.set(true);
        }
    }

    /// Writes `text` to standard output, inserting a separator first when a
    /// boundary is pending, and updates the trailing-newline count the next
    /// boundary separator is chosen from.
    async fn write_raw_text(&self, text: &str) -> Result<(), PresenterError> {
        if text.is_empty() {
            return Ok(());
        }
        if self.boundary_pending.get() && self.has_output.get() {
            let separator = match self.trailing_newlines.get() {
                0 => "\n\n",
                1 => "\n",
                _ => "",
            };
            self.output.write_stdout(separator.as_bytes()).await?;
        }
        self.boundary_pending.set(false);
        self.output.write_stdout(text.as_bytes()).await?;
        self.has_output.set(true);
        let trailing = trailing_newline_count(text);
        self.trailing_newlines.set(if trailing == text.len() {
            MAX_TRACKED_TRAILING_NEWLINES.min(self.trailing_newlines.get().saturating_add(clamp_u8(trailing)))
        } else {
            clamp_u8(trailing)
        });
        Ok(())
    }

    /// Writes one plain status line about a tool call to standard error.
    fn write_status_line(&self, line: &str) -> Result<(), PresenterError> {
        self.output.write_stderr(line.as_bytes())?;
        self.output.write_stderr(b"\n")
    }
}

/// How many `\n` bytes `text` ends with, capped only by `text`'s own length.
fn trailing_newline_count(text: &str) -> usize {
    text.bytes().rev().take_while(|&byte| byte == b'\n').count()
}

/// `count`, clamped to what a `u8` can hold and to
/// [`MAX_TRACKED_TRAILING_NEWLINES`].
fn clamp_u8(count: usize) -> u8 {
    u8::try_from(count)
        .unwrap_or(u8::MAX)
        .min(MAX_TRACKED_TRAILING_NEWLINES)
}

#[async_trait(?Send)]
impl AskPresenter for RawPresenter {
    async fn push_text(&self, emission: &TextEmission) -> Result<(), PresenterError> {
        match emission {
            TextEmission::AssistantRendered(text) | TextEmission::Operational(text) => self.write_raw_text(text).await,
            TextEmission::AssistantStarted | TextEmission::AssistantSource(_) => Ok(()),
        }
    }

    fn push_tool_lifecycle_now(&self, event: &ToolLifecycleEvent) -> Result<(), PresenterError> {
        match event {
            ToolLifecycleEvent::Provisional(_) => Ok(()),
            ToolLifecycleEvent::AuthoritativeStarted(started) => {
                self.request_boundary();
                self.write_status_line(&format_started_line(&started.tool_name))
            }
            ToolLifecycleEvent::Progress { text, .. } => self.write_status_line(text),
            ToolLifecycleEvent::Terminal(finished) => {
                self.write_status_line(&format_finished_line(&finished.outcome.summary))
            }
            ToolLifecycleEvent::TurnFinished(_) => Ok(()),
        }
    }

    async fn push_notice(&self, notice: &SemanticNotice) -> Result<(), PresenterError> {
        self.output.write_stderr(b"[notice] ")?;
        self.output.write_stderr(notice.body.as_bytes())?;
        self.output.write_stderr(b"\n")
    }

    async fn push_diff_block(&self, entry: &DiffEntryPayload) -> Result<(), PresenterError> {
        self.output.write_stderr(&entry.preview)
    }

    fn semantic_sink(&self) -> Option<&dyn SemanticPresentationSink> {
        None
    }

    async fn finish(&self) -> Result<(), PresenterError> {
        Ok(())
    }
}

/// The line `RawPresenter` shows when a tool starts.
fn format_started_line(tool_name: &ToolName) -> String {
    format!("> {tool_name}")
}

/// The line `RawPresenter` shows when a tool stops.
fn format_finished_line(summary: &str) -> String {
    format!("< {summary}")
}

#[cfg(test)]
mod tests;
