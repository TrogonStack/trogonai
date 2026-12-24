//! The sessions as something on a screen would list them.

use crate::attention::{Attention, AttentionState};
use crate::lifecycle::Lifecycle;
use crate::request::{ActionRequest, ListFilters, StartTarget};
use crate::result::{ActionOutcome, ActionResult, SessionFacts};
use crate::shell::{Backend, ShellSpec};
use crate::text::{CommandText, ShellPath};
use trogonai_harness_types::SessionId;

/// What a row is called.
///
/// Here the fallback is a variant, so a row that has never been told a name still has one and
/// there is no empty string to mean "not told yet".
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowLabel {
    /// Nothing better than the session's own id.
    Session,
    /// What the session was told to run.
    Command(CommandText),
    /// The shell the session runs, when it was told to run nothing else.
    Shell(ShellPath),
    /// A login shell started with no command to run.
    InteractiveShell,
}

/// One session, as a line on a screen.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Row {
    /// Which session.
    pub session_id: SessionId,
    /// What it is called.
    pub label: RowLabel,
    /// What state it is in.
    pub lifecycle: Lifecycle,
    /// Who is watching it and who may type into it.
    pub attention: AttentionState,
    /// What runs it.
    pub backend: Backend,
}

impl Row {
    /// The text this row is shown under.
    #[must_use]
    pub fn label(&self) -> &str {
        match &self.label {
            RowLabel::Session => self.session_id.as_str(),
            RowLabel::Command(command) => command.as_str(),
            RowLabel::Shell(shell) => shell.as_str(),
            RowLabel::InteractiveShell => "interactive shell",
        }
    }

    /// Whether this row is a session running with nobody watching it.
    #[must_use]
    fn is_background(&self) -> bool {
        self.lifecycle == Lifecycle::Running && self.attention.attention() == Attention::Background
    }
}

/// How much is running that nobody is watching.
///
/// Two things that can disagree are one thing here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BackgroundStatus {
    /// How many sessions are running with nobody watching.
    pub count: usize,
}

impl BackgroundStatus {
    /// Whether anything is running that nobody is watching.
    #[must_use]
    pub const fn running(self) -> bool {
        self.count > 0
    }
}

/// How much of what is listed is running with nobody watching.
#[must_use]
pub fn background_status(rows: &[Row]) -> BackgroundStatus {
    BackgroundStatus {
        count: rows.iter().filter(|row| row.is_background()).count(),
    }
}

/// The sessions heard of so far, in the order they were first heard of.
///
/// This holds no session, only what a screen needs to draw one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Projection {
    rows: Vec<Row>,
}

impl Projection {
    /// The rows as they stand.
    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Takes in what one answer says about the sessions.
    ///
    /// A refusal says nothing about any session, so nothing is taken from one.
    /// An unfiltered listing is the whole catalogue and replaces what is here;
    /// anything else says something about the sessions it names and only
    /// those.
    pub fn observe(&mut self, request: &ActionRequest, outcome: &ActionOutcome) {
        let ActionOutcome::Success(result) = outcome else {
            return;
        };
        match result {
            ActionResult::List(list) => {
                if matches!(request, ActionRequest::List(filters) if names_everything(filters)) {
                    self.replace_all(list.as_slice());
                } else {
                    for facts in list.as_slice() {
                        self.upsert(facts, None);
                    }
                }
            }
            ActionResult::Inspect(inspect) => {
                let label = inspect
                    .command
                    .clone()
                    .map_or_else(|| RowLabel::Shell(inspect.shell.clone()), RowLabel::Command);
                self.upsert(&inspect.session, Some(label));
            }
            ActionResult::Start(start) => {
                self.upsert(&start.session, label_from_request(request));
            }
            ActionResult::Read(read) => self.upsert(read.session(), None),
            ActionResult::Screen(screen) => self.upsert(&screen.session, None),
            ActionResult::Write(write) => self.upsert(write.session(), None),
            ActionResult::Wait(wait) => self.upsert(&wait.session, None),
            ActionResult::Resize(resize) => self.upsert(&resize.session, None),
            ActionResult::Signal(signal) => self.upsert(&signal.session, None),
            ActionResult::Close(close) => self.upsert(&close.session, None),
        }
    }

    /// Forgets every session, and says whether there was anything to forget.
    pub fn clear(&mut self) -> bool {
        let had = !self.rows.is_empty();
        self.rows.clear();
        had
    }

    /// Keeps these sessions and only these, in this order, under the names
    /// they were already going by.
    fn replace_all(&mut self, sessions: &[SessionFacts]) {
        let mut replacement = Self::default();
        for facts in sessions {
            let label = self
                .rows
                .iter()
                .find(|row| row.session_id == facts.session_id)
                .map(|row| row.label.clone());
            replacement.upsert(facts, label);
        }
        *self = replacement;
    }

    /// Brings one session up to date, adding it at the end if it is new.
    ///
    /// A name is only ever replaced by another name, never by not having one.
    fn upsert(&mut self, facts: &SessionFacts, label: Option<RowLabel>) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.session_id == facts.session_id) {
            if let Some(label) = label {
                row.label = label;
            }
            row.lifecycle = facts.lifecycle;
            row.attention = facts.attention;
            row.backend = facts.backend;
            return;
        }
        self.rows.push(Row {
            session_id: facts.session_id.clone(),
            label: label.unwrap_or(RowLabel::Session),
            lifecycle: facts.lifecycle,
            attention: facts.attention,
            backend: facts.backend,
        });
    }
}

/// The name a start asks for, when it asks to run something in particular.
fn label_from_request(request: &ActionRequest) -> Option<RowLabel> {
    let ActionRequest::Start(start) = request else {
        return None;
    };
    match start.target() {
        StartTarget::Command { command, .. } => Some(RowLabel::Command(command.clone())),
        StartTarget::Shell { .. } => match start.shell() {
            ShellSpec::UserLogin => Some(RowLabel::InteractiveShell),
            ShellSpec::Executable { path, .. } => Some(RowLabel::Shell(path.clone())),
        },
    }
}

/// Whether a listing narrowed to nothing, and so named every session there is.
///
/// Owner authority is not a narrowing: it widens a listing to sessions the
/// caller does not own, and a listing so widened is still the whole catalogue.
fn names_everything(filters: &ListFilters) -> bool {
    filters.task_id.is_none()
        && filters.workspace_root.is_none()
        && filters.lifecycle.is_none()
        && filters.backend.is_none()
}

#[cfg(test)]
mod tests;
