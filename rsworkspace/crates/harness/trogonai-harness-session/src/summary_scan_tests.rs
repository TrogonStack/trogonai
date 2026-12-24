use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ModelId, SessionId, UnixMillis};

use crate::durable_state::{DurableHistory, DurableSessionPreferences};

use super::*;

fn summary(id: u8, root: Option<&str>) -> SessionSummary {
    let mut summary = SessionSummary::new(
        SessionId::new(format!("session-{id}")).expect("a session id spelled this way is one"),
        UnixMillis::new(1),
        UnixMillis::new(1),
        1,
    );
    summary.workspace_root = root.map(|raw| WorkspaceRoot::new(raw).expect("an absolute path names a workspace root"));
    summary
}

fn root(raw: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(raw).expect("an absolute path names a workspace root")
}

#[test]
fn a_listing_about_one_project_keeps_only_that_project() {
    let mut summaries = vec![
        summary(1, Some("/work/one")),
        summary(2, Some("/work/two")),
        summary(3, Some("/work/one")),
    ];
    retain_workspace(&mut summaries, &root("/work/one"));
    let kept: Vec<&str> = summaries.iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(kept, ["session-1", "session-3"]);
}

#[test]
fn a_session_that_names_no_project_is_in_no_project_listing() {
    let mut summaries = vec![summary(1, None), summary(2, Some("/work/one"))];
    retain_workspace(&mut summaries, &root("/work/one"));
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id.as_str(), "session-2");
}

#[test]
fn a_session_nobody_has_said_anything_in_needs_no_title() {
    let mut empty = summary(1, None);
    empty.history_len = 0;
    assert!(!empty.needs_display_metadata());
    assert!(!any_missing_display_metadata(&[empty]));
}

#[test]
fn a_session_with_turns_and_no_metadata_needs_a_title() {
    let spoken = summary(1, None);
    assert!(spoken.needs_display_metadata());
    assert!(any_missing_display_metadata(&[spoken]));
}

#[test]
fn metadata_written_without_a_title_still_needs_a_title() {
    let mut written = summary(1, None);
    written.display_metadata_present = true;
    assert!(written.needs_display_metadata());

    written.title = Some("a name".to_owned());
    assert!(!written.needs_display_metadata());
    assert!(!any_missing_display_metadata(&[written]));
}

#[test]
fn a_session_nobody_has_spoken_in_does_not_become_the_latest_one() {
    let mut state = DurableSessionState::new(
        SessionId::new("session-1").expect("a session id spelled this way is one"),
        root("/work/one"),
        UnixMillis::new(1),
        DurableSessionPreferences::new(ModelId::new("a-model").expect("a model id spelled this way is one")),
    );
    assert_eq!(initial_index_effect(&state), InitialIndexEffect::Preserve);

    state.history = DurableHistory::new(vec![AssistantHistoryTurn::new(UserTurn::new("hello"), "hi").into()]);
    assert_eq!(initial_index_effect(&state), InitialIndexEffect::Maintain);
}
