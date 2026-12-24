//! Transcript writes and the frame work they request.
//!
//! One owner holds writer state and delegates retained transcript mutation to [`TranscriptStore`].

use trogonai_harness_types::Layout;

use crate::paint_plan::{FrameInvalidationRange, FrameInvalidationReason, FrameInvalidationSet};
use crate::transcript_blocks::{RawEntryClass, TranscriptEntry};
use crate::transcript_measure::walk_text;
use crate::transcript_store::{
    TranscriptPaintRequest, TranscriptSourceRewriteMode, TranscriptStore, append_capped_within_capacity,
};

/// Transcript storage plus the viewport and frame state affected by writes.
#[derive(Clone, Debug)]
pub struct TranscriptWriter {
    /// Retained entries and the bounded paint cache.
    pub store: TranscriptStore,
    /// Active terminal layout.
    pub layout: Layout,
    /// Current viewport top row.
    pub viewport_top_row: u16,
    /// Whether the next paint must compact deferred scroll.
    pub pending_scroll_compact: bool,
    /// Whether transcript content has been painted at least once.
    pub has_painted_transcript: bool,
    /// Whether the transcript band needs frame preparation.
    pub transcript_band_dirty: bool,
    /// Whether the viewport must be cleared before repainting.
    pub viewport_clear_pending: bool,
    /// Whether shimmer presentation is active.
    pub shimmer_active: bool,
    /// Whether shimmer presentation occupies an overlay.
    pub shimmer_is_overlay: bool,
    /// Latest reason the stable transcript anchor was invalidated.
    pub transcript_anchor_invalidation: Option<&'static str>,
    /// Pending frame invalidations.
    pub frame_invalidations: FrameInvalidationSet,
}

impl TranscriptWriter {
    /// Builds a writer around retained transcript storage.
    #[must_use]
    pub fn new(mut store: TranscriptStore, layout: Layout) -> Self {
        store.command.columns = layout.cols();
        if store.command.entries.is_empty() && store.command.next_entry_id == 0 {
            store.command.next_entry_id = 1;
        }
        let viewport_top_row = store.owned_top_row;
        Self {
            store,
            layout,
            viewport_top_row,
            pending_scroll_compact: false,
            has_painted_transcript: false,
            transcript_band_dirty: false,
            viewport_clear_pending: false,
            shimmer_active: false,
            shimmer_is_overlay: false,
            transcript_anchor_invalidation: None,
            frame_invalidations: FrameInvalidationSet::empty(),
        }
    }

    /// Writes bytes to the paint cache without creating a retained entry.
    ///
    /// When `record` is false, only cursor geometry and frame dirtiness
    /// change; the cache and retained entries remain untouched.
    pub fn write_transcript_bytes(&mut self, text: &[u8], record: bool) {
        self.write_transcript_bytes_internal(text, record, None);
    }

    /// Writes cache bytes and attributes their repaint to `entry_id`.
    ///
    /// This is used by structured writers that already own the retained
    /// entry and need to update only its rendered bytes.
    pub fn write_transcript_bytes_from(&mut self, text: &[u8], record: bool, entry_id: u32) {
        self.write_transcript_bytes_internal(text, record, Some(entry_id));
    }

    fn write_transcript_bytes_internal(&mut self, text: &[u8], record: bool, dirty_entry_id: Option<u32>) {
        if text.is_empty() {
            return;
        }

        self.forget_shimmer();
        if record {
            self.store.transcript_cache_origin_untrimmed = false;
            append_capped_within_capacity(
                &mut self.store.transcript,
                text,
                self.store.max_transcript_bytes,
                &mut self.store.replaceable_last_line,
                &mut self.store.replaceable_start,
            );
            self.store.replaceable_last_line = false;
            self.store.replaceable_start = 0;
        }

        self.advance_cursor(text);
        self.request_transcript_paint(record, dirty_entry_id);
    }

    /// Writes unknown raw transcript bytes.
    ///
    /// Returns zero when the write is cache-only or empty.
    pub fn write_transcript(&mut self, text: &[u8], record: bool) -> u32 {
        self.write_transcript_classified(text, record, RawEntryClass::UnknownRaw)
    }

    /// Appends live stream bytes into one open [`RawEntryClass::UnknownRaw`]
    /// block instead of opening a new retained entry per chunk.
    ///
    /// Interactive turns stream many small deltas; each `write_transcript`
    /// call would otherwise become its own block and pick up the default
    /// blank-row gap between neighboring UnknownRaw blocks, which paints as
    /// one token per line.
    pub fn append_streaming_transcript(&mut self, text: &[u8]) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let last = self.store.command.entries.last().map(|entry| {
            (
                entry.id(),
                matches!(
                    entry,
                    TranscriptEntry::RawBytes {
                        class: RawEntryClass::UnknownRaw,
                        inline_hidden: false,
                        ..
                    }
                ),
            )
        });
        if let Some((entry_id, true)) = last {
            if let Some(mut last) = self.store.command.entries.last_mut()
                && let TranscriptEntry::RawBytes { bytes, .. } = &mut *last
            {
                bytes.extend_from_slice(text);
            }
            self.write_transcript_bytes_from(text, true, entry_id);
            return entry_id;
        }
        self.write_transcript(text, true)
    }

    /// Writes classified raw bytes to retained entries and the compact cache.
    pub fn write_transcript_classified(&mut self, text: &[u8], record: bool, class: RawEntryClass) -> u32 {
        self.write_transcript_returning_entry_id_classified(text, record, class)
    }

    /// Writes classified bytes and returns the retained entry identity.
    ///
    /// Returns zero when the write is cache-only or empty.
    pub fn write_transcript_returning_entry_id_classified(
        &mut self,
        text: &[u8],
        record: bool,
        class: RawEntryClass,
    ) -> u32 {
        if text.is_empty() {
            return 0;
        }
        if !record {
            self.write_transcript_bytes(text, false);
            return 0;
        }

        self.forget_shimmer();
        let start_row = self.store.cursor_row;
        let start_col = self.store.cursor_col;
        let entry_id = self.store.write_recorded_transcript_classified_atomic(text, class);
        self.store.cursor_row = start_row;
        self.store.cursor_col = start_col;
        self.advance_cursor(text);
        entry_id
    }

    /// Rebuilds a poisoned paint cache from retained entries.
    pub fn reconstructive_paint(&mut self) {
        self.store.ensure_paint_reservation();
        self.store.rebuild_transcript_cache_from_entries();
        self.recompute_cursor_from_transcript();
        self.pending_scroll_compact = false;
        self.transcript_anchor_invalidation = Some("reconstructive_paint");
        self.viewport_clear_pending = true;
        self.request_transcript_paint(false, None);
        self.record_transcript_frame_invalidation(FrameInvalidationReason::DiagnosticWipe);
        self.store.reconciliation = Some((TranscriptSourceRewriteMode::Strict, "reconstructive_paint"));
    }

    fn forget_shimmer(&mut self) {
        self.shimmer_active = false;
        self.shimmer_is_overlay = false;
    }

    fn advance_cursor(&mut self, text: &[u8]) {
        let walk = walk_text(
            u32::from(self.store.cursor_row),
            self.store.cursor_col,
            text,
            self.layout.cols(),
        );
        self.store.cursor_col = u16::try_from(walk.end_col).unwrap_or(u16::MAX);
        self.store.cursor_row = u16::try_from(walk.end_row).unwrap_or(u16::MAX).min(self.layout.rows());
        if walk.end_row > u32::from(self.layout.content_bottom()) {
            self.store.cursor_row = self.layout.content_bottom();
        }
    }

    fn recompute_cursor_from_transcript(&mut self) {
        self.store.cursor_row = self.store.owned_top_row;
        self.store.cursor_col = 1;
        let transcript = self.store.transcript.clone();
        self.advance_cursor(&transcript);
    }

    fn request_transcript_paint(&mut self, content_changed: bool, dirty_entry_id: Option<u32>) {
        if content_changed {
            let request = dirty_entry_id.map_or(TranscriptPaintRequest::All, TranscriptPaintRequest::From);
            self.store.paint_request = merge_paint_requests(self.store.paint_request, request);
            return;
        }
        self.transcript_band_dirty = true;
    }

    fn record_transcript_frame_invalidation(&mut self, reason: FrameInvalidationReason) {
        if self.layout.rows() == 0 {
            return;
        }
        let top = if self.store.owned_top_row == 0 || self.store.owned_top_row > self.layout.rows() {
            1
        } else {
            self.store.owned_top_row
        };
        let _ = self.frame_invalidations.append(FrameInvalidationRange {
            reason,
            top,
            bottom: self.layout.rows(),
        });
    }
}

fn merge_paint_requests(current: TranscriptPaintRequest, incoming: TranscriptPaintRequest) -> TranscriptPaintRequest {
    match (current, incoming) {
        (TranscriptPaintRequest::All, _) | (_, TranscriptPaintRequest::All) => TranscriptPaintRequest::All,
        (TranscriptPaintRequest::From(lhs), TranscriptPaintRequest::From(rhs)) => {
            TranscriptPaintRequest::From(lhs.min(rhs))
        }
        (TranscriptPaintRequest::None, request) => request,
        (request, TranscriptPaintRequest::None) => request,
    }
}

#[cfg(test)]
mod tests;
