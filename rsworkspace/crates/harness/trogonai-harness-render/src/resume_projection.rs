//! Owned, detached presentation state for one resume.
//!
//! Effectful artifact, background, and policy decisions are resolved before values enter here.

use thiserror::Error;
use trogonai_harness_text::diff::{DiffBlockId, DiffEntry, DiffEntryPayload, wrap_with_markers};
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::{
    CommandProcessOutcome, PersistedToolResult, PersistedToolStatus, SemanticNotice, StoredOutput, ToolActivityKind,
    ToolLifecycleId, ToolOutcomeKind, TurnSummary, UserTurn,
};

use crate::command_output_runtime::{self, CommandOutputRuntimeError, sync_command_output_block_entries};
use crate::facade::RESET_STYLE;
use crate::source_preparation::{prepare_full_transcript_viewport_source, prepare_transcript_source};
use crate::transcript_blocks::{AssistantTurnSegments, RawEntryClass, ToolDetailRecord, TranscriptEntry};
use crate::transcript_runtime::TranscriptRuntime;
use crate::transcript_store::{TranscriptStore, TranscriptStoreError, append_capped_within_capacity};

mod constants;
use constants::{HINT_STYLE, RED_STYLE, SYSTEM_NOTICE_TEXT_STYLE, WARNING_STYLE};

/// Failure while building or finalizing a detached resume projection.
#[derive(Debug, Error)]
pub enum ResumeProjectionError {
    /// Retained transcript mutation failed.
    #[error(transparent)]
    Store(#[from] TranscriptStoreError),
    /// Command-output admission failed.
    #[error(transparent)]
    CommandOutput(#[from] CommandOutputRuntimeError),
    /// Historical tool detail was not found for the entry.
    #[error("missing tool detail for entry {0}")]
    MissingToolDetail(u32),
}

/// Owned, detached presentation state for one resume.
pub struct ResumeProjection {
    runtime: TranscriptRuntime,
    created_at_ms: i64,
    retention_cap: usize,
    publication_source: Option<crate::source_preparation::TranscriptPreparationSource>,
    pending_diffs: Vec<DiffEntry>,
    next_diff_id: u32,
    finalized: bool,
    consumed: bool,
}

impl ResumeProjection {
    /// Clones detached presentation state from `source`.
    pub fn init(source: &TranscriptRuntime, created_at_ms: i64, next_diff_id: u32) -> Self {
        let mut store = source.store.clone_detached_presentation_state();
        let retention_cap = store.max_retained_transcript_bytes;
        store.max_retained_transcript_bytes = usize::MAX;
        store.command.max_retained_transcript_bytes = usize::MAX;
        store.command.columns = source.layout.cols();
        Self {
            runtime: TranscriptRuntime {
                layout: source.layout,
                store,
                ..TranscriptRuntime::default()
            },
            created_at_ms,
            retention_cap,
            publication_source: None,
            pending_diffs: Vec::new(),
            next_diff_id,
            finalized: false,
            consumed: false,
        }
    }

    /// Starts detached with the source presentation policy but no conversation.
    pub fn init_empty(source: &TranscriptRuntime, created_at_ms: i64, next_diff_id: u32) -> Self {
        let mut projection = Self::init(source, created_at_ms, next_diff_id);
        projection.runtime.clear_transcript();
        projection.runtime.store.command.next_entry_id = 1;
        projection
    }

    fn store(&self) -> &TranscriptStore {
        &self.runtime.store
    }

    fn store_mut(&mut self) -> &mut TranscriptStore {
        &mut self.runtime.store
    }

    fn append_entry(&mut self, entry: TranscriptEntry) -> u32 {
        let entry_id = entry.id();
        self.store_mut().command.entries.push(entry);
        self.store_mut().command.next_entry_id = self.store_mut().command.next_entry_id.saturating_add(1);
        self.store_mut().replaceable_last_line = false;
        self.store_mut().replaceable_start = 0;
        entry_id
    }

    /// Appends a semantic notice stamped with the projection timestamp.
    pub fn append_notice(&mut self, notice: SemanticNotice) -> Result<u32, ResumeProjectionError> {
        let id = self.store().command.next_entry_id;
        Ok(self.append_entry(TranscriptEntry::SemanticNotice {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
            topic: notice.topic,
            tone: notice.tone,
            body: notice.body,
            visibility: notice.visibility,
            pending_replacement: false,
        }))
    }

    /// Appends an owned user turn stamped with the projection timestamp.
    pub fn append_user_turn(&mut self, turn: UserTurn) -> Result<u32, ResumeProjectionError> {
        let id = self.store().command.next_entry_id;
        Ok(self.append_entry(TranscriptEntry::UserTurn {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
            turn,
            skill_tokens: Vec::new(),
        }))
    }

    /// Appends classified raw bytes, returning `0` for empty input.
    pub fn append_raw_classified(&mut self, text: &[u8], class: RawEntryClass) -> Result<u32, ResumeProjectionError> {
        if text.is_empty() {
            return Ok(0);
        }
        self.append_raw_owned(text.to_vec(), class)
    }

    fn append_raw_owned(&mut self, owned: Vec<u8>, class: RawEntryClass) -> Result<u32, ResumeProjectionError> {
        let id = self.store().command.next_entry_id;
        Ok(self.append_entry(TranscriptEntry::RawBytes {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
            bytes: owned,
            class,
            lifecycle_pinned: false,
        }))
    }

    /// Appends a historical tool status line.
    pub fn append_tool_status(&mut self, kind: ToolOutcomeKind, summary: &str) -> Result<u32, ResumeProjectionError> {
        let line = format_historical_tool_status_line(kind, summary);
        self.append_raw_owned(line, RawEntryClass::ToolStatus)
    }

    /// Appends assistant prose, extending the trailing turn when possible.
    pub fn append_assistant_text(&mut self, text: &str) -> Result<(), ResumeProjectionError> {
        if text.is_empty() {
            return Ok(());
        }
        if let Some(mut segments) = self.runtime.store.tail_assistant_segments() {
            segments.text.extend_from_slice(text.as_bytes());
            return Ok(());
        }
        let id = self.store().command.next_entry_id;
        let mut segments = AssistantTurnSegments::default();
        segments.text.extend_from_slice(text.as_bytes());
        self.append_entry(TranscriptEntry::AssistantTurn {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
            segments,
        });
        Ok(())
    }

    /// Appends a completed assistant table.
    pub fn append_assistant_table(&mut self, table: TablePayload) -> Result<(), ResumeProjectionError> {
        let id = self.store().command.next_entry_id;
        self.append_entry(TranscriptEntry::AssistantTable {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
            table,
        });
        Ok(())
    }

    /// Appends a completed assistant code block.
    pub fn append_assistant_code_block(&mut self, block: CodeBlockPayload) -> Result<(), ResumeProjectionError> {
        let id = self.store().command.next_entry_id;
        self.append_entry(TranscriptEntry::AssistantCodeBlock {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
            block,
        });
        Ok(())
    }

    /// Appends a completed assistant thematic rule.
    pub fn append_assistant_thematic_rule(&mut self) -> Result<(), ResumeProjectionError> {
        let id = self.store().command.next_entry_id;
        self.append_entry(TranscriptEntry::AssistantThematicRule {
            id,
            created_at_ms: self.created_at_ms,
            inline_hidden: false,
        });
        Ok(())
    }

    /// Updates the projection timestamp when `created_at_ms` is positive.
    pub fn set_created_at_ms(&mut self, created_at_ms: i64) {
        if created_at_ms > 0 {
            self.created_at_ms = created_at_ms;
        }
    }

    /// Appends a dim turn-duration and token-accounting row.
    pub fn append_turn_summary(&mut self, summary: &TurnSummary) -> Result<(), ResumeProjectionError> {
        self.runtime.append_turn_summary_entry(summary);
        Ok(())
    }

    /// Sets retained command metadata on one historical tool detail.
    pub fn set_historical_tool_command_metadata(
        &mut self,
        entry_id: u32,
        display: &str,
        action_label: &str,
    ) -> Result<(), ResumeProjectionError> {
        let Some(detail) = tool_detail_mut(self.store_mut(), entry_id) else {
            return Err(ResumeProjectionError::MissingToolDetail(entry_id));
        };
        detail.command_display = Some(display.to_owned());
        detail.command_action_label = Some(action_label.to_owned());
        self.runtime.mark_transcript_content_dirty_from(entry_id);
        Ok(())
    }

    /// Appends detached command output using the projection timestamp.
    pub fn append_command_output(
        &mut self,
        lifecycle_id: Option<&ToolLifecycleId>,
        stream: Stream,
        text: &str,
    ) -> Result<(), ResumeProjectionError> {
        let created_at_ms = self.created_at_ms;
        let store = self.store_mut();
        let styles = store.command.command_output_render.styles;
        command_output_runtime::write_command_output_chunk_detached(
            &mut store.command,
            styles,
            lifecycle_id,
            stream,
            text.as_bytes(),
            true,
            created_at_ms,
        )?;
        Ok(())
    }

    /// Finishes the open detached command block.
    pub fn finish_command_output(
        &mut self,
        lifecycle_id: Option<&ToolLifecycleId>,
    ) -> Result<(), ResumeProjectionError> {
        let created_at_ms = self.created_at_ms;
        let store = self.store_mut();
        let styles = store.command.command_output_render.styles;
        command_output_runtime::flush_command_output_summary_detached(
            &mut store.command,
            styles,
            lifecycle_id,
            created_at_ms,
        )?;
        Ok(())
    }

    /// Attaches a historical tool detail to one entry.
    pub fn attach_historical_tool_detail(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) -> Result<(), ResumeProjectionError> {
        attach_historical_tool_detail_resolved(self.store_mut(), entry_id, call, activity_kind, result, None, None)
    }

    /// Attaches a historical tool detail with an explicit lifecycle.
    pub fn attach_historical_tool_detail_with_lifecycle(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
        lifecycle_id: &ToolLifecycleId,
    ) -> Result<(), ResumeProjectionError> {
        attach_historical_tool_detail_resolved(
            self.store_mut(),
            entry_id,
            call,
            activity_kind,
            result,
            Some(lifecycle_id),
            None,
        )
    }

    /// Attaches detail after command output without rebuilding the cache.
    pub fn attach_historical_tool_detail_after_command_output(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        activity_kind: ToolActivityKind,
        result: &PersistedToolResult,
    ) -> Result<(), ResumeProjectionError> {
        let command_output_entry_id = latest_command_output_entry_id(self.store());
        attach_historical_tool_detail_resolved(
            self.store_mut(),
            entry_id,
            call,
            activity_kind,
            result,
            None,
            command_output_entry_id,
        )
    }

    /// Attaches a tool call that never reported a result.
    pub fn attach_historical_tool_call_without_result(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
    ) -> Result<(), ResumeProjectionError> {
        upsert_tool_detail_start(self.store_mut(), entry_id, None, call, None);
        if let Some(detail) = tool_detail_mut(self.store_mut(), entry_id) {
            detail.outcome = Some(ToolOutcomeKind::Failed);
        }
        Ok(())
    }

    /// Points historical command detail at the latest command-output entry.
    pub fn attach_historical_command_output(&mut self, entry_id: u32) {
        let Some(command_output_entry_id) = latest_command_output_entry_id(self.store()) else {
            return;
        };
        if let Some(detail) = tool_detail_mut(self.store_mut(), entry_id) {
            detail.command_output_entry_id = Some(command_output_entry_id);
        }
    }

    /// Attaches a cancelled command detail.
    pub fn attach_historical_cancelled_command_detail(
        &mut self,
        entry_id: u32,
        call: &ToolCall,
        command_artifact_handle: Option<&str>,
        replayed_output: bool,
    ) -> Result<(), ResumeProjectionError> {
        let command_output_entry_id = if replayed_output {
            latest_command_output_entry_id(self.store())
        } else {
            None
        };
        upsert_tool_detail_start(self.store_mut(), entry_id, None, call, Some(ToolActivityKind::Command));
        update_tool_detail_terminal(
            self.store_mut(),
            entry_id,
            ToolActivityKind::Command,
            ToolOutcomeKind::Cancelled,
            None,
            None,
            command_artifact_handle.map(str::to_owned),
            None,
            None,
            command_output_entry_id,
        );
        Ok(())
    }

    /// Appends a diff preview and retains the full sidecar.
    pub fn append_diff(&mut self, mut payload: DiffEntryPayload) -> Result<(), ResumeProjectionError> {
        let id = DiffBlockId::new(self.next_diff_id);
        let wrapped = wrap_with_markers(id, &payload.preview);
        self.append_raw_classified(&wrapped, RawEntryClass::DiffBlock)?;
        self.pending_diffs.push(DiffEntry {
            id,
            full: payload.full.take(),
        });
        self.next_diff_id = self.next_diff_id.saturating_add(1);
        Ok(())
    }

    /// Finalizes publication and retained continuation together.
    pub fn finalize(&mut self) -> Result<(), ResumeProjectionError> {
        self.finalize_for_presentation(false)
    }

    /// Finalizes while preserving an open command-output prefix for live resumes.
    pub fn finalize_live_presentation(&mut self) -> Result<(), ResumeProjectionError> {
        self.finalize_for_presentation(true)
    }

    fn finalize_for_presentation(&mut self, allow_open_command_block: bool) -> Result<(), ResumeProjectionError> {
        self.finalize_inner(allow_open_command_block)
    }

    fn finalize_inner(&mut self, allow_open_command_block: bool) -> Result<(), ResumeProjectionError> {
        debug_assert!(!self.finalized);
        debug_assert!(!self.consumed);
        debug_assert!(
            allow_open_command_block || self.store().command.command_output_display.open_command_block.is_none()
        );

        let full_flow = {
            sync_command_output_block_entries(&mut self.store_mut().command);
            let mut source = prepare_transcript_source(self.store(), None);
            std::mem::take(&mut source.bytes)
        };
        self.publication_source = Some(prepare_full_transcript_viewport_source(self.store(), full_flow));

        let retention_cap = self.retention_cap;
        let publication_bytes = self
            .publication_source
            .as_ref()
            .map(|source| source.bytes.clone())
            .unwrap_or_default();
        let max_transcript_bytes = self.store().max_transcript_bytes;
        let columns = self.store().columns();

        {
            let store = self.store_mut();
            store.max_retained_transcript_bytes = retention_cap;
            store.command.max_retained_transcript_bytes = retention_cap;
            let retention_changed = store.enforce_structured_retention_and_report(None);
            if !retention_changed {
                store.transcript.clear();
                store.replaceable_last_line = false;
                store.replaceable_start = 0;
                append_capped_within_capacity(
                    &mut store.transcript,
                    &publication_bytes,
                    max_transcript_bytes,
                    &mut store.replaceable_last_line,
                    &mut store.replaceable_start,
                );
                store.last_rendered_cols = columns;
                store.transcript_cache_origin_untrimmed = store.transcript.len() == publication_bytes.len();
            }
            store.recompute_cursor_from_transcript();
        }
        self.finalized = true;
        Ok(())
    }

    /// Installs a finalized projection into a live runtime.
    pub fn install(&mut self, target: &mut TranscriptRuntime) {
        debug_assert!(self.finalized);
        debug_assert!(!self.consumed);
        debug_assert!(target.store.pending_resume_source.is_none());

        install_detached_presentation(&mut self.runtime.store, &mut target.store);
        let resume_flow = self
            .publication_source
            .as_ref()
            .map(|source| source.bytes.clone())
            .unwrap_or_default();
        target.store.pending_resume_source = self.publication_source.take();
        target.store.reconcile_detached_install_source(resume_flow.as_slice());
        target.store.recompute_cursor_from_transcript();
        target.store.mark_transcript_content_dirty();
        self.consumed = true;
        self.runtime = TranscriptRuntime {
            layout: self.runtime.layout,
            store: TranscriptStore::default(),
            ..TranscriptRuntime::default()
        };
    }

    /// Transfers a finalized projection into a standalone runtime.
    #[must_use]
    pub fn into_runtime(mut self) -> TranscriptRuntime {
        debug_assert!(self.finalized);
        debug_assert!(!self.consumed);
        debug_assert!(self.runtime.store.pending_resume_source.is_none());

        self.runtime.store.pending_resume_source = self.publication_source.take();
        let resume_flow = self.runtime.store.pending_resume_flow().to_vec();
        self.runtime
            .store
            .reconcile_detached_install_source(resume_flow.as_slice());
        self.runtime.store.mark_transcript_content_dirty();
        self.consumed = true;
        self.runtime
    }

    /// Transfers full-diff sidecars to the caller.
    #[must_use]
    pub fn take_pending_diffs(&mut self) -> Vec<DiffEntry> {
        debug_assert!(self.finalized);
        debug_assert!(!self.consumed);
        std::mem::take(&mut self.pending_diffs)
    }

    /// Prepared publication bytes after finalization.
    #[must_use]
    pub fn publication_source(&self) -> Option<&crate::source_preparation::TranscriptPreparationSource> {
        self.publication_source.as_ref()
    }

    /// Detached runtime state before consumption.
    #[must_use]
    pub fn runtime(&self) -> &TranscriptRuntime {
        &self.runtime
    }
}

/// Formats a historical tool status line for detached resume projection.
#[must_use]
pub fn format_historical_tool_status_line(kind: ToolOutcomeKind, summary: &str) -> Vec<u8> {
    lifecycle_terminal_line(kind, summary)
}

fn install_detached_presentation(source: &mut TranscriptStore, target: &mut TranscriptStore) {
    target.command.entries.swap_contents(&mut source.command.entries);
    std::mem::swap(&mut target.command.tool_details, &mut source.command.tool_details);
    std::mem::swap(
        &mut target.command.folded_command_blocks,
        &mut source.command.folded_command_blocks,
    );
    std::mem::swap(
        &mut target.command.command_output_blocks,
        &mut source.command.command_output_blocks,
    );
    std::mem::swap(&mut target.transcript, &mut source.transcript);
    target.command.next_entry_id = source.command.next_entry_id;
    target.last_rendered_cols = source.last_rendered_cols;
    target.transcript_cache_origin_untrimmed = source.transcript_cache_origin_untrimmed;
    target.command.command_output_display = source.command.command_output_display;
    target.command.command_output_render = source.command.command_output_render;
    target.replaceable_last_line = source.replaceable_last_line;
    target.replaceable_row = source.replaceable_row;
    target.replaceable_start = source.replaceable_start;
}

fn lifecycle_terminal_line(kind: ToolOutcomeKind, summary: &str) -> Vec<u8> {
    let marker = lifecycle_marker(kind);
    let prefix_end = leading_sgr_prefix_end(summary.as_bytes());
    let has_marker = summary
        .get(prefix_end..)
        .is_some_and(|tail| tail.starts_with('\u{25cf}'));
    let cancelled = kind == ToolOutcomeKind::Cancelled;
    let text_style = if cancelled { HINT_STYLE } else { "" };
    let text_reset = if cancelled { RESET_STYLE } else { "" };
    let follow_up = if cancelled {
        " · What can trogonai do differently?"
    } else {
        ""
    };
    let normalized = if has_marker {
        let prefix = &summary[..prefix_end];
        let body = summary.get(prefix_end + '\u{25cf}'.len_utf8()..).unwrap_or("");
        format!(
            "{marker_style}{glyph}{RESET_STYLE}{prefix}{text_style}{body}{text_reset}{follow_up}",
            marker_style = marker.style,
            glyph = marker.glyph,
        )
    } else {
        format!(
            "{marker_style}{glyph}{RESET_STYLE} {text_style}{summary}{text_reset}{follow_up}",
            marker_style = marker.style,
            glyph = marker.glyph,
        )
    };
    lifecycle_line(&normalized)
}

struct LifecycleMarker {
    style: &'static str,
    glyph: &'static str,
}

fn lifecycle_marker(kind: ToolOutcomeKind) -> LifecycleMarker {
    match kind {
        ToolOutcomeKind::Completed => LifecycleMarker {
            style: SYSTEM_NOTICE_TEXT_STYLE,
            glyph: "\u{25cf}",
        },
        ToolOutcomeKind::Failed => LifecycleMarker {
            style: RED_STYLE,
            glyph: "\u{25cf}",
        },
        ToolOutcomeKind::Denied => LifecycleMarker {
            style: RED_STYLE,
            glyph: "\u{2298}",
        },
        ToolOutcomeKind::Cancelled => LifecycleMarker {
            style: WARNING_STYLE,
            glyph: "\u{25aa}",
        },
        ToolOutcomeKind::Deferred => LifecycleMarker {
            style: WARNING_STYLE,
            glyph: "\u{21bb}",
        },
        ToolOutcomeKind::Unknown => LifecycleMarker {
            style: WARNING_STYLE,
            glyph: "\u{25cc}",
        },
    }
}

fn lifecycle_line(text: &str) -> Vec<u8> {
    if text.ends_with('\n') {
        text.as_bytes().to_vec()
    } else {
        format!("{text}\n").into_bytes()
    }
}

fn leading_sgr_prefix_end(text: &[u8]) -> usize {
    let mut index = 0;
    while index + 2 <= text.len() && text[index] == 0x1b && text[index + 1] == b'[' {
        let mut end = index + 2;
        while end < text.len() && (text[end] < 0x40 || text[end] > 0x7e) {
            end += 1;
        }
        if end == text.len() || text[end] != b'm' {
            break;
        }
        index = end + 1;
    }
    index
}

fn latest_command_output_entry_id(store: &TranscriptStore) -> Option<u32> {
    store
        .command
        .command_output_blocks
        .last()?
        .entry_id
        .or_else(|| {
            store
                .command
                .command_output_blocks
                .last()?
                .live_entry_ids
                .first()
                .copied()
        })
        .or_else(|| {
            store
                .command
                .command_output_blocks
                .last()?
                .source_entry_ids
                .first()
                .copied()
        })
        .or_else(|| {
            store
                .command
                .command_output_blocks
                .last()?
                .lines
                .iter()
                .find_map(|line| line.entry_id)
        })
}

fn tool_detail_mut(store: &mut TranscriptStore, entry_id: u32) -> Option<&mut ToolDetailRecord> {
    store
        .command
        .tool_details
        .iter_mut()
        .find(|detail| detail.entry_id == entry_id)
}

fn upsert_tool_detail_start(
    store: &mut TranscriptStore,
    entry_id: u32,
    lifecycle_id: Option<&ToolLifecycleId>,
    call: &ToolCall,
    activity_kind: Option<ToolActivityKind>,
) {
    if let Some(detail) = tool_detail_mut(store, entry_id) {
        detail.tool_name = call.name.as_str().to_owned();
        if let Some(kind) = activity_kind {
            detail.activity_kind = Some(kind);
        }
        detail.arguments_json = Some(call.arguments_json.clone());
        detail.captured_command = call.name.as_str() == "run_command";
        if let Some(id) = lifecycle_id {
            detail.lifecycle_id = Some(id.clone());
        }
        return;
    }
    store.command.tool_details.push(ToolDetailRecord {
        entry_id,
        created_at_ms: 0,
        tool_name: call.name.as_str().to_owned(),
        captured_command: call.name.as_str() == "run_command",
        activity_kind,
        arguments_json: Some(call.arguments_json.clone()),
        result: None,
        result_handle: None,
        command_artifact_handle: None,
        command_output_replay: None,
        command_process_presentation: None,
        command_display: None,
        command_action_label: None,
        outcome: None,
        fallback_disposition: None,
        lifecycle_id: lifecycle_id.cloned(),
        presentation_group_id: None,
        command_output_entry_id: None,
    });
}

fn attach_historical_tool_detail_resolved(
    store: &mut TranscriptStore,
    entry_id: u32,
    call: &ToolCall,
    activity_kind: ToolActivityKind,
    result: &PersistedToolResult,
    lifecycle_id: Option<&ToolLifecycleId>,
    command_output_entry_id: Option<u32>,
) -> Result<(), ResumeProjectionError> {
    let context_deferred = result.is_context_deferred();
    let deferred = result.is_deferred();
    let command_artifact_handle = if !deferred && activity_kind == ToolActivityKind::Command {
        command_output_runtime::command_artifact_handle_from_result(&result.output).map(str::to_owned)
    } else {
        None
    };
    upsert_tool_detail_start(store, entry_id, lifecycle_id, call, Some(activity_kind));
    let outcome = if context_deferred {
        ToolOutcomeKind::Deferred
    } else if deferred {
        ToolOutcomeKind::Denied
    } else if result.status == PersistedToolStatus::Success
        || (activity_kind == ToolActivityKind::Command && result.memory.command_process().is_some())
    {
        ToolOutcomeKind::Completed
    } else {
        ToolOutcomeKind::Failed
    };
    let result_text = if deferred { None } else { Some(result.output.clone()) };
    let result_handle = if deferred {
        None
    } else {
        match result.memory.output() {
            StoredOutput::OutOfLine { handle, .. } => Some(handle.clone()),
            StoredOutput::Inline => None,
        }
    };
    let command_output_replay = if deferred {
        None
    } else {
        result.memory.command_output_replay().cloned()
    };
    let command_process_presentation = if deferred {
        None
    } else {
        result.memory.command_process()
    };
    update_tool_detail_terminal(
        store,
        entry_id,
        activity_kind,
        outcome,
        result_text,
        result_handle,
        command_artifact_handle,
        command_output_replay,
        command_process_presentation,
        command_output_entry_id.or_else(|| {
            if activity_kind == ToolActivityKind::Command {
                latest_command_output_entry_id(store)
            } else {
                None
            }
        }),
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_tool_detail_terminal(
    store: &mut TranscriptStore,
    entry_id: u32,
    activity_kind: ToolActivityKind,
    outcome: ToolOutcomeKind,
    result: Option<String>,
    result_handle: Option<String>,
    command_artifact_handle: Option<String>,
    command_output_replay: Option<trogonai_harness_types::CommandOutputReplay>,
    command_process_presentation: Option<CommandProcessOutcome>,
    command_output_entry_id: Option<u32>,
) {
    let Some(detail) = tool_detail_mut(store, entry_id) else {
        return;
    };
    detail.activity_kind = Some(activity_kind);
    detail.outcome = Some(outcome);
    detail.fallback_disposition = None;
    detail.result = result;
    detail.result_handle = result_handle;
    detail.command_artifact_handle = command_artifact_handle;
    detail.command_output_replay = command_output_replay;
    detail.command_process_presentation = command_process_presentation;
    if activity_kind == ToolActivityKind::Command {
        detail.command_output_entry_id = command_output_entry_id;
    }
}

#[cfg(test)]
mod tests;
