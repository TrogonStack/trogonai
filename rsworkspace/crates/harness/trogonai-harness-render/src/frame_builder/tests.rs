use std::future::Future;
use std::task::{Context, Poll, Waker};

use trogonai_harness_terminal::engine::{Cell, Color, Style};
use trogonai_harness_types::Layout;

use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::frame_scroll_plan::{FrameScrollCommit, merge};
use crate::frame_surface::OwnerWritePolicy;
use crate::frame_types::FrameRect;
use crate::paint_plan::{FooterReservationSource, FrameCursorTarget};
use crate::terminal_diff::FrameSinkWriteResult;
use crate::viewport_selection::ViewportSelection;

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = Box::pin(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[derive(Default)]
struct BuilderSink {
    bytes: Vec<u8>,
    fail: bool,
    write_calls: usize,
}

impl FrameSink for BuilderSink {
    fn write_frame(&mut self, _: &mut Metrics, bytes: &[u8]) -> FrameSinkWriteResult {
        self.write_calls += 1;
        if self.fail && self.write_calls == 1 {
            return FrameSinkWriteResult::Partial {
                accepted_bytes: 0,
                error: "test frame write failure".to_owned(),
            };
        }
        self.bytes.extend_from_slice(bytes);
        FrameSinkWriteResult::Complete
    }
}

struct TestShell {
    shadow: Option<Grid>,
    history_reset_uses_ris: bool,
    recorded_invalidations: FrameInvalidationSet,
    committed_frame_layout: CommittedLayoutSnapshot,
    sink: BuilderSink,
}

impl TestShell {
    fn new() -> Self {
        Self {
            shadow: Some(Grid::new(8, 4).expect("valid grid")),
            history_reset_uses_ris: false,
            recorded_invalidations: FrameInvalidationSet::empty(),
            committed_frame_layout: CommittedLayoutSnapshot::default(),
            sink: BuilderSink::default(),
        }
    }

    fn take_recorded_invalidations(&mut self) -> FrameInvalidationSet {
        std::mem::take(&mut self.recorded_invalidations)
    }
}

impl FrameShell for TestShell {
    fn frame_parts(&mut self) -> Option<FrameShellParts<'_>> {
        Some(FrameShellParts {
            shadow: self.shadow.as_mut()?,
            sink: &mut self.sink,
        })
    }

    fn committed_frame_layout(&self) -> CommittedLayoutSnapshot {
        self.committed_frame_layout
    }

    fn history_reset_uses_ris(&self) -> bool {
        self.history_reset_uses_ris
    }

    fn record_frame_invalidation(&mut self, range: FrameInvalidationRange) -> Result<(), FrameInvalidationError> {
        self.recorded_invalidations.append(range)
    }
}

struct PaintContext<'a> {
    text: &'a [u8],
    owner: CellOwner,
    row: u16,
}

impl SurfacePainter for PaintContext<'_> {
    fn paint(&mut self, surface: &mut FrameSurface) -> Result<(), FrameSurfaceError> {
        surface.write_ansi_band(self.row, 1, self.text, self.owner, OwnerWritePolicy::SameOwner)?;
        Ok(())
    }
}

fn test_scroll_plan(rows: u32) -> FrameScrollPlan {
    merge(4, 1, 0, rows)
}

fn test_plan() -> PaintPlan {
    PaintPlan {
        layout: Layout::from_geometry(4, 8, 2, 3, 3, 3, 4),
        viewport: ViewportSelection {
            top_row: 2,
            bottom_row: 2,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: 1,
            last_visible_row: 2,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        footer: FooterRows {
            top: 3,
            top_divider: 3,
            banner: 3,
            banner_active: false,
            banner_rows: 0,
            input_base: 3,
            picker_divider: 3,
            picker_start: 4,
            bottom_divider: 3,
            hint: 4,
            total_rows: 2,
            composer_top_chrome_rows: 1,
        },
        activity: ActivityPlacement::TransientRow {
            row: 1,
            row_count: 1,
            gap_above_rows: 0,
            footer_clearance_rows: 0,
            tool_row: None,
        },
        preserved_band: FrameBand::empty(CellOwner::PreservedShell),
        transcript_band: FrameBand {
            top: 2,
            bottom: 2,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand {
            top: 1,
            bottom: 1,
            owner: CellOwner::Activity,
        },
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 3,
            bottom: 4,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: false,
        cursor_target: Some(FrameCursorTarget {
            row: 3,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn resized_test_plan() -> PaintPlan {
    let mut plan = test_plan();
    plan.layout = Layout::from_geometry(6, 4, 4, 5, 5, 5, 6);
    plan.viewport.bottom_row = 4;
    plan.viewport.last_visible_row = 4;
    plan.footer = FooterRows {
        top: 5,
        top_divider: 5,
        banner: 5,
        banner_active: false,
        banner_rows: 0,
        input_base: 5,
        picker_divider: 5,
        picker_start: 6,
        bottom_divider: 5,
        hint: 6,
        total_rows: 2,
        composer_top_chrome_rows: 1,
    };
    plan.transcript_band.bottom = 4;
    plan.footer_band = FrameBand {
        top: 5,
        bottom: 6,
        owner: CellOwner::Footer,
    };
    plan.cursor_target = Some(FrameCursorTarget {
        row: 5,
        col: 1,
        visible: true,
    });
    plan
}

fn run(
    shell: &mut TestShell,
    metrics: &mut Metrics,
    options: BuildFrameOptions<'_>,
) -> Result<FrameCommitResult, FrameBuilderError> {
    block_on(build_and_flush_frame(shell, metrics, options))
}

fn committed_layout() -> CommittedLayoutSnapshot {
    CommittedLayoutSnapshot {
        layout_id: 1,
        owned_top: 1,
        owned_band: FrameRect { top: 1, bottom: 4 },
        body_area: FrameRect { top: 1, bottom: 2 },
        transcript_area: FrameRect { top: 1, bottom: 2 },
        footer_area: FrameRect { top: 3, bottom: 4 },
        terminal_rows: 4,
        terminal_cols: 8,
        ..CommittedLayoutSnapshot::default()
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[test]
fn frame_preparation_invalidations_preserve_owned_band_and_clean_flag_semantics() {
    let mut resize_plan = test_plan();
    invalidate_current_owned_band(&mut resize_plan, FrameInvalidationReason::Resize, None);
    assert!(!resize_plan.footer_clean_allowed);
    assert_eq!(
        resize_plan.invalidation.ranges(),
        [FrameInvalidationRange {
            reason: FrameInvalidationReason::Resize,
            top: 1,
            bottom: 4,
        }]
    );

    let mut matching_plan = test_plan();
    invalidate_owned_band_change(
        &mut matching_plan,
        FrameBand {
            top: 1,
            bottom: 4,
            owner: CellOwner::Transcript,
        },
        None,
    );
    assert!(matching_plan.footer_clean_allowed);
    assert!(matching_plan.invalidation.is_empty());

    let mut changed_plan = test_plan();
    invalidate_owned_band_change(
        &mut changed_plan,
        FrameBand {
            top: 2,
            bottom: 3,
            owner: CellOwner::Transcript,
        },
        None,
    );
    assert!(!changed_plan.footer_clean_allowed);
    assert_eq!(
        changed_plan.invalidation.ranges(),
        [FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 1,
            bottom: 4,
        }]
    );

    let mut empty_band_plan = test_plan();
    empty_band_plan.transcript_band = FrameBand::empty(CellOwner::Transcript);
    empty_band_plan.activity_band = FrameBand::empty(CellOwner::Activity);
    empty_band_plan.footer_band = FrameBand::empty(CellOwner::Footer);
    invalidate_current_owned_band(&mut empty_band_plan, FrameInvalidationReason::TerminalScroll, None);
    assert!(empty_band_plan.footer_clean_allowed);
    assert!(empty_band_plan.invalidation.is_empty());
}

#[test]
fn build_runs_body_footer_activity_painters_and_one_commit() {
    let mut shell = TestShell::new();
    let mut body = PaintContext {
        text: b"b",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"f",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut activity = PaintContext {
        text: b"a",
        owner: CellOwner::Activity,
        row: 1,
    };
    let mut counters = TraceCounters::default();
    let mut metrics = Metrics::default();
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);
    options.trace_counters = Some(&mut counters);

    let result = run(&mut shell, &mut metrics, options).expect("build frame");

    assert_eq!(result.shadow_state, ShadowCommitState::Committed);
    assert_eq!(counters.body_paints, 1);
    assert_eq!(counters.footer_paints, 1);
    assert_eq!(counters.activity_paints, 1);
    assert_eq!(counters.frame_commits, 1);
    let shadow = shell.shadow.as_ref().expect("shadow");
    assert_eq!(shadow.cell_at(1, 1).expect("activity").codepoint, 'a');
    assert_eq!(shadow.cell_at(2, 1).expect("body").codepoint, 'b');
    assert_eq!(shadow.cell_at(3, 1).expect("footer").codepoint, 'f');
}

#[test]
fn alignment_scroll_clears_prior_replaceable_rows_before_advancing_history() {
    let mut shell = TestShell::new();
    shell
        .shadow
        .as_mut()
        .expect("shadow")
        .feed(b"\x1b[1;1Hfirst\x1b[2;1Hsecond\x1b[3;1Hqueued\x1b[4;1Hfooter")
        .expect("feed");
    let mut body = PaintContext {
        text: b"next",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"new",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut activity = PaintContext {
        text: b"active",
        owner: CellOwner::Activity,
        row: 1,
    };
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(2));
    options.committed_layout = Some(committed_layout());
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert!(result.is_committed());
    let clear = find_bytes(&shell.sink.bytes, b"\x1b[3;1H\x1b[2K").expect("clear");
    let scroll = find_bytes(&shell.sink.bytes, b"\x1b[4;1H\n\n").expect("scroll");
    assert!(clear < scroll);
}

#[test]
fn resize_frame_defers_alignment_scroll_until_shadow_geometry_settles() {
    let mut shell = TestShell::new();
    shell
        .shadow
        .as_mut()
        .expect("shadow")
        .feed(b"\x1b[1;1Habcdefgh\x1b[2;1Hijklmnop\x1b[3;1Hqueued\x1b[4;1Hfooter")
        .expect("feed");
    let mut body = PaintContext {
        text: b"next",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"new",
        owner: CellOwner::Footer,
        row: 5,
    };
    let mut activity = PaintContext {
        text: b"busy",
        owner: CellOwner::Activity,
        row: 1,
    };
    let plan = resized_test_plan();
    let scroll_plan = merge(6, 1, 0, 2);
    let mut options = BuildFrameOptions::new(plan, scroll_plan);
    options.committed_layout = Some(committed_layout());
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);

    let resized = run(&mut shell, &mut Metrics::default(), options).expect("resized frame");
    assert!(resized.is_committed());
    assert_eq!(resized.terminal_scroll_rows_committed, 0);
    assert_eq!(resized.scroll_attribution.alignment_scroll_rows, 0);
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[6;1H\n").is_none());
    assert_eq!(
        resized.scroll_commit_receipt,
        Some(FrameScrollCommit {
            physical_terminal_scroll_rows: 0,
            planned_terminal_scroll_rows: 2,
            expected_terminal_scroll_rows: 2,
            accepted_terminal_scroll_rows: 0,
            unplanned_terminal_scroll_rows: 0,
            accepted_rows: crate::frame_scroll_plan::AcceptedScrollRows {
                preserved_release_rows: 0,
                inline_advance_rows: 0,
            },
        })
    );

    shell.committed_frame_layout = CommittedLayoutSnapshot::from_paint_plan(plan);
    shell.sink.bytes.clear();
    let mut options = BuildFrameOptions::new(plan, scroll_plan);
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);
    let settled = run(&mut shell, &mut Metrics::default(), options).expect("settled frame");
    assert!(settled.is_committed());
    assert_eq!(settled.terminal_scroll_rows_committed, 2);
    assert_eq!(settled.scroll_attribution.alignment_scroll_rows, 2);
    let clear = find_bytes(&shell.sink.bytes, b"\x1b[5;1H\x1b[2K").expect("clear");
    let scroll = find_bytes(&shell.sink.bytes, b"\x1b[6;1H\n\n").expect("scroll");
    assert!(clear < scroll);
    assert!(settled.scroll_commit_receipt.expect("receipt").complete());
}

#[test]
fn resize_frame_releases_preserved_rows_while_deferring_inline_scroll() {
    let mut shell = TestShell::new();
    shell
        .shadow
        .as_mut()
        .expect("shadow")
        .feed(b"\x1b[1;1Hshell-A\x1b[2;1Hshell-B\x1b[3;1Htranscript\x1b[4;1Hfooter")
        .expect("feed");
    let mut body = PaintContext {
        text: b"next",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"new",
        owner: CellOwner::Footer,
        row: 5,
    };
    let mut activity = PaintContext {
        text: b"busy",
        owner: CellOwner::Activity,
        row: 1,
    };
    let mut prior = committed_layout();
    prior.owned_top = 3;
    prior.owned_band = FrameRect { top: 3, bottom: 4 };
    prior.body_area = FrameRect { top: 3, bottom: 3 };
    prior.transcript_area = FrameRect { top: 3, bottom: 3 };
    prior.footer_area = FrameRect { top: 4, bottom: 4 };
    let mut options = BuildFrameOptions::new(resized_test_plan(), merge(6, 3, 2, 2));
    options.committed_layout = Some(prior);
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert!(result.is_committed());
    assert_eq!(result.terminal_scroll_rows_committed, 2);
    assert_eq!(result.scroll_attribution.alignment_scroll_rows, 2);
    let receipt = result.scroll_commit_receipt.expect("receipt");
    assert_eq!(receipt.planned_terminal_scroll_rows, 4);
    assert_eq!(receipt.accepted_rows.preserved_release_rows, 2);
    assert_eq!(receipt.accepted_rows.inline_advance_rows, 0);
    assert!(!receipt.complete());
}

#[test]
fn monochrome_frames_keep_emphasis_links_and_filter_owned_document_appends() {
    let mut shell = TestShell::new();
    let mut plan = test_plan();
    plan.synchronized_update = true;
    let mut body = PaintContext {
        text: b"\x1b[1;4;31;44m\x1b]8;;https://example.com\x1b\\B\x1b]8;;\x1b\\\x1b[0m",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut options = BuildFrameOptions::new(plan, test_scroll_plan(0));
    options.body_painter = Some(&mut body);
    options.presentation = FramePresentation::Monochrome;
    options.document_append.bytes = b"\x1b[31ma\x1b[0m\r\n".to_vec();
    options.document_append.start_row = 2;
    let result = run(&mut shell, &mut Metrics::default(), options).expect("monochrome frame");
    assert!(result.is_committed());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[31m").is_none());
    let shadow = shell.shadow.as_ref().expect("shadow");
    let cell = shadow.cell_at(2, 1).expect("body");
    assert_eq!(cell.codepoint, 'B');
    assert_eq!(cell.style.fg, Color::Default);
    assert_eq!(cell.style.bg, Color::Default);
    assert!(cell.style.flags.bold && cell.style.flags.underline);
    assert_eq!(
        shadow.hyperlink_url(cell.style.hyperlink_id),
        Some("https://example.com".as_bytes())
    );
    let mut observed = Grid::new(shadow.cols(), shadow.rows()).expect("observed grid");
    observed.feed(&shell.sink.bytes).expect("actual terminal bytes");
    let observed_cell = observed.cell_at(2, 1).expect("observed body");
    assert_eq!(observed_cell.style.fg, Color::Default);
    assert_eq!(observed_cell.style.bg, Color::Default);
    assert!(observed_cell.style.flags.bold && observed_cell.style.flags.underline);
}

#[test]
fn neutral_presentation_keeps_controls_without_style_or_hyperlink_opens() {
    let mut shell = TestShell::new();
    let mut plan = test_plan();
    plan.synchronized_update = true;
    let mut body = PaintContext {
        text: b"\x1b[31m\x1b]8;;https://example.com\x1b\\B\x1b]8;;\x1b\\\x1b[0m",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut options = BuildFrameOptions::new(plan, test_scroll_plan(0));
    options.body_painter = Some(&mut body);
    options.presentation = FramePresentation::Neutral;

    let result = run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert!(result.is_committed());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[?2026h").is_some());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[").is_some());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[31m").is_none());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b]8;").is_none());
    let cell = shell.shadow.as_ref().expect("shadow").cell_at(2, 1).expect("cell");
    assert_eq!(cell.codepoint, 'B');
    assert_eq!(cell.style, Style::default());
}

#[test]
fn retained_styled_hyperlink_body_appends_footer_namespace() {
    let mut shell = TestShell::new();
    let shadow = shell.shadow.as_mut().expect("shadow");
    shadow
        .feed(b"\x1b]8;;https://unused.example\x1b\\\x1b]8;;\x1b\\")
        .expect("feed");
    shadow
        .feed(b"\x1b[2;1H\x1b[31m\x1b]8;;https://body.example\x1b\\B\x1b]8;;\x1b\\\x1b[0m")
        .expect("feed");
    shadow.feed(b"\x1b[3;1H").expect("move cursor");
    let mut body = PaintContext {
        text: b"wrong",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"\x1b]8;;https://footer.example\x1b\\F\x1b]8;;\x1b\\",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut counters = TraceCounters::default();
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    options.transcript_body = TranscriptBodyDisposition::Retain(RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    });
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.trace_counters = Some(&mut counters);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert_eq!(result.shadow_state, ShadowCommitState::Committed);
    assert_eq!(counters.body_paints, 0);
    assert_eq!(counters.retained_transcript_changed_cells, 0);
    let shadow = shell.shadow.as_ref().expect("shadow");
    let body_cell = shadow.cell_at(2, 1).expect("body");
    assert_eq!(body_cell.codepoint, 'B');
    assert_eq!(body_cell.style.fg, Color::Indexed(1));
    assert_eq!(body_cell.style.hyperlink_id, 2);
    assert_eq!(shadow.hyperlink_url(1), Some(b"https://unused.example".as_slice()));
    assert_eq!(shadow.hyperlink_url(2), Some(b"https://body.example".as_slice()));
    assert_eq!(shadow.hyperlink_url(3), Some(b"https://footer.example".as_slice()));
    assert_eq!(shadow.cell_at(3, 1).expect("footer").style.hyperlink_id, 3);
}

#[test]
fn retained_combining_suffix_does_not_repaint_body() {
    let mut shell = TestShell::new();
    let shadow = shell.shadow.as_mut().expect("shadow");
    shadow.feed("\x1b[2;1He\u{0301}".as_bytes()).expect("feed");
    shadow.feed(b"\x1b[3;1H").expect("move cursor");
    let mut body = PaintContext {
        text: b"wrong",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b">",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut counters = TraceCounters::default();
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    options.transcript_body = TranscriptBodyDisposition::Retain(RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    });
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.trace_counters = Some(&mut counters);

    run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert_eq!(counters.body_paints, 0);
    assert_eq!(counters.retained_transcript_changed_cells, 0);
    let mut row = String::new();
    shell.shadow.as_ref().expect("shadow").row_text_trimmed(2, &mut row);
    assert_eq!(row, "e\u{0301}");
}

#[test]
fn retained_transcript_clips_active_full_repaint() {
    let mut shell = TestShell::new();
    let shadow = shell.shadow.as_mut().expect("shadow");
    shadow.feed(b"\x1b[2;1HB\x1b[3;1Hold").expect("feed");
    shadow.feed(b"\x1b[3;1H").expect("move cursor");
    let mut plan = test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 2,
            bottom: 4,
        })
        .expect("invalidation");
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 3,
            bottom: 4,
        })
        .expect("invalidation");
    plan.footer_clean_allowed = false;
    let mut body = PaintContext {
        text: b"wrong",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"f",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut counters = TraceCounters::default();
    let mut options = BuildFrameOptions::new(plan, test_scroll_plan(0));
    options.transcript_body = TranscriptBodyDisposition::Retain(RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    });
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.trace_counters = Some(&mut counters);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert!(result.full_repaint);
    assert_eq!(counters.body_paints, 0);
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[3;1H\x1b[2K").is_some());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[2;1H\x1b[2K").is_none());
    let shadow = shell.shadow.as_ref().expect("shadow");
    assert_eq!(shadow.cell_at(2, 1).expect("body").codepoint, 'B');
    assert_eq!(shadow.cell_at(3, 1).expect("footer").codepoint, 'f');
}

#[test]
fn active_transcript_rows_outside_retained_source_are_cleared() {
    let mut shell = TestShell::new();
    let shadow = shell.shadow.as_mut().expect("shadow");
    shadow.feed(b"\x1b[2;1HB\x1b[3;1Hstale\x1b[4;1Holdf").expect("feed");
    shadow.feed(b"\x1b[4;1H").expect("move cursor");
    let mut plan = test_plan();
    plan.layout = Layout::from_geometry(4, 8, 3, 4, 4, 4, 4);
    plan.activity = ActivityPlacement::None;
    plan.activity_band = FrameBand::empty(CellOwner::Activity);
    plan.transcript_band.bottom = 3;
    plan.viewport.bottom_row = 3;
    plan.viewport.last_visible_row = 2;
    plan.footer = FooterRows {
        top: 4,
        top_divider: 4,
        banner: 4,
        banner_active: false,
        banner_rows: 0,
        input_base: 4,
        picker_divider: 4,
        picker_start: 4,
        bottom_divider: 4,
        hint: 4,
        total_rows: 1,
        composer_top_chrome_rows: 1,
    };
    plan.footer_band = FrameBand {
        top: 4,
        bottom: 4,
        owner: CellOwner::Footer,
    };
    plan.cursor_target = Some(FrameCursorTarget {
        row: 4,
        col: 1,
        visible: true,
    });
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 3,
            bottom: 4,
        })
        .expect("invalidation");
    plan.footer_clean_allowed = false;
    let mut body = PaintContext {
        text: b"wrong",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"f",
        owner: CellOwner::Footer,
        row: 4,
    };
    let mut counters = TraceCounters::default();
    let mut options = BuildFrameOptions::new(plan, test_scroll_plan(0));
    options.transcript_body = TranscriptBodyDisposition::Retain(RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    });
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.trace_counters = Some(&mut counters);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    assert!(result.full_repaint);
    assert_eq!(counters.body_paints, 0);
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[2;1H\x1b[2K").is_none());
    assert!(find_bytes(&shell.sink.bytes, b"\x1b[3;1H\x1b[2K").is_some());
    let shadow = shell.shadow.as_ref().expect("shadow");
    assert_eq!(shadow.cell_at(2, 1).expect("body").codepoint, 'B');
    assert_eq!(shadow.cell_at(3, 1).expect("cleared").codepoint, ' ');
    assert_eq!(shadow.cell_at(4, 1).expect("footer").codepoint, 'f');
}

#[test]
fn invalid_retained_hyperlink_is_rejected_before_sink() {
    let mut shell = TestShell::new();
    let mut cells = vec![Cell::default(); 32];
    cells[8].style.hyperlink_id = 1;
    shell.shadow = Some(Grid::from_frame(8, 4, cells, Vec::new(), Vec::new(), Some((1, 1, true))).expect("grid"));
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    options.transcript_body = TranscriptBodyDisposition::Retain(RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    });

    assert!(matches!(
        run(&mut shell, &mut Metrics::default(), options),
        Err(FrameBuilderError::FrameSurface(
            FrameSurfaceError::MissingHyperlinkResource
        ))
    ));
    assert_eq!(shell.sink.write_calls, 0);
}

#[test]
fn painter_order_hyperlink_pools_are_compared_by_uri() {
    let mut shell = TestShell::new();
    let mut footer = PaintContext {
        text: b"\x1b]8;;https://footer.example\x1b\\F\x1b]8;;\x1b\\",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut activity = PaintContext {
        text: b"\x1b]8;;https://activity.example\x1b\\A\x1b]8;;\x1b\\",
        owner: CellOwner::Activity,
        row: 1,
    };
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);

    run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    let shadow = shell.shadow.as_ref().expect("shadow");
    let activity_id = shadow.cell_at(1, 1).expect("activity").style.hyperlink_id;
    let footer_id = shadow.cell_at(3, 1).expect("footer").style.hyperlink_id;
    assert_eq!(
        shadow.hyperlink_url(activity_id),
        Some(b"https://activity.example".as_slice())
    );
    assert_eq!(
        shadow.hyperlink_url(footer_id),
        Some(b"https://footer.example".as_slice())
    );
}

#[test]
fn retained_body_across_external_clear_is_rejected() {
    let mut shell = TestShell::new();
    let mut plan = test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 2,
            bottom: 2,
        })
        .expect("invalidation");
    let mut options = BuildFrameOptions::new(plan, test_scroll_plan(0));
    options.transcript_body = TranscriptBodyDisposition::Retain(RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    });

    assert!(matches!(
        run(&mut shell, &mut Metrics::default(), options),
        Err(FrameBuilderError::FrameRetention(
            FrameRetentionError::InvalidRetainedTranscriptBody
        ))
    ));
    assert_eq!(shell.sink.write_calls, 0);
}

#[test]
fn commit_recovery_invalidation_is_stored_by_value() {
    let mut shell = TestShell::new();
    shell.sink.fail = true;
    let mut body = PaintContext {
        text: b"b",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"f",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut options = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("frame result");
    assert_eq!(result.shadow_state, ShadowCommitState::TerminalPartialWrite);
    let pending = shell.take_recorded_invalidations();
    assert_eq!(pending.len, 1);
    assert_eq!(pending.ranges()[0].reason, FrameInvalidationReason::PartialWrite);
    assert!(shell.take_recorded_invalidations().is_empty());
}

#[test]
fn failed_sink_does_not_resize_authoritative_shadow() {
    let mut shell = TestShell::new();
    shell.sink.fail = true;
    let mut plan = test_plan();
    plan.layout = Layout::from_geometry(5, 8, 3, 4, 4, 4, 5);
    plan.viewport.bottom_row = 3;
    plan.viewport.last_visible_row = 3;
    plan.footer = FooterRows {
        top: 4,
        top_divider: 4,
        banner: 4,
        banner_active: false,
        banner_rows: 0,
        input_base: 4,
        picker_divider: 4,
        picker_start: 5,
        bottom_divider: 4,
        hint: 5,
        total_rows: 2,
        composer_top_chrome_rows: 1,
    };
    plan.footer_band = FrameBand {
        top: 4,
        bottom: 5,
        owner: CellOwner::Footer,
    };
    plan.cursor_target = Some(FrameCursorTarget {
        row: 4,
        col: 1,
        visible: true,
    });
    let mut body = PaintContext {
        text: b"b",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"f",
        owner: CellOwner::Footer,
        row: 4,
    };
    let mut options = BuildFrameOptions::new(plan, FrameScrollPlan::none(plan.layout.rows(), 1));
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);

    let result = run(&mut shell, &mut Metrics::default(), options).expect("frame result");
    assert_eq!(result.shadow_state, ShadowCommitState::TerminalPartialWrite);
    let shadow = shell.shadow.as_ref().expect("shadow");
    assert_eq!(shadow.cols(), 8);
    assert_eq!(shadow.rows(), 4);
}

#[test]
fn caller_selected_layout_clears_stale_rows_without_replacing_shell_snapshot() {
    let mut shell = TestShell::new();
    let mut tail = PaintContext {
        text: b"z",
        owner: CellOwner::Footer,
        row: 4,
    };
    let mut first = BuildFrameOptions::new(test_plan(), test_scroll_plan(0));
    first.footer_painter = Some(&mut tail);
    run(&mut shell, &mut Metrics::default(), first).expect("first frame");
    assert_eq!(
        shell
            .shadow
            .as_ref()
            .expect("shadow")
            .cell_at(4, 1)
            .expect("tail")
            .codepoint,
        'z'
    );
    shell.committed_frame_layout = CommittedLayoutSnapshot {
        layout_id: 2,
        owned_top: 1,
        owned_band: FrameRect { top: 1, bottom: 3 },
        terminal_rows: 4,
        terminal_cols: 8,
        ..CommittedLayoutSnapshot::default()
    };
    let alternate = CommittedLayoutSnapshot {
        layout_id: 1,
        owned_top: 1,
        owned_band: FrameRect { top: 1, bottom: 4 },
        terminal_rows: 4,
        terminal_cols: 8,
        ..CommittedLayoutSnapshot::default()
    };
    let mut shorter = test_plan();
    shorter.footer.hint = 3;
    shorter.footer.total_rows = 1;
    shorter.footer_band.bottom = 3;
    let mut footer = PaintContext {
        text: b"f",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut options = BuildFrameOptions::new(shorter, test_scroll_plan(0));
    options.committed_layout = Some(alternate);
    options.footer_painter = Some(&mut footer);

    run(&mut shell, &mut Metrics::default(), options).expect("short frame");
    let shadow = shell.shadow.as_ref().expect("shadow");
    assert_eq!(shadow.cell_at(3, 1).expect("footer").codepoint, 'f');
    assert_eq!(shadow.cell_at(4, 1).expect("cleared").codepoint, ' ');
    assert_eq!(shell.committed_frame_layout.layout_id, 2);
}

#[test]
fn committed_footer_is_cleared_before_alignment_scroll() {
    let mut shell = TestShell::new();
    shell
        .shadow
        .as_mut()
        .expect("shadow")
        .feed(b"\x1b[1;1Hactivity\x1b[2;1Hbody\x1b[3;1Hdraft\x1b[4;1Hhint")
        .expect("feed");
    let plan = test_plan();
    let mut body = PaintContext {
        text: b"next",
        owner: CellOwner::Transcript,
        row: 2,
    };
    let mut footer = PaintContext {
        text: b"ready",
        owner: CellOwner::Footer,
        row: 3,
    };
    let mut activity = PaintContext {
        text: b"wait",
        owner: CellOwner::Activity,
        row: 1,
    };
    let mut options = BuildFrameOptions::new(plan, test_scroll_plan(1));
    options.committed_layout = Some(CommittedLayoutSnapshot::from_paint_plan(plan));
    options.body_painter = Some(&mut body);
    options.footer_painter = Some(&mut footer);
    options.activity_painter = Some(&mut activity);

    run(&mut shell, &mut Metrics::default(), options).expect("build frame");
    let clear = find_bytes(&shell.sink.bytes, b"\x1b[3;1H\x1b[2K").expect("clear");
    let scroll = find_bytes(&shell.sink.bytes, b"\x1b[4;1H\n").expect("scroll");
    assert!(clear < scroll);
}
