//! What the terminal shows of a turn's tools, notices and progress.

use std::time::Duration;

use trogonai_harness_agent::route_recovery_record::{route_recovery_full_detail_notice, route_recovery_notice_tone};
use trogonai_harness_host::Clock;
use trogonai_harness_output::tool_activity::{ActivityProjection, ToolLifecyclePhase};
use trogonai_harness_render::facade::{RESET_STYLE, RenderTheme};
use trogonai_harness_render::footer_render_input::RenderContext;
use trogonai_harness_render::render_request::Reason;
use trogonai_harness_render::transcript_blocks::{RawEntryClass, Styles};
use trogonai_harness_text::diff::{
    DiffEntryPayload, FileChangePreview, FormatStyles, PreviewRow, format_change_payload,
};
use trogonai_harness_text::{ProseDisplay, TerminalSafe, backward_boundary, mask_secrets, strip_terminal_controls};
use trogonai_harness_tooling::Stream;
use trogonai_harness_types::{
    NoticeVisibility, RouteRecoveryStatus, SemanticNotice, StreamState, ToolActivityKind, ToolLifecycleEvent,
    ToolLifecycleId, ToolOutcomeKind, TurnId, TurnPhase, TurnPhaseUpdate, TurnSummary, TurnTiming, TurnTokens,
    UnixMillis,
};

use super::Rendering;

mod constants;
use constants::{MAX_COMMAND_OUTPUT_BYTES, MAX_HELD_DETAILS, MAX_NOTICE_TOPIC_BYTES, STATUS_REFRESH_MILLIS};
pub(crate) use constants::{MAX_NOTICE_BYTES, MAX_STATUS_BYTES};

/// The turn the footer reports on.
#[derive(Default)]
pub(super) struct TurnStatus {
    turn: Option<TurnId>,
    stream: StreamState,
    queued: usize,
    now: Option<UnixMillis>,
    painted: i64,
    recovery: Option<RouteRecoveryStatus>,
    details: Vec<SemanticNotice>,
    summary: Option<TurnSummary>,
}

pub(crate) fn now(clock: &dyn Clock) -> UnixMillis {
    UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0))
}

/// `text` without terminal controls and with recognized secrets masked.
pub(crate) fn redacted(text: &str) -> String {
    let stripped = strip_terminal_controls(text.as_bytes());
    mask_secrets(&String::from_utf8_lossy(&stripped)).into_string()
}

/// Styled `text` as it is, or wholly [`redacted`] when it holds a secret or
/// any control other than styling.
pub(crate) fn redacted_styled(text: &str) -> String {
    let stripped = strip_terminal_controls(text.as_bytes());
    let plain = String::from_utf8_lossy(&stripped);
    if mask_secrets(&plain).is_modified() || !only_styled(text) {
        return redacted(text);
    }
    text.to_owned()
}

fn only_styled(text: &str) -> bool {
    let mut rest = text;
    while let Some(index) = rest.find(|scalar: char| scalar.is_control() && scalar != '\n' && scalar != '\t') {
        let Some(sequence) = rest[index..].strip_prefix("\u{1b}[") else {
            return false;
        };
        let end = sequence
            .find(|scalar: char| !scalar.is_ascii_digit() && scalar != ';' && scalar != ':')
            .unwrap_or(sequence.len());
        let Some(after) = sequence[end..].strip_prefix('m') else {
            return false;
        };
        rest = after;
    }
    true
}

/// One redacted, escaped line of `text`, at most `max_bytes` long.
pub(crate) fn line(text: &str, max_bytes: usize) -> String {
    ProseDisplay::encode(&redacted(text), max_bytes).into_string()
}

/// Redacted, escaped lines of `text`, at most `max_bytes` long.
pub(crate) fn block(text: &str, max_bytes: usize) -> String {
    let mut shown = String::new();
    for (index, source) in redacted(text).split('\n').enumerate() {
        if index > 0 {
            shown.push('\n');
        }
        let room = max_bytes.saturating_sub(shown.len());
        let encoded = TerminalSafe::encode(source.replace('\t', "    ").as_bytes(), room);
        shown.push_str(encoded.as_str());
        if encoded.was_truncated() || shown.len() >= max_bytes {
            shown.truncate(backward_boundary(&shown, max_bytes));
            break;
        }
    }
    shown
}

/// Runtime-written `text` that keeps its styling and spacing, within `max_bytes`.
pub(crate) fn operational(text: &str, max_bytes: usize) -> String {
    let mut shown = redacted_styled(text);
    if shown.len() > max_bytes {
        shown = block(&shown, max_bytes);
    }
    shown
}

fn safe_notice(notice: SemanticNotice) -> SemanticNotice {
    SemanticNotice {
        topic: line(&notice.topic, MAX_NOTICE_TOPIC_BYTES),
        tone: notice.tone,
        body: block(&notice.body, MAX_NOTICE_BYTES),
        visibility: notice.visibility,
    }
}

fn redacted_row(row: &PreviewRow<String>) -> PreviewRow<String> {
    let text = mask_secrets(row.text()).into_string();
    match *row {
        PreviewRow::Context { old_line, new_line, .. } => PreviewRow::Context {
            old_line,
            new_line,
            text,
        },
        PreviewRow::Addition { new_line, .. } => PreviewRow::Addition { new_line, text },
        PreviewRow::Deletion { old_line, .. } => PreviewRow::Deletion { old_line, text },
        PreviewRow::Elision { .. } => PreviewRow::Elision { text },
        PreviewRow::Notice { .. } => PreviewRow::Notice { text },
    }
}

/// The diff a committed change shows, drawn from the preview the host staged.
pub(crate) fn change_diff(preview: &FileChangePreview<String>) -> Option<DiffEntryPayload> {
    let summary = preview.summary();
    if summary.additions == 0 && summary.deletions == 0 {
        return None;
    }
    let rows: Vec<_> = preview.lines().iter().map(redacted_row).collect();
    let theme = RenderTheme::default();
    let styles = FormatStyles::default()
        .with_line_colors(
            &theme.diff_added_style,
            &theme.diff_removed_style,
            &theme.statusline_style,
        )
        .with_marker_accents(&theme.diff_added_marker_style, &theme.diff_removed_marker_style)
        .with_reset(RESET_STYLE);
    format_change_payload(&rows, summary, None, None, &styles).ok()
}

impl Rendering {
    fn styles(&self) -> Styles<'static> {
        self.transcript.store.command.command_output_render.styles
    }

    /// Starts reporting `turn` in the footer.
    pub(crate) fn begin_turn(&mut self, turn: TurnId, now: UnixMillis) {
        self.transcript.worker_status.reset();
        self.transcript.reset_command_output_display("turn started");
        self.status = TurnStatus {
            turn: Some(turn),
            stream: StreamState {
                active: true,
                timing: TurnTiming {
                    started: Some(now),
                    waiting_since: None,
                },
                ..StreamState::default()
            },
            queued: self.status.queued,
            now: Some(now),
            painted: now.as_millis(),
            ..TurnStatus::default()
        };
        self.request_footer();
    }

    /// Stops reporting the turn, leaving behind what it still had to say.
    pub(crate) fn end_turn(&mut self, cancelled: bool) {
        if self.status.turn.is_none() {
            return;
        }
        if let Some(open) = self.transcript.open_command_output_lifecycle_id().cloned() {
            let _ = self.complete_command_output(&open);
        }
        self.transcript.reset_command_output_display("turn ended");
        let _ = self.transcript.finish_lifecycle_batch();
        let status = std::mem::take(&mut self.status);
        self.status.queued = status.queued;
        self.status.now = status.now;
        if !cancelled {
            if let Some(recovery) = status.recovery.filter(|recovery| !recovery.is_recovered()) {
                let tone = route_recovery_notice_tone(&recovery);
                self.show_notice(SemanticNotice::new("provider", tone, recovery.label()));
            }
            for detail in status.details {
                self.transcript.write_notice(detail, true);
            }
            if let Some(summary) = status.summary {
                self.transcript.append_turn_summary_entry(&summary);
            }
        }
        self.transcript.worker_status.reset();
        self.request_footer();
    }

    /// Brings the footer's clock, queue and waiting state up to date.
    pub(crate) fn tick(&mut self, now: UnixMillis, elapsed: Duration, queued: usize, waiting: bool) {
        self.status.now = Some(now);
        let mut changed = self.status.queued != queued;
        self.status.queued = queued;
        changed |= self.transcript.worker_status.expire_transient(now);
        changed |= self.transcript.worker_status.refresh_route_recovery(elapsed);
        if self.status.stream.active {
            let timing = &mut self.status.stream.timing;
            match (waiting, timing.waiting_since) {
                (true, None) => timing.waiting_since = Some(now),
                (false, Some(since)) => {
                    if let Some(started) = timing.started {
                        let waited = now.as_millis().saturating_sub(since.as_millis());
                        timing.started = Some(UnixMillis::new(started.as_millis().saturating_add(waited)));
                    }
                    timing.waiting_since = None;
                    changed = true;
                }
                (true, Some(_)) | (false, None) => {}
            }
            if !waiting && now.as_millis().saturating_sub(self.status.painted) >= STATUS_REFRESH_MILLIS {
                changed = true;
            }
        }
        if changed {
            self.status.painted = now.as_millis();
            self.request_footer();
        }
    }

    pub(super) fn with_status<'a>(&self, context: &RenderContext<'a>) -> RenderContext<'a> {
        let mut context = context.clone();
        context.stream = self.status.stream.clone();
        context.queued_count = self.status.queued;
        if let Some(now) = self.status.now {
            context.now_ms = now.as_millis();
        }
        if let Some(ActivityProjection::TurnThinking { label, tone }) = self.transcript.worker_status.projection() {
            context.activity = ActivityProjection::TurnThinking {
                label: line(&label, MAX_STATUS_BYTES),
                tone,
            };
        }
        context
    }

    pub(crate) fn advance_phase(&mut self, update: TurnPhaseUpdate) {
        if self.status.stream.apply_phase(self.status.turn, update) {
            self.request_footer();
        }
    }

    pub(crate) fn advance_tokens(&mut self, tokens: TurnTokens) {
        if self.status.stream.active && self.status.stream.token_progress != tokens {
            self.status.stream.token_progress = tokens;
            self.request_footer();
        }
    }

    /// Notes that the answer is arriving on a turn no agent drives.
    pub(crate) fn note_generating(&mut self) {
        if self.status.stream.active && self.status.stream.phase != TurnPhase::Generating {
            self.status.stream.phase = TurnPhase::Generating;
            self.request_footer();
        }
    }

    pub(crate) fn show_recovery(&mut self, status: RouteRecoveryStatus, now: UnixMillis) {
        self.transcript.worker_status.set_route_recovery(&status, now);
        self.hold_detail(route_recovery_full_detail_notice(&status));
        self.status.recovery = Some(status);
        self.request_footer();
    }

    pub(crate) fn clear_recovery(&mut self) {
        self.status.recovery = None;
        if self.transcript.worker_status.clear_route_recovery() {
            self.request_footer();
        }
    }

    pub(crate) fn show_notice(&mut self, notice: SemanticNotice) {
        if notice.visibility == NoticeVisibility::FullOnly {
            self.hold_detail(notice);
            return;
        }
        self.transcript.write_notice(safe_notice(notice), true);
    }

    /// Keeps a full-only record until the turn ends, so it cannot split the answer being streamed.
    pub(crate) fn hold_detail(&mut self, notice: SemanticNotice) {
        let notice = safe_notice(notice.only_in_full());
        if notice.body.is_empty() {
            return;
        }
        if self.status.turn.is_none() {
            self.transcript.write_notice(notice, true);
            return;
        }
        if self.status.details.len() >= MAX_HELD_DETAILS {
            self.status.details.remove(0);
        }
        self.status.details.push(notice);
    }

    /// Shows what a turn cost once the turn's other records are written.
    pub(crate) fn show_summary(&mut self, summary: TurnSummary) {
        if self.status.turn.is_some() {
            self.status.summary = Some(summary);
        } else {
            self.transcript.append_turn_summary_entry(&summary);
        }
    }

    pub(crate) fn show_diff(&mut self, diff: &DiffEntryPayload) {
        if diff.preview.is_empty() {
            return;
        }
        let preview = redacted_styled(&String::from_utf8_lossy(&diff.preview));
        self.transcript
            .write_transcript_classified(preview.as_bytes(), true, RawEntryClass::DiffBlock);
    }

    /// Draws one tool lifecycle event, with the output of a command the turn ran under its row.
    pub(crate) fn apply_tool_lifecycle(
        &mut self,
        event: ToolLifecycleEvent,
        ran_command: bool,
        cancelled: bool,
    ) -> Result<(), String> {
        if cancelled && matches!(event, ToolLifecycleEvent::Progress { .. }) {
            return Ok(());
        }
        let event = match event {
            ToolLifecycleEvent::Progress { id, text } => ToolLifecycleEvent::Progress {
                id,
                text: redacted_styled(&text),
            },
            ToolLifecycleEvent::Terminal(mut finished) => {
                finished.outcome.summary = redacted_styled(&finished.outcome.summary);
                finished.result = finished.result.as_deref().map(redacted);
                ToolLifecycleEvent::Terminal(finished)
            }
            other => other,
        };
        let working = matches!(
            event,
            ToolLifecycleEvent::Provisional(_)
                | ToolLifecycleEvent::AuthoritativeStarted(_)
                | ToolLifecycleEvent::Progress { .. }
        );
        let mut output = match &event {
            ToolLifecycleEvent::Terminal(finished)
                if self.transcript.open_command_output_lifecycle_id() == Some(&finished.id) =>
            {
                Some(finished.id.clone())
            }
            _ => None,
        };
        if let ToolLifecycleEvent::Terminal(finished) = &event
            && output.is_none()
            && ran_command
            && !cancelled
            && matches!(
                finished.outcome.kind,
                ToolOutcomeKind::Completed | ToolOutcomeKind::Failed
            )
            && let Some(result) = finished.result.as_deref().filter(|result| !result.trim().is_empty())
            && self
                .transcript
                .tool_activity_record(&finished.id)
                .is_some_and(|record| {
                    record.activity_kind == ToolActivityKind::Command && record.phase != ToolLifecyclePhase::Terminal
                })
        {
            let stream = if finished.outcome.kind == ToolOutcomeKind::Failed {
                Stream::Stderr
            } else {
                Stream::Stdout
            };
            if self.write_command_output(&finished.id, stream, result).is_ok() {
                output = Some(finished.id.clone());
            }
        }
        let transition = self
            .transcript
            .apply_tool_lifecycle(event)
            .map_err(|error| error.to_string());
        if let Some(id) = output {
            let _ = self.complete_command_output(&id);
        }
        let transition = transition?;
        if self.status.stream.active {
            let stream = &mut self.status.stream;
            if let Some(kind) = transition.applied_activity_kind {
                stream.chunks = stream.chunks.saturating_add(1);
                stream.activity.record(kind);
            }
            if working {
                stream.phase = TurnPhase::Running;
            }
            stream.last_activity_kind = transition.snapshot.focused_activity_kind;
            if transition.focus_changed() {
                self.transcript.render_requests.request_animation_reset();
            }
            self.transcript.render_requests.request(Reason::Footer);
        }
        Ok(())
    }

    pub(crate) fn stream_command_output(
        &mut self,
        id: &ToolLifecycleId,
        stream: Stream,
        bytes: &[u8],
    ) -> Result<(), String> {
        if let Some(open) = self.transcript.open_command_output_lifecycle_id().cloned()
            && &open != id
        {
            self.complete_command_output(&open)?;
        }
        let styles = self.styles();
        self.transcript
            .write_recorded_command_output_chunk_atomic(styles, Some(id), stream, bytes)
            .map_err(|error| error.to_string())?;
        self.transcript.render_requests.request(Reason::Transcript);
        Ok(())
    }

    fn write_command_output(&mut self, id: &ToolLifecycleId, stream: Stream, text: &str) -> Result<(), String> {
        if let Some(open) = self.transcript.open_command_output_lifecycle_id().cloned()
            && &open != id
        {
            self.complete_command_output(&open)?;
        }
        let mut shown = text[..backward_boundary(text, MAX_COMMAND_OUTPUT_BYTES)].to_owned();
        if shown.len() < text.len() {
            shown.push_str("\n[command output truncated for display]");
        }
        if !shown.ends_with('\n') {
            shown.push('\n');
        }
        let styles = self.styles();
        self.transcript
            .write_recorded_command_output_chunk_atomic(styles, Some(id), stream, shown.as_bytes())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Seals the command output `id` has open, if it has any.
    pub(crate) fn complete_command_output(&mut self, id: &ToolLifecycleId) -> Result<(), String> {
        if self.transcript.open_command_output_lifecycle_id() != Some(id) {
            return Ok(());
        }
        let styles = self.styles();
        self.transcript
            .flush_recorded_command_output_summary_atomic(styles, Some(id))
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests;
