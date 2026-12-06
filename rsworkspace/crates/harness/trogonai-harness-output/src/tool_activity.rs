//! Which tool a turn's activity row is about, and for how long.
//!
//! Two turns can also overlap: a finished turn's tools are still on screen when
//! the next turn starts one. The watermarks here are what stop a late event from
//! a turn that is already closed reopening a row nobody is looking at any more.

use std::collections::HashMap;

use trogonai_harness_types::{ToolActivityKind, ToolLifecycleId, ToolName, TurnId};

use crate::entry::EntryId;

/// How a cancelled turn's tool calls should be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CancellationPresentation {
    /// Nothing about cancellation applies.
    #[default]
    None,
    /// The turn was interrupted and this call has not settled yet.
    Pending,
    /// The row should say the tool was cancelled.
    ToolStatus,
    /// Another call replaced this one's slot.
    Replaced,
}

/// How much is known about a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolLifecyclePhase {
    /// A call is streaming and has not named itself yet.
    Provisional,
    /// The call named itself and its arguments are known.
    Authoritative,
    /// The call is over, one way or another.
    Terminal,
}

/// How an activity row should read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    /// Work is under way and nothing is wrong.
    #[default]
    Thinking,
    /// Nothing to draw attention to.
    Neutral,
    /// Something needs the person eventually.
    Warning,
    /// Something that was wrong is now right.
    Success,
    /// Something needs the person now.
    Danger,
}

/// What the activity row is showing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActivityProjection {
    /// Nothing.
    #[default]
    None,
    /// A line about the turn as a whole.
    TurnThinking {
        /// The line.
        label: String,
        /// How it should read.
        tone: Tone,
    },
    /// A line about one tool call.
    ToolSlot {
        /// The transcript entry the call is drawn in.
        entry: EntryId,
        /// What to call the tool when its own name is not known yet.
        fallback_label: String,
        /// Whether the call is still running.
        active: bool,
        /// What kind of work it is.
        kind: ToolActivityKind,
        /// What the turn is doing besides this call, when it is doing anything.
        thinking_label: Option<String>,
    },
}

impl ActivityProjection {
    /// A line about the turn as a whole, in the tone that says work is under way.
    #[must_use]
    pub fn thinking(label: impl Into<String>) -> Self {
        Self::turn_thinking(label, Tone::Thinking)
    }

    /// A line about the turn as a whole.
    #[must_use]
    pub fn turn_thinking(label: impl Into<String>, tone: Tone) -> Self {
        Self::TurnThinking {
            label: label.into(),
            tone,
        }
    }
}

/// Everything a surface needs to draw the activity row once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleSnapshot {
    /// The last turn whose tools are all accounted for.
    pub finalized_turn_watermark: Option<TurnId>,
    /// How many calls have not finished.
    pub active_tool_count: usize,
    /// The entry the row is about.
    pub focused_entry: Option<EntryId>,
    /// What kind of work that entry is doing.
    pub focused_activity_kind: Option<ToolActivityKind>,
    /// What to show.
    pub activity: ActivityProjection,
}

/// What one lifecycle event changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleTransition {
    /// The entry the row was about before the event.
    pub previous_focused_entry: Option<EntryId>,
    /// Where things stand after it.
    pub snapshot: LifecycleSnapshot,
    /// The kind of work the event reported, if it reported any.
    pub applied_activity_kind: Option<ToolActivityKind>,
    /// The call the event ended, if it ended one.
    pub terminal_record: Option<ToolPresentationRecord>,
}

impl LifecycleTransition {
    /// Whether the row moved to a different entry.
    ///
    /// A surface redraws the entry it left as well as the one it arrived at, so
    /// this is the difference between one row changing and two.
    #[must_use]
    pub fn focus_changed(&self) -> bool {
        self.previous_focused_entry != self.snapshot.focused_entry
    }
}

/// What is known about one tool call, and how recently it was the row's subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPresentationRecord {
    /// Which call this is.
    pub id: ToolLifecycleId,
    /// The transcript entry it is drawn in.
    pub entry: EntryId,
    /// Its name, once the call has named itself.
    pub tool_name: Option<ToolName>,
    /// What kind of work it is.
    pub activity_kind: ToolActivityKind,
    /// Whether its output was captured rather than shown as it arrived.
    pub captured_command: bool,
    /// How cancellation should read for this call.
    pub cancellation_presentation: CancellationPresentation,
    /// How much is known about it.
    pub phase: ToolLifecyclePhase,
    /// When it last became the row's subject, counting up from one.
    focus_seq: u64,
}

impl ToolPresentationRecord {
    /// A record for a call that has not been the row's subject yet.
    #[must_use]
    pub fn new(
        id: ToolLifecycleId,
        entry: EntryId,
        tool_name: Option<ToolName>,
        activity_kind: ToolActivityKind,
        phase: ToolLifecyclePhase,
    ) -> Self {
        Self {
            id,
            entry,
            tool_name,
            activity_kind,
            captured_command: false,
            cancellation_presentation: CancellationPresentation::None,
            phase,
            focus_seq: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TurnCancellationState {
    turn: TurnId,
    interrupted: bool,
    notice_presented: bool,
}

/// One call that a finished turn never heard back about.
///
/// Here the identity comes back instead, which is what
/// [`ToolActivityState::commit_turn_finished`] needs and what a caller that wants to say
/// something about the call can look up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackRecord {
    /// Which call it was.
    pub id: ToolLifecycleId,
    /// The transcript entry it was drawn in.
    pub entry: EntryId,
    /// Whether it never got as far as naming itself.
    pub was_provisional: bool,
}

/// Whether a tool call may open a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartAdmission {
    /// It may.
    Accepted,
    /// It names no turn, so nothing can be said about it.
    InvalidIdentity,
    /// Its turn is already closed, at this watermark.
    Finalized(TurnId),
}

/// Every tool call a surface is currently accounting for.
#[derive(Debug, Clone, Default)]
pub struct ToolActivityState {
    records: HashMap<ToolLifecycleId, ToolPresentationRecord>,
    batch_finalized_turn_watermark: Option<TurnId>,
    finalized_turn_watermark: Option<TurnId>,
    turn_cancellation: Option<TurnCancellationState>,
    next_focus_seq: u64,
}

impl ToolActivityState {
    /// Nothing being accounted for.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The last turn whose tools are all accounted for.
    #[must_use]
    pub fn finalized_turn_watermark(&self) -> Option<TurnId> {
        self.finalized_turn_watermark
    }

    /// The turn whose rows are still on screen after a finish, until cleanup.
    #[must_use]
    pub fn batch_finalized_turn_watermark(&self) -> Option<TurnId> {
        self.batch_finalized_turn_watermark
    }

    /// What is known about one call.
    #[must_use]
    pub fn record(&self, id: &ToolLifecycleId) -> Option<&ToolPresentationRecord> {
        self.records.get(id)
    }

    /// What is known about one call, to be changed.
    pub fn record_mut(&mut self, id: &ToolLifecycleId) -> Option<&mut ToolPresentationRecord> {
        self.records.get_mut(id)
    }

    /// How many calls are being accounted for.
    #[must_use]
    pub fn record_count(&self) -> usize {
        self.records.len()
    }

    /// How many of them have not finished.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.records
            .values()
            .filter(|record| record.phase != ToolLifecyclePhase::Terminal)
            .count()
    }

    /// Whether a turn-level cancellation notice should follow this call ending.
    #[must_use]
    pub fn needs_turn_cancellation_notice_after_terminal(&self, id: &ToolLifecycleId) -> bool {
        let Some(cancellation) = &self.turn_cancellation else {
            return false;
        };
        if cancellation.turn != id.turn || !cancellation.interrupted || cancellation.notice_presented {
            return false;
        }
        let Some(settling) = self.record(id) else {
            return false;
        };
        if !matches!(
            settling.cancellation_presentation,
            CancellationPresentation::Pending
                | CancellationPresentation::ToolStatus
                | CancellationPresentation::Replaced
        ) {
            return false;
        }
        !self.records.values().any(|record| {
            record.id.turn == id.turn
                && record.id != *id
                && matches!(
                    record.cancellation_presentation,
                    CancellationPresentation::Pending | CancellationPresentation::ToolStatus
                )
        })
    }

    /// Whether a turn-level cancellation notice should follow the turn finishing.
    #[must_use]
    pub fn needs_turn_cancellation_notice_after_turn_finished(&self, turn: TurnId) -> bool {
        let Some(cancellation) = &self.turn_cancellation else {
            return false;
        };
        if cancellation.turn != turn || cancellation.notice_presented {
            return false;
        }
        !self.records.values().any(|record| {
            record.id.turn == turn
                && matches!(
                    record.cancellation_presentation,
                    CancellationPresentation::Pending | CancellationPresentation::ToolStatus
                )
        })
    }

    /// Starts tracking a turn whose cancellation has been shown.
    pub fn mark_turn_cancellation_presented(&mut self, turn: TurnId) {
        self.turn_cancellation = Some(TurnCancellationState {
            turn,
            interrupted: false,
            notice_presented: false,
        });
    }

    /// Records that a turn was interrupted before its tools settled.
    pub fn mark_turn_interrupted(&mut self, turn: TurnId) {
        if let Some(cancellation) = &mut self.turn_cancellation
            && cancellation.turn == turn
        {
            cancellation.interrupted = true;
        }
    }

    /// Records that the turn-level cancellation notice has been shown.
    pub fn mark_turn_cancellation_notice_presented(&mut self, turn: TurnId) {
        if let Some(cancellation) = &mut self.turn_cancellation
            && cancellation.turn == turn
        {
            cancellation.notice_presented = true;
        }
    }

    /// The call the row is about: the most recent one still running.
    #[must_use]
    pub fn focused_record(&self) -> Option<&ToolPresentationRecord> {
        self.records
            .values()
            .filter(|record| record.phase != ToolLifecyclePhase::Terminal)
            .max_by_key(|record| record.focus_seq)
    }

    /// The turn beyond which nothing may be reopened.
    fn fence(&self) -> TurnId {
        self.finalized_turn_watermark
            .max(self.batch_finalized_turn_watermark)
            .unwrap_or(TurnId::new(0))
    }

    /// Whether a call may open a row.
    #[must_use]
    pub fn admit_start(&self, id: &ToolLifecycleId) -> StartAdmission {
        if id.turn.get() == 0 {
            return StartAdmission::InvalidIdentity;
        }
        let fence = self.fence();
        if id.turn <= fence {
            return StartAdmission::Finalized(fence);
        }
        StartAdmission::Accepted
    }

    /// Whether a turn is closed.
    #[must_use]
    pub fn is_fenced(&self, turn: TurnId) -> bool {
        turn <= self.fence()
    }

    /// Starts accounting for a call, and makes it the row's subject.
    ///
    /// Answers `false` when a call of that identity is already accounted for, leaving it as it
    /// was.
    pub fn insert_record(
        &mut self,
        id: ToolLifecycleId,
        tool_name: Option<ToolName>,
        activity_kind: ToolActivityKind,
        entry: EntryId,
        phase: ToolLifecyclePhase,
    ) -> bool {
        if self.records.contains_key(&id) {
            return false;
        }
        let focus_seq = self.claim_focus();
        let cancellation_presentation = if self
            .turn_cancellation
            .as_ref()
            .is_some_and(|cancellation| cancellation.turn == id.turn)
        {
            CancellationPresentation::Pending
        } else {
            CancellationPresentation::None
        };
        let mut record = ToolPresentationRecord::new(id.clone(), entry, tool_name, activity_kind, phase);
        record.focus_seq = focus_seq;
        record.cancellation_presentation = cancellation_presentation;
        self.records.insert(id, record);
        true
    }

    /// Records what a call turned out to be.
    ///
    /// Answers whether this is the first time the call named itself, which is
    /// when it becomes the row's subject: a second authoritative event for the
    /// same call must not pull the row back off a later one. Answers `None` when
    /// no call of that identity is accounted for.
    pub fn promote(
        &mut self,
        id: &ToolLifecycleId,
        tool_name: ToolName,
        activity_kind: ToolActivityKind,
    ) -> Option<bool> {
        let mut record = self.records.remove(id)?;
        let first_authoritative = record.phase != ToolLifecyclePhase::Authoritative;
        record.tool_name = Some(tool_name);
        record.activity_kind = activity_kind;
        record.phase = ToolLifecyclePhase::Authoritative;
        if first_authoritative {
            record.focus_seq = self.claim_focus();
        }
        self.records.insert(id.clone(), record);
        Some(first_authoritative)
    }

    /// Moves a call to the identity it turned out to have.
    ///
    /// A call that streamed under a provisional identity keeps its row, so the
    /// entry a person is already looking at is the one that fills in. Answers
    /// whether there was such a call.
    #[must_use]
    pub fn rekey(
        &mut self,
        old_id: &ToolLifecycleId,
        new_id: ToolLifecycleId,
        tool_name: ToolName,
        activity_kind: ToolActivityKind,
    ) -> bool {
        let Some(mut record) = self.records.remove(old_id) else {
            return false;
        };
        record.id = new_id.clone();
        record.tool_name = Some(tool_name);
        record.activity_kind = activity_kind;
        record.phase = ToolLifecyclePhase::Authoritative;
        record.focus_seq = self.claim_focus();
        self.records.insert(new_id, record);
        true
    }

    /// Whether a turn's finish is news.
    #[must_use]
    pub fn should_apply_turn_finished(&self, turn: TurnId) -> bool {
        turn.get() != 0 && !self.is_fenced(turn)
    }

    /// The calls a finishing turn never heard back about.
    #[must_use]
    pub fn fallback_records(&self, turn: TurnId) -> Vec<FallbackRecord> {
        let mut fallbacks: Vec<FallbackRecord> = self
            .records
            .values()
            .filter(|record| record.id.turn == turn && record.phase != ToolLifecyclePhase::Terminal)
            .map(|record| FallbackRecord {
                id: record.id.clone(),
                entry: record.entry,
                was_provisional: record.phase == ToolLifecyclePhase::Provisional,
            })
            .collect();
        fallbacks.sort_by_key(|fallback| fallback.entry);
        fallbacks
    }

    /// Closes a turn, ending the calls it never heard back about.
    ///
    /// The turn is fenced only for the current batch, because the rows are still
    /// on screen: what they say has to survive until [`Self::commit_cleanup`]
    /// says the transcript no longer shows them.
    pub fn commit_turn_finished(&mut self, turn: TurnId, fallbacks: &[FallbackRecord]) {
        for fallback in fallbacks {
            if let Some(record) = self.records.get_mut(&fallback.id) {
                record.phase = ToolLifecyclePhase::Terminal;
            }
        }
        self.batch_finalized_turn_watermark = Some(self.batch_finalized_turn_watermark.unwrap_or(turn).max(turn));
    }

    /// The transcript entries that belong to turns up to and including a
    /// watermark, which are the ones a cleanup is about to release.
    #[must_use]
    pub fn cleanup_entries(&self, watermark: TurnId) -> Vec<EntryId> {
        self.entries_where(|record| record.id.turn <= watermark)
    }

    /// The transcript entries that belong to one turn.
    #[must_use]
    pub fn paused_turn_entries(&self, turn: TurnId) -> Vec<EntryId> {
        self.entries_where(|record| record.id.turn == turn)
    }

    /// Stops accounting for one turn's calls without closing the turn.
    ///
    /// A paused turn is one a person can resume, so its rows are given up
    /// without moving the watermark that would refuse them on the way back.
    pub fn release_paused_turn(&mut self, turn: TurnId) {
        self.records.retain(|_, record| record.id.turn != turn);
    }

    /// Stops accounting for every turn up to and including a watermark.
    pub fn commit_cleanup(&mut self, watermark: TurnId) {
        self.records.retain(|_, record| record.id.turn > watermark);
        self.finalized_turn_watermark = Some(self.finalized_turn_watermark.unwrap_or(watermark).max(watermark));
        self.batch_finalized_turn_watermark = None;
    }

    /// The entries of the records a predicate accepts, in a reproducible order.
    ///
    /// Every caller releases all of them, so the order is not something a person can see, but
    /// one that a test can predict is worth more than one that saves a sort.
    fn entries_where(&self, accepts: impl Fn(&ToolPresentationRecord) -> bool) -> Vec<EntryId> {
        let mut entries: Vec<EntryId> = self
            .records
            .values()
            .filter(|record| accepts(record))
            .map(|record| record.entry)
            .collect();
        entries.sort_unstable();
        entries
    }

    /// The next turn at being the row's subject.
    ///
    /// Zero is skipped so that a record built without a sequence sorts behind
    /// every record that has been the subject of anything.
    fn claim_focus(&mut self) -> u64 {
        self.next_focus_seq = self.next_focus_seq.wrapping_add(1);
        if self.next_focus_seq == 0 {
            self.next_focus_seq = 1;
        }
        self.next_focus_seq
    }
}

#[cfg(test)]
mod tests;
