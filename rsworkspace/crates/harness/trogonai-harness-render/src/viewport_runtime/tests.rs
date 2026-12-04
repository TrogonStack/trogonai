use super::*;
use crate::paint_plan::FrameInvalidationSet;
use crate::transcript_blocks::{AssistantTurnSegments, RawEntryClass};
use trogonai_harness_types::NoticeTone;

struct TestHost {
    state: ViewportRuntimeState,
    entries: Vec<TranscriptEntry>,
    transcript: Vec<u8>,
    invalidations: FrameInvalidationSet,
    anchor_invalidations: usize,
    paint_requests: usize,
}

impl TestHost {
    fn new(layout: Layout) -> Self {
        Self {
            state: ViewportRuntimeState::new(layout),
            entries: Vec::new(),
            transcript: Vec::new(),
            invalidations: FrameInvalidationSet::empty(),
            anchor_invalidations: 0,
            paint_requests: 0,
        }
    }
}

impl ViewportRuntimeHost for TestHost {
    fn viewport_runtime_state(&self) -> &ViewportRuntimeState {
        &self.state
    }

    fn viewport_runtime_state_mut(&mut self) -> &mut ViewportRuntimeState {
        &mut self.state
    }

    fn transcript_entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.transcript
    }

    fn transcript_styles(&self) -> Styles<'_> {
        Styles::default()
    }

    fn invalidate_transcript_anchor(&mut self, _reason: &'static str) {
        self.anchor_invalidations += 1;
    }

    fn request_transcript_paint(&mut self) {
        self.paint_requests += 1;
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.invalidations.append(range)
    }
}

fn layout() -> Layout {
    Layout::from_geometry(24, 80, 20, 21, 22, 23, 24)
}

fn raw(id: u32, bytes: &[u8], class: RawEntryClass) -> TranscriptEntry {
    TranscriptEntry::RawBytes {
        id,
        created_at_ms: 0,
        inline_hidden: false,
        bytes: bytes.to_vec(),
        class,
        lifecycle_pinned: false,
    }
}

#[test]
fn footer_top_row_uses_committed_reserved_base_rows_when_present() {
    let mut state = ViewportRuntimeState::new(layout());
    state.cursor_row = 100;
    state.footer_reserved_base_rows = 2;
    assert_eq!(footer_top_row_for_extra(&state, 0), 22);

    state.footer_reserved_base_rows = 3;
    assert_eq!(footer_top_row_for_extra(&state, 0), 21);
}

#[test]
fn initialization_clamps_to_the_reserved_frame_and_requests_repaint() {
    let mut host = TestHost::new(layout());
    init_viewport_with_reserved_rows(&mut host, 45, 11);

    assert_eq!(host.state.viewport_top_row, 10);
    assert_eq!(host.state.owned_top_row, 10);
    assert_eq!(host.state.cursor_row, 10);
    assert_eq!(host.state.min_visible_viewport_rows, 11);
    assert_eq!(host.anchor_invalidations, 1);
    assert_eq!(host.paint_requests, 1);
    assert_eq!(
        host.invalidations.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::ViewportReanchor,
            top: 10,
            bottom: 24,
        }]
    );
}

#[test]
fn reserving_visible_rows_reanchors_only_when_the_viewport_is_too_low() {
    let mut host = TestHost::new(layout());
    host.state.owned_top_row = 2;
    host.state.viewport_top_row = 18;
    reserve_visible_viewport_rows(&mut host, 11);

    assert_eq!(host.state.viewport_top_row, 10);
    assert_eq!(host.state.reflow_clear_guard_rows, 1);
    assert!(host.state.viewport_clear_pending);
    assert_eq!(host.invalidations.ranges()[0].top, 10);
}

#[test]
fn reanchoring_restores_owned_top_and_counts_a_full_redraw() {
    let mut host = TestHost::new(layout());
    host.state.owned_top_row = 7;
    host.state.viewport_top_row = 14;
    host.state.cursor_row = 14;
    host.state.cursor_col = 8;
    host.state.pending_scroll_compact = true;
    let mut metrics = Metrics::default();

    reanchor_top(&mut host, &mut metrics);

    assert_eq!(metrics.full_redraws(), 1);
    assert_eq!(host.state.viewport_top_row, 7);
    assert_eq!(host.state.cursor_row, 7);
    assert_eq!(host.state.cursor_col, 1);
    assert!(!host.state.pending_scroll_compact);
}

#[test]
fn entry_identity_maps_through_the_last_viewport_selection() {
    let mut host = TestHost::new(layout());
    host.entries = vec![raw(9, b"first", RawEntryClass::ToolStatus)];
    host.transcript = b"first".to_vec();
    host.state.last_viewport_selection = Some(ViewportSelection {
        top_row: 4,
        bottom_row: 20,
        start_line: 0,
        partial_skip_rows: 0,
        line_count: 1,
        last_visible_row: 4,
        last_visible_row_blank: false,
        tail_kind: Some(TranscriptBlockKind::ToolStatus),
        replaceable_start_row: 4,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    });

    assert_eq!(row_for_entry_id(&host, 9), Some(4));
    assert_eq!(row_for_entry_id(&host, 10), None);
}

#[test]
fn transient_gap_skips_empty_and_compact_hidden_entries() {
    let entries = [
        raw(1, b"status", RawEntryClass::ToolStatus),
        TranscriptEntry::AssistantTurn {
            inline_hidden: false,
            id: 2,
            created_at_ms: 0,
            segments: AssistantTurnSegments::default(),
        },
        TranscriptEntry::SemanticNotice {
            inline_hidden: false,
            id: 3,
            created_at_ms: 0,
            topic: "context".to_owned(),
            tone: NoticeTone::Information,
            body: "hidden".to_owned(),
            visibility: trogonai_harness_types::NoticeVisibility::FullOnly,
            pending_replacement: false,
        },
    ];

    assert_eq!(transient_assistant_gap_rows(&entries), 1);
}

#[test]
fn footer_gap_and_preserved_reservation_follow_the_visible_tail() {
    let entries = [raw(1, b"status", RawEntryClass::ToolStatus)];
    let mut state = ViewportRuntimeState::new(layout());
    state.last_visible_transcript_last_row = 20;
    state.last_visible_transcript_tail_kind = Some(TranscriptBlockKind::ToolStatus);
    state.last_paint_bottom_reserved_rows = 2;
    state.cursor_row = 20;
    state.footer_reserved_base_rows = 3;

    assert!(!needs_idle_footer_bottom_reservation(&state));
    assert_eq!(idle_footer_gap_offset(&state), 1);
    assert_eq!(banner_footer_gap_offset(&state), 1);
    assert_eq!(preserved_bottom_reservation_rows(&state, &entries), 2);

    state.pending_scroll_compact = true;
    assert_eq!(preserved_bottom_reservation_rows(&state, &entries), 0);
}
