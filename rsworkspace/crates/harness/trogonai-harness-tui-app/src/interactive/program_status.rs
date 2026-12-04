use trogonai_harness_output::compaction_activity::{OperationId, Origin, Outcome, Phase, Snapshot};
use trogonai_harness_types::{TurnFinished, TurnId, TurnPresentationOutcome};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum StatusKind {
    #[default]
    Idle,
    Working,
    Permission(Message),
    Question(Message),
    Done,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Message(String);

impl Message {
    pub(super) fn new(raw: &[u8]) -> Self {
        Self(bounded_text(raw, 256))
    }
}

/// The name a terminal shows for this program's status record, such as the
/// session title or workspace name.
///
/// Bounded to 192 bytes, the largest `title` the program status protocol
/// allows; a terminal may drop a report whose title is longer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Title(String);

impl Title {
    /// Returns `None` when nothing printable remains after sanitising.
    pub(super) fn new(raw: &str) -> Option<Self> {
        let text = bounded_text(raw.as_bytes(), 192);
        (!text.is_empty()).then_some(Self(text))
    }
}

/// Drops invalid UTF-8 and control characters, collapses whitespace, and
/// bounds the result to `limit` bytes without splitting a character, so the
/// text is safe to place inside an escape sequence.
fn bounded_text(raw: &[u8], limit: usize) -> String {
    let mut text = String::with_capacity(limit);
    let mut space_pending = false;
    for character in raw.utf8_chunks().flat_map(|chunk| chunk.valid().chars()) {
        if character.is_control() || character.is_whitespace() {
            space_pending = !text.is_empty();
            continue;
        }
        if text.len() + usize::from(space_pending) + character.len_utf8() > limit {
            while text.len() > limit - 3 {
                text.pop();
            }
            text.push_str("...");
            break;
        }
        if space_pending {
            text.push(' ');
            space_pending = false;
        }
        text.push(character);
    }
    text
}

/// Appends `:key=<base64 of text>`, the protocol's encoding for free text.
fn push_encoded(report: &mut String, key: &str, text: &str) {
    report.push(':');
    report.push_str(key);
    report.push('=');
    report.push_str(&trogonai_harness_text::base64::encode(text.as_bytes()));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Activity {
    Working,
    Permission(Message),
    Question(Message),
    Settled,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Publication {
    #[default]
    Unfinished,
    Awaiting,
    Finished,
}

#[derive(Clone, Default)]
pub(super) struct Reporter {
    settled: StatusKind,
    settled_reported: bool,
    pending_result: bool,
    publication: Publication,
    noted_turn: Option<TurnId>,
    noted_compaction: Option<OperationId>,
    last: Option<StatusKind>,
    title: Option<Title>,
}

impl Reporter {
    pub(super) fn note_turn_started(&mut self) {
        self.settle(StatusKind::Idle, false);
        self.publication = Publication::Unfinished;
    }

    pub(super) fn note_lifecycle_finished(&mut self, finished: TurnFinished) {
        if self.noted_turn.is_some_and(|turn| finished.turn <= turn) {
            return;
        }
        self.noted_turn = Some(finished.turn);
        if !(finished.outcome == TurnPresentationOutcome::Failed
            && self.publication == Publication::Unfinished
            && self.settled == StatusKind::Error)
        {
            self.note_turn_finished(finished.outcome);
        }
        self.publication = if finished.outcome == TurnPresentationOutcome::Completed {
            Publication::Awaiting
        } else {
            Publication::Finished
        };
    }

    pub(super) fn note_published_outcome(&mut self, outcome: TurnPresentationOutcome) {
        if self.publication == Publication::Unfinished {
            self.note_turn_finished(outcome);
        }
        self.publication = Publication::Finished;
    }

    pub(super) fn note_turn_finished(&mut self, outcome: TurnPresentationOutcome) {
        self.settle(
            match outcome {
                TurnPresentationOutcome::Completed => StatusKind::Done,
                TurnPresentationOutcome::Failed => StatusKind::Error,
                TurnPresentationOutcome::Interrupted | TurnPresentationOutcome::Paused => StatusKind::Idle,
            },
            true,
        );
    }

    pub(super) fn note_worker_failure(&mut self) {
        match self.publication {
            Publication::Unfinished if self.settled != StatusKind::Error => self.note_failure(),
            Publication::Awaiting => {
                self.note_failure();
                self.publication = Publication::Finished;
            }
            Publication::Unfinished | Publication::Finished => {}
        }
    }

    pub(super) fn note_failure(&mut self) {
        self.settle(StatusKind::Error, true);
    }

    pub(super) fn note_worker_settled(&mut self) {
        if self.publication == Publication::Awaiting {
            self.publication = Publication::Finished;
        }
    }

    pub(super) fn note_compaction(&mut self, snapshot: &Snapshot) {
        let Some(operation) = &snapshot.operation else {
            return;
        };
        if operation.origin != Origin::Manual || operation.turn_id.is_some() {
            return;
        }
        let Phase::Terminal(feedback) = operation.phase else {
            return;
        };
        if self.noted_compaction == Some(operation.id) {
            return;
        }
        self.noted_compaction = Some(operation.id);
        match feedback.outcome {
            Outcome::Succeeded => self.settle(StatusKind::Done, true),
            Outcome::Failed => self.settle(StatusKind::Error, true),
            Outcome::Cancelled => self.settle(StatusKind::Idle, true),
            Outcome::NoOp | Outcome::Busy => {}
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.last = None;
        if self.settled_reported {
            self.settle(StatusKind::Idle, false);
        }
    }

    /// Names the record in every later report.
    ///
    /// Each report replaces the terminal's whole record, so the title rides on
    /// every report rather than being sent once. A new title is reissued at
    /// once only while the record shows `idle` or `working`: repeating `done`,
    /// `error`, or `blocked` could raise a second notification for the same
    /// event, so those carry the new title on their next change instead.
    pub(super) fn set_title(&mut self, title: Option<Title>) {
        if self.title == title {
            return;
        }
        self.title = title;
        if matches!(self.last, Some(StatusKind::Idle | StatusKind::Working)) {
            self.last = None;
        }
    }

    pub(super) fn has_pending_result(&self) -> bool {
        self.pending_result && self.publication != Publication::Awaiting
    }

    pub(super) fn has_settled_turn(&self) -> bool {
        self.publication == Publication::Finished
    }

    pub(super) fn write_to(
        &mut self,
        output: &dyn trogonai_harness_host::terminal_output::TerminalOutput,
        activity: Activity,
    ) -> Result<(), trogonai_harness_host::terminal_output::TerminalFrameWriteError> {
        let mut next = self.clone();
        if let Some(report) = next.update(activity) {
            output.write_frame(report.as_bytes())?;
        }
        *self = next;
        Ok(())
    }

    pub(super) fn update(&mut self, activity: Activity) -> Option<String> {
        let activity = if activity == Activity::Settled && self.publication == Publication::Awaiting {
            Activity::Working
        } else {
            activity
        };
        let new_result = activity == Activity::Settled && self.pending_result && self.settled != StatusKind::Idle;
        let kind = match activity {
            Activity::Settled => {
                self.pending_result = false;
                self.settled_reported = true;
                self.settled.clone()
            }
            Activity::Working => {
                self.reset_reported_result();
                StatusKind::Working
            }
            Activity::Permission(message) => {
                self.reset_reported_result();
                StatusKind::Permission(message)
            }
            Activity::Question(message) => {
                self.reset_reported_result();
                StatusKind::Question(message)
            }
        };
        if !new_result && self.last.as_ref() == Some(&kind) {
            return None;
        }
        let report = self.render(&kind);
        self.last = Some(kind);
        Some(report)
    }

    fn render(&self, kind: &StatusKind) -> String {
        let state = match kind {
            StatusKind::Idle => "idle",
            StatusKind::Working => "working",
            StatusKind::Permission(_) => "blocked:kind=permission",
            StatusKind::Question(_) => "blocked:kind=question",
            StatusKind::Done => "done",
            StatusKind::Error => "error",
        };
        let mut report = format!("\x1b]7501;state={state}:id=trogonai:app=trogonai");
        if let Some(title) = &self.title {
            push_encoded(&mut report, "title", &title.0);
        }
        if let StatusKind::Permission(message) | StatusKind::Question(message) = kind
            && !message.0.is_empty()
        {
            push_encoded(&mut report, "msg", &message.0);
        }
        report.push_str("\x1b\\");
        report
    }

    fn reset_reported_result(&mut self) {
        if self.settled_reported {
            self.settle(StatusKind::Idle, false);
            self.publication = Publication::Unfinished;
        }
    }

    fn settle(&mut self, kind: StatusKind, pending_result: bool) {
        self.settled = kind;
        self.settled_reported = false;
        self.pending_result = pending_result;
    }
}

#[cfg(test)]
mod tests;
