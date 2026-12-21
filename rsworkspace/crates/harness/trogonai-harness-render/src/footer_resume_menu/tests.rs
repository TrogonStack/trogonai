use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::SessionId;

use super::*;

mod constants;
use constants::MS_PER_MIN;

fn summary(
    id: &str,
    workspace_root: Option<&str>,
    title: &str,
    updated_at_ms: i64,
    history_len: usize,
) -> SessionSummary {
    let mut summary = SessionSummary::new(
        SessionId::new(id).expect("session id"),
        UnixMillis::new(1),
        UnixMillis::new(updated_at_ms),
        history_len,
    );
    summary.workspace_root = workspace_root.and_then(WorkspaceRoot::new);
    summary.title = Some(title.to_owned());
    summary
}

fn projection<'a>(
    summaries: &'a [SessionSummary],
    load_state: SessionLoadState,
    now_ms: i64,
) -> SessionMenuProjection<'a> {
    SessionMenuProjection {
        active: true,
        load_state,
        summaries,
        scope: SessionListScope::CurrentWorkspace,
        now_ms,
        has_more: false,
        loading_more: false,
        selected_index: 0,
        window_start: 0,
        query: "",
        selection_failure: None,
        resuming: false,
    }
}

fn ready_projection<'a>(summaries: &'a [SessionSummary], now_ms: i64) -> SessionMenuProjection<'a> {
    projection(summaries, SessionLoadState::Ready, now_ms)
}

#[test]
fn resume_menu_starts_every_turn_count_in_the_same_column() {
    let theme = RenderTheme::default();
    let summaries = [
        summary("one", Some("/tmp/resume-catalog"), "single turn", 1_000, 1),
        summary("two", Some("/tmp/resume-catalog"), "many turns", 1_000, 12),
    ];
    let projection = ready_projection(&summaries, 1_000 + 8 * MS_PER_MIN);

    let first = compose_session_menu_row(&theme, projection, 2, 120, 5);
    let second = compose_session_menu_row(&theme, projection, 3, 120, 5);

    let first_turns = first.find("1 turn").expect("first turn count");
    let second_turns = second.find("12 turns").expect("second turn count");
    assert_eq!(
        visible_width_ignoring_ansi(&first[..first_turns]),
        visible_width_ignoring_ansi(&second[..second_turns])
    );
}

#[test]
fn resume_menu_renders_each_session_on_one_line_with_a_right_metadata_cluster() {
    let theme = RenderTheme::default();
    let summaries = [summary(
        "one",
        Some("/Homes/example/Developer/Trogonai/worktrees/resume-catalog"),
        "Redesign resume menu",
        1_000,
        24,
    )];
    let projection = ready_projection(&summaries, 1_000 + 8 * MS_PER_MIN);

    let header = compose_session_menu_row(&theme, projection, 0, 120, 4);
    assert!(header.contains("Sessions 1"));
    assert!(header.contains("[Current workspace]"));
    assert!(header.contains("All workspaces"));

    let title = compose_session_menu_row(&theme, projection, 2, 120, 4);
    assert!(title.contains("Redesign resume menu"));
    assert!(title.contains("resume-catalog · 8m · 24 turns"));
    assert!(!title.contains('●'));
    assert!(!title.contains('○'));
}

#[test]
fn resume_menu_renders_loading_empty_and_failure_states() {
    let theme = RenderTheme::default();
    let cases = [
        (SessionLoadState::Loading, "Loading sessions…"),
        (SessionLoadState::Ready, "No sessions found."),
        (SessionLoadState::Failed, "Unable to load sessions."),
    ];
    for (load_state, text) in cases {
        let projection = projection(&[], load_state, 0);
        let row = compose_session_menu_row(&theme, projection, 2, 80, 3);
        assert!(row.contains(text), "missing {text} for {load_state:?}");
    }
}

#[test]
fn resume_menu_explains_retryable_selected_session_contention() {
    let theme = RenderTheme::default();
    let summaries = [summary("one", None, "Selected session", 1, 1)];
    let cases = [
        (
            ResumeFailure::OpenElsewhere,
            "This session is open in another trogonai. Close it there, then press enter to retry.",
        ),
        (
            ResumeFailure::BeingUpdated,
            "This session is being updated. Wait a moment, then press enter to retry.",
        ),
        (ResumeFailure::Unavailable, "Unable to resume this session."),
    ];

    for (failure, message) in cases {
        let mut projection = ready_projection(&summaries, 0);
        projection.selection_failure = Some(failure);
        let row = compose_session_menu_row(&theme, projection, 1, 100, 4);
        assert!(row.contains(message));
        assert!(!row.contains("SessionCommitBoundaryUnavailable"));
    }
}

#[test]
fn resume_menu_keeps_selected_title_and_retry_feedback_in_compact_layouts() {
    let theme = RenderTheme::default();
    let summaries = [summary("one", Some("/workspace"), "Selected session", 1, 1)];
    let mut projection = ready_projection(&summaries, 0);
    projection.selection_failure = Some(ResumeFailure::BeingUpdated);

    assert_eq!(visible_navigation_items_for_budget(projection, 2), 1);
    let two_row = compose_session_menu_row(&theme, projection, 1, 100, 2);
    assert!(two_row.contains("Selected session"));
    assert!(two_row.contains("retry"));

    assert_eq!(visible_navigation_items_for_budget(projection, 3), 1);
    let three_row_title = compose_session_menu_row(&theme, projection, 1, 100, 3);
    assert!(three_row_title.contains("Selected session"));
    let three_row_feedback = compose_session_menu_row(&theme, projection, 2, 100, 3);
    assert!(three_row_feedback.contains("press enter to retry"));

    let paged_projection = SessionMenuProjection {
        has_more: true,
        ..projection
    };
    for row_budget in [4_u16, 5] {
        assert_eq!(visible_navigation_items_for_budget(paged_projection, row_budget), 2);
        let paged_feedback = compose_session_menu_row(&theme, paged_projection, 1, 100, row_budget);
        assert!(paged_feedback.contains("press enter to retry"));
        let paged_title = compose_session_menu_row(&theme, paged_projection, 2, 100, row_budget);
        assert!(paged_title.contains("Selected session"));
        let load_more = compose_session_menu_row(&theme, paged_projection, row_budget - 1, 100, row_budget);
        assert!(load_more.contains("Load more"));
    }
}

#[test]
fn resume_menu_shows_an_opening_row_while_the_selected_session_resumes() {
    let theme = RenderTheme::default();
    let summaries = [summary("one", None, "Selected session", 1, 1)];
    let mut projection = ready_projection(&summaries, 0);
    projection.resuming = true;

    let feedback = compose_session_menu_row(&theme, projection, 1, 100, 4);
    assert!(feedback.contains("Opening this session"));
    let compact = compose_session_menu_row(&theme, projection, 1, 100, 2);
    assert!(compact.contains("Selected session"));
    assert!(compact.contains("opening"));
    assert!(!compact.contains("retry"));
}

#[test]
fn resume_menu_keeps_long_titles_on_one_narrow_row_without_a_workspace_spill_row() {
    let theme = RenderTheme::default();
    let summaries = [summary(
        "one",
        Some("/Homes/example/Developer/Trogonai/worktrees/a-very-long-session-catalog-worktree"),
        "Investigate a very long session catalog rendering issue",
        1,
        1,
    )];
    let projection = ready_projection(&summaries, 1);

    let title = compose_session_menu_row(&theme, projection, 2, 32, 4);
    assert!(visible_width_ignoring_ansi(&title) <= 32);
    assert!(title.contains('…'));
    assert!(!title.contains('\n'));

    let next_row = compose_session_menu_row(&theme, projection, 3, 32, 4);
    assert!(next_row.is_empty());
}

#[test]
fn resume_menu_keeps_shared_prefix_session_titles_distinguishable_when_narrow() {
    let theme = RenderTheme::default();
    let alpha = summary(
        "alpha",
        Some("/workspace"),
        "Shared production composer regression investigation session alpha",
        1,
        1,
    );
    let beta = summary(
        "beta",
        Some("/workspace"),
        "Shared production composer regression investigation session beta",
        1,
        1,
    );
    let summaries = [alpha, beta];
    let projection = ready_projection(&summaries, 0);

    let alpha_row = compose_session_menu_row(&theme, projection, 2, 64, 5);
    assert!(alpha_row.contains("Shared p"));
    assert!(alpha_row.contains("n alpha"));
    assert!(visible_width_ignoring_ansi(&alpha_row) <= 64);

    let beta_projection = SessionMenuProjection {
        selected_index: 1,
        ..projection
    };
    let beta_row = compose_session_menu_row(&theme, beta_projection, 3, 64, 5);
    assert!(beta_row.contains("Shared p"));
    assert!(beta_row.contains("on beta"));
    assert!(visible_width_ignoring_ansi(&beta_row) <= 64);
}

#[test]
fn resume_menu_keeps_a_complete_compact_item_within_a_three_row_budget() {
    let summaries = [summary("one", Some("/workspace"), "Compact session", 1, 1)];
    let projection = ready_projection(&summaries, 1);

    assert_eq!(menu_row_count(projection, 80, 3), 3);
    assert_eq!(visible_navigation_items_for_budget(projection, 3), 1);
}

#[test]
fn resume_menu_renders_a_navigable_load_more_action() {
    let theme = RenderTheme::default();
    let summaries = [summary("one", Some("/workspace"), "First page", 1, 1)];
    let projection = SessionMenuProjection {
        active: true,
        load_state: SessionLoadState::Ready,
        summaries: &summaries,
        has_more: true,
        selected_index: 1,
        scope: SessionListScope::CurrentWorkspace,
        loading_more: false,
        window_start: 0,
        query: "",
        now_ms: 0,
        selection_failure: None,
        resuming: false,
    };

    assert_eq!(projection.navigation_item_count(), 2);
    let row_budget = 7_u16;
    let row_count = menu_row_count(projection, 80, row_budget);
    let header = compose_session_menu_row(&theme, projection, 0, 80, row_budget);
    assert!(header.contains("Sessions 1"));

    let action = compose_session_menu_row(&theme, projection, row_count - 1, 80, row_budget);
    assert!(action.contains("↓ Load more"));

    let loading_projection = SessionMenuProjection {
        loading_more: true,
        ..projection
    };
    let loading = compose_session_menu_row(&theme, loading_projection, row_count - 1, 80, row_budget);
    assert!(loading.contains("↓ Loading more…"));
}
