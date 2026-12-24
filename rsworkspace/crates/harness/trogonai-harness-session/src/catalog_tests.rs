use trogonai_harness_types::SessionId;

use super::*;

fn summary(id: &str, workspace_root: &str, title: &str, preview: Option<&str>) -> SessionSummary {
    let mut summary = SessionSummary::new(
        SessionId::new(id).expect("a well-formed session id"),
        UnixMillis::new(1),
        UnixMillis::new(2),
        4,
    );
    summary.workspace_root = WorkspaceRoot::new(workspace_root);
    summary.title = Some(title.to_owned());
    summary.preview = preview.map(str::to_owned);
    summary
}

fn listing() -> [SessionSummary; 2] {
    [
        summary("one", "/worktrees/alpha", "Fix renderer", Some("inspect footer state")),
        summary("two", "/worktrees/beta", "Review sessions", None),
    ]
}

#[test]
fn a_query_nobody_typed_leaves_every_session_on_screen() {
    assert_eq!(filtered_count(&listing(), ""), 2);
    assert_eq!(filtered_count(&listing(), "  \t\n"), 2);
}

#[test]
fn a_session_is_found_by_its_title_whatever_case_it_was_typed_in() {
    assert_eq!(filtered_count(&listing(), "RENDER"), 1);
}

#[test]
fn a_session_is_found_by_the_project_it_belongs_to() {
    let listing = listing();

    assert_eq!(
        summary_at(&listing, "beta", 0).map(|found| found.id.as_str()),
        Some("two")
    );
}

#[test]
fn a_session_is_found_by_what_was_said_in_it() {
    let listing = listing();

    assert_eq!(
        summary_at(&listing, "footer", 0).map(|found| found.id.as_str()),
        Some("one")
    );
}

#[test]
fn a_row_past_what_the_query_left_is_no_session_at_all() {
    let listing = listing();

    assert!(summary_at(&listing, "missing", 0).is_none());
    assert!(summary_at(&listing, "", 2).is_none());
}

#[test]
fn a_session_that_has_moved_is_shown_under_where_it_is_now() {
    let mut moved = summary("one", "/worktrees/alpha", "Fix renderer", None);
    moved.origin_workspace_root = WorkspaceRoot::new("/worktrees/origin");

    assert_eq!(workspace_path(&moved), "/worktrees/alpha");
}

#[test]
fn a_session_only_ever_seen_somewhere_else_is_shown_under_there() {
    let mut summary = SessionSummary::new(
        SessionId::new("one").expect("a well-formed session id"),
        UnixMillis::new(1),
        UnixMillis::new(2),
        0,
    );
    summary.origin_workspace_root = WorkspaceRoot::new("/worktrees/origin");

    assert_eq!(workspace_path(&summary), "/worktrees/origin");
}

#[test]
fn a_session_that_names_no_project_is_shown_as_belonging_nowhere() {
    let summary = SessionSummary::new(
        SessionId::new("one").expect("a well-formed session id"),
        UnixMillis::new(1),
        UnixMillis::new(2),
        0,
    );

    assert_eq!(workspace_path(&summary), UNKNOWN_WORKSPACE);
}

fn age_after(millis: i64) -> ActivityAge {
    ActivityAge::since(UnixMillis::new(1_000), UnixMillis::new(1_000 + millis))
}

#[test]
fn an_age_is_told_in_the_largest_unit_that_has_gone_by() {
    assert_eq!(age_after(0).label(), "just now");
    assert_eq!(age_after(3 * MS_PER_MINUTE).label(), "3m ago");
    assert_eq!(age_after(2 * MS_PER_HOUR).label(), "2h ago");
    assert_eq!(age_after(3 * MS_PER_DAY).label(), "3d ago");
}

#[test]
fn a_line_with_no_room_says_the_same_thing_in_fewer_letters() {
    assert_eq!(age_after(0).compact_label(), "now");
    assert_eq!(age_after(3 * MS_PER_MINUTE).compact_label(), "3m");
    assert_eq!(age_after(2 * MS_PER_HOUR).compact_label(), "2h");
    assert_eq!(age_after(3 * MS_PER_DAY).compact_label(), "3d");
}

#[test]
fn a_session_written_after_now_is_not_written_in_the_future() {
    assert_eq!(
        ActivityAge::since(UnixMillis::new(2_000), UnixMillis::new(1_000)),
        ActivityAge::JustNow
    );
}
