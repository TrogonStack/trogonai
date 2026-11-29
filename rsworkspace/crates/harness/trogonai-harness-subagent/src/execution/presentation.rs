//! What a turn has said so far, before any of it is history.
//!
//! Everything here is bounded on the way in rather than on the way out. Once
//! [`LivePresentationState`] has decided a piece of text or an event does not
//! fit, it is gone, and the corresponding `_truncated` flag is the only record
//! that there was more. That is what lets a snapshot be handed to a reader with
//! no further filtering, and it is why the flags travel with the data rather
//! than being worked out by comparing lengths against the limits.
//!
//! The event type is a parameter rather than `WorkerEvent` itself. The
//! reference names `worker_runtime.WorkerEvent` directly, which this crate
//! cannot: `WorkerEvent` lives in `trogonai-harness-agent`, `trogonai-harness-agent` depends on `trogonai-harness-tools`
//! and `trogonai-harness-tools` depends on this crate, so naming it would close a dependency
//! cycle. The state asks only one thing of an event, what it costs to retain,
//! so that one thing is [`LiveEvent`] and the crate that owns the variants
//! writes the implementation.

use std::fmt;

use trogonai_harness_types::{ToolName, WorkId};

use crate::communication::ToolActivityPhase;
use crate::execution::live::{
    MAX_LIVE_PRESENTATION_BYTES, MAX_LIVE_PRESENTATION_EVENT_BYTES, MAX_LIVE_PRESENTATION_EVENTS,
    MAX_LIVE_TOOL_ACTIVITY, MAX_LIVE_TOOL_NAME_BYTES,
};

/// What a live presentation needs to know about an event it is asked to keep.
///
/// Both answers matter and they are different: a `None` event is dropped without marking the
/// presentation truncated, because nothing a reader would have drawn was lost.
pub trait LiveEvent: Clone + fmt::Debug {
    /// What retaining this would cost the event budget, or [`None`] when this
    /// is not presentation and is not retained at all.
    fn live_byte_cost(&self) -> Option<usize>;
}

/// How many times a presentation has changed.
///
/// A reader keeps the last one it drew and redraws when it sees a different
/// one. It is deliberately only comparable for equality: the counter wraps, so
/// asking which of two revisions is larger has no answer worth acting on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PresentationRevision(u64);

impl PresentationRevision {
    /// Records that something changed.
    fn bump(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
}

/// The name of a tool a live turn reported using, held to what it is drawn at.
///
/// Bounded by truncation rather than by rejection, because the name arrives from a turn that is
/// already running and there is nothing useful to do with a refusal at that point.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LiveToolName(String);

impl LiveToolName {
    /// The longest this may be.
    pub const MAX_BYTES: usize = MAX_LIVE_TOOL_NAME_BYTES;

    /// Reads a tool's name as much of it as is drawn.
    #[must_use]
    pub fn truncating(name: &ToolName) -> Self {
        let raw = name.as_str();
        Self(raw[..trogonai_harness_text::boundary::backward_boundary(raw, Self::MAX_BYTES)].to_owned())
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LiveToolName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// One tool call a live turn reported, and where it had got to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LiveToolActivity {
    /// What the tool is called.
    pub tool_name: LiveToolName,
    /// Where the call had got to when it was reported.
    pub phase: ToolActivityPhase,
}

/// A turn's presentation as it stood at one moment, owned by whoever asked.
///
/// Handed out by [`LivePresentationState::snapshot`] and never shared with the
/// state it came from, so a reader can hold one while the turn keeps running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePresentation<E> {
    /// The work this presentation belongs to.
    pub work_id: WorkId,
    /// How many times it had changed when this was taken.
    pub revision: PresentationRevision,
    /// What the turn has said.
    pub text: String,
    /// Whether there was more text than is here.
    pub text_truncated: bool,
    /// The tool calls it reported.
    pub tools: Vec<LiveToolActivity>,
    /// Whether there were more tool calls than are here.
    pub tools_truncated: bool,
    /// The events it produced.
    pub events: Vec<E>,
    /// Whether there were more events than are here.
    pub events_truncated: bool,
}

/// A turn's presentation while it is still being said.
#[derive(Debug)]
pub struct LivePresentationState<E> {
    work_id: Option<WorkId>,
    revision: PresentationRevision,
    text: String,
    text_truncated: bool,
    tools: Vec<LiveToolActivity>,
    tools_truncated: bool,
    events: Vec<E>,
    event_bytes: usize,
    events_truncated: bool,
}

impl<E> Default for LivePresentationState<E> {
    fn default() -> Self {
        Self {
            work_id: None,
            revision: PresentationRevision::default(),
            text: String::new(),
            text_truncated: false,
            tools: Vec::new(),
            tools_truncated: false,
            events: Vec::new(),
            event_bytes: 0,
            events_truncated: false,
        }
    }
}

impl<E: LiveEvent> LivePresentationState<E> {
    /// Starts a presentation for one piece of work, discarding any before it.
    pub fn begin(&mut self, work_id: &WorkId) {
        self.clear();
        self.work_id = Some(work_id.clone());
    }

    /// Discards what is held and counts that as a change.
    ///
    /// The revision survives rather than resetting. A reader that kept the last
    /// revision it drew is comparing against a counter that only ever moves, so
    /// clearing has to move it too or the reader would not notice the turn's
    /// presentation had gone away.
    pub fn clear(&mut self) {
        self.work_id = None;
        self.text.clear();
        self.text_truncated = false;
        self.tools.clear();
        self.tools_truncated = false;
        self.events.clear();
        self.event_bytes = 0;
        self.events_truncated = false;
        self.revision.bump();
    }

    /// Adds what the turn just said, as much of it as still fits.
    pub fn append_text(&mut self, value: &str) {
        if self.work_id.is_none() || value.is_empty() {
            return;
        }
        let remaining = MAX_LIVE_PRESENTATION_BYTES.saturating_sub(self.text.len());
        let take = trogonai_harness_text::boundary::backward_boundary(value, remaining.min(value.len()));
        self.text.push_str(&value[..take]);
        if take < value.len() {
            self.text_truncated = true;
        }
        self.revision.bump();
    }

    /// Records a tool call reaching a phase, if there is room for another.
    pub fn append_tool(&mut self, tool_name: &ToolName, phase: ToolActivityPhase) {
        if self.work_id.is_none() {
            return;
        }
        if self.tools.len() >= MAX_LIVE_TOOL_ACTIVITY {
            self.tools_truncated = true;
            self.revision.bump();
            return;
        }
        self.tools.push(LiveToolActivity {
            tool_name: LiveToolName::truncating(tool_name),
            phase,
        });
        self.revision.bump();
    }

    /// Retains a copy of an event, if it is presentation and there is budget.
    ///
    /// The caller keeps its own event. What is kept here is a copy, because the
    /// snapshot outlives the turn that produced it.
    pub fn append_event(&mut self, event: &E) {
        if self.work_id.is_none() {
            return;
        }
        let Some(cost) = event.live_byte_cost() else {
            return;
        };
        if self.events.len() >= MAX_LIVE_PRESENTATION_EVENTS
            || cost > MAX_LIVE_PRESENTATION_EVENT_BYTES.saturating_sub(self.event_bytes)
        {
            self.events_truncated = true;
            self.revision.bump();
            return;
        }
        self.events.push(event.clone());
        self.event_bytes += cost;
        self.revision.bump();
    }

    /// An owned copy of what is held, or [`None`] when no work is in flight.
    #[must_use]
    pub fn snapshot(&self) -> Option<LivePresentation<E>> {
        let work_id = self.work_id.clone()?;
        Some(LivePresentation {
            work_id,
            revision: self.revision,
            text: self.text.clone(),
            text_truncated: self.text_truncated,
            tools: self.tools.clone(),
            tools_truncated: self.tools_truncated,
            events: self.events.clone(),
            events_truncated: self.events_truncated,
        })
    }
}

/// Wherever a running turn's presentation is being collected.
pub trait LivePresentationSink<E> {
    /// Says that the turn produced this text.
    fn append_text(&self, text: &str);

    /// Says that a tool call reached this phase.
    fn append_tool(&self, tool_name: &ToolName, phase: ToolActivityPhase);

    /// Says that the turn produced this event.
    fn append_event(&self, event: &E);
}

#[cfg(test)]
mod tests;
