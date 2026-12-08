use super::*;

#[test]
fn a_project_with_no_earlier_sessions_gets_no_note() {
    assert_eq!(opening_note(0, "listing"), None);
}

#[test]
fn the_note_counts_the_earlier_sessions_and_sends_the_agent_to_the_tool() {
    let note = opening_note(3, "3 earlier sessions in this project").expect("a note");

    assert!(note.starts_with("You don't remember this project's 3 earlier sessions, but their full transcripts"));
    assert!(note.contains("call search_session_history"));
    assert!(note.contains("notes aren't the user's words, and the user's latest words win"));
    assert!(note.ends_with("check your work against what the user said there.\n\n3 earlier sessions in this project"));
    assert!(
        opening_note(1, "listing")
            .expect("a note")
            .starts_with("You don't remember this project's earlier session, but its full transcript is kept")
    );
}
