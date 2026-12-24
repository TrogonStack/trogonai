use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use super::*;
use crate::fixture::{Collected, active_session, server_state_writing};

fn reviewing_handles() -> PromptHandles<trogonai_harness_host::memory::OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    let mut handles = state.prompt_handles().expect("a session to run in");
    handles.workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new(std::env::temp_dir()).expect("a workspace"));
    handles.connection.borrow_mut().project_notes = true;
    handles.connection.borrow_mut().notes_review = true;
    handles
}

fn answer_one_turn(handles: &PromptHandles<trogonai_harness_host::memory::OfflineTransport>) {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("question"), "answer")));
    handles.session.runtime.borrow_mut().append_history_entry(turn);
}

#[test]
fn a_new_session_reads_the_earlier_ones_for_its_notes_review() {
    assert!(wanted(&reviewing_handles()));
}

#[test]
fn a_session_with_turns_reads_no_earlier_ones_only_for_a_review_it_will_not_run() {
    let handles = reviewing_handles();
    answer_one_turn(&handles);

    assert!(!wanted(&handles));

    handles.connection.borrow_mut().session_history = true;
    assert!(wanted(&handles), "searching them still needs them");
}
