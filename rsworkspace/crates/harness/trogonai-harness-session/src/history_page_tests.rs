use trogonai_harness_types::ModelId;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn cursor() -> HistoryPageCursor {
    HistoryPageCursor {
        session_id: SessionId::new("s1").expect("a session name"),
        history_len: 40,
        revision_ms: UnixMillis::new(1700),
        prefix_digest: [0xab; DIGEST_BYTES],
        start: 30,
    }
}

fn conversation_cursor() -> ConversationHistoryPageCursor {
    ConversationHistoryPageCursor {
        session_id: SessionId::new("s1").expect("a session name"),
        history_len: 40,
        start: 30,
    }
}

#[test]
fn a_checkpoint_scoped_cursor_reads_back_as_the_cursor_that_was_written() {
    let written = conversation_cursor().to_string();
    assert_eq!(
        ConversationHistoryPageCursor::parse(&written),
        Ok(conversation_cursor())
    );
}

#[test]
fn a_checkpoint_scoped_cursor_spelled_any_other_way_is_not_that_cursor() {
    for raw in ["", "v2:s1:40:30", "v3:s1:40:30:0", "v3:../s1:40:30"] {
        assert_eq!(
            ConversationHistoryPageCursor::parse(raw),
            Err(LoadHistoryPageError::InvalidHistoryPageCursor),
            "{raw:?} is not a checkpoint-scoped cursor"
        );
    }
}

#[test]
fn the_last_compaction_checkpoint_is_the_latest_one_in_history() {
    let turns = [
        turn("one"),
        CompactedSummaryHistoryTurn::new("first", 1, 1).into(),
        turn("two"),
        CompactedSummaryHistoryTurn::new("second", 2, 1).into(),
        turn("three"),
    ];
    assert_eq!(latest_checkpoint_history_index(&turns), 3);
}

#[test]
fn a_history_with_no_compaction_checkpoint_starts_at_the_first_turn() {
    assert_eq!(latest_checkpoint_history_index(&[turn("one"), turn("two")]), 0);
}

#[test]
fn a_cursor_reads_back_as_the_cursor_that_was_written() {
    let written = cursor().to_string();
    assert_eq!(HistoryPageCursor::parse(&written), Ok(cursor()));
}

#[test]
fn a_cursor_spelled_any_other_way_is_not_that_cursor() {
    for raw in [
        "",
        "v1:s1:40:1700:abababababababababababababababababababababababababababababababab:30",
        "v2:s1:040:1700:abababababababababababababababababababababababababababababababab:30",
        "v2:s1:40:1700:ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB:30",
        "v2:s1:40:1700:abab:30",
        "v2:s1:40:1700:abababababababababababababababababababababababababababababababab:30:0",
        "v2:s1:40:-1:abababababababababababababababababababababababababababababababab:30",
        "v2:../s1:40:1700:abababababababababababababababababababababababababababababababab:30",
    ] {
        assert_eq!(
            HistoryPageCursor::parse(raw),
            Err(LoadHistoryPageError::InvalidHistoryPageCursor),
            "{raw:?} is not a cursor"
        );
    }
}

#[test]
fn a_page_that_begins_past_the_history_it_names_is_not_a_cursor() {
    let mut past = cursor();
    past.start = past.history_len + 1;
    assert_eq!(
        HistoryPageCursor::parse(&past.to_string()),
        Err(LoadHistoryPageError::InvalidHistoryPageCursor)
    );
}

#[test]
fn a_page_is_the_last_turns_before_where_it_ends() {
    assert_eq!(
        select_history_page_window(40, 30, 10),
        HistoryPageWindow { start: 20, end: 30 }
    );
}

#[test]
fn a_page_wanting_more_turns_than_stand_before_it_begins_at_the_first() {
    assert_eq!(
        select_history_page_window(40, 3, 10),
        HistoryPageWindow { start: 0, end: 3 }
    );
}

fn turn(prompt: &str) -> HistoryTurn {
    AssistantHistoryTurn::new(UserTurn::new(prompt), "done").into()
}

#[test]
fn the_same_turns_digest_the_same_way() {
    let turns = [turn("one"), turn("two")];
    assert_eq!(
        history_prefix_digest(&turns).expect("valid turns"),
        history_prefix_digest(&turns).expect("valid turns")
    );
}

#[test]
fn a_turn_added_before_a_page_changes_what_stands_before_it() {
    let before = history_prefix_digest(&[turn("one")]).expect("valid turns");
    let after = history_prefix_digest(&[turn("one"), turn("two")]).expect("valid turns");
    assert_ne!(before, after);
}

#[test]
fn turns_run_together_are_not_the_same_as_the_turns_themselves() {
    assert_ne!(
        history_prefix_digest(&[turn("one"), turn("two")]).expect("valid turns"),
        history_prefix_digest(&[turn("onetwo")]).expect("valid turns")
    );
}

#[test]
fn history_page_digest_rejects_invalid_review_feedback() {
    let call = ToolCallId::new("review").expect("a call id");
    let tool = ToolName::new("shell").expect("a tool name");
    let invalid = PersistedToolResult::new(call.clone(), tool.clone(), PersistedToolStatus::Success, "held")
        .with_review_feedback(true);
    let mut turns = [AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("inspect"),
        assistant: "held".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![ToolExecutionStep {
                tool_calls: vec![trogonai_harness_types::ToolCall::local(call, tool, "{}".to_owned())],
                tool_results: vec![invalid.clone()],
                ..ToolExecutionStep::default()
            }],
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }
    .into()];
    assert_eq!(history_prefix_digest(&turns), Err(SessionFormatError::Malformed));
    if let HistoryTurn::Assistant(assistant) = &mut turns[0] {
        assistant.execution.tool_steps[0].tool_results[0].status = PersistedToolStatus::Failure;
    }
    let marked = history_prefix_digest(&turns).expect("failure review feedback");
    if let HistoryTurn::Assistant(assistant) = &mut turns[0] {
        assistant.execution.tool_steps[0].tool_results[0].review_feedback = false;
    }
    let ordinary = history_prefix_digest(&turns).expect("ordinary failure");
    assert_ne!(marked, ordinary);
}

fn session(id: &str, turns: usize) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new(id).expect("a session name"),
        crate::layout::WorkspaceRoot::new("/work").expect("a project directory"),
        UnixMillis::new(1000),
        crate::durable_state::DurableSessionPreferences::new(ModelId::new("a-model").expect("a model name")),
    );
    state.updated_at = UnixMillis::new(1700);
    state.history = crate::durable_state::DurableHistory::new((0..turns).map(|n| turn(&format!("turn {n}"))).collect());
    state
}

#[test]
fn a_page_asked_for_without_a_cursor_is_the_end_of_the_conversation() {
    let state = session("s1", 25);
    let page = cut_history_page(&state, None, 10).expect("a page");
    assert_eq!(page.session_id, state.id);
    assert_eq!(page.history_len, 25);
    assert_eq!(page.turns, state.history.turns()[15..25].to_vec());
    assert!(page.next_cursor.is_some(), "there are earlier turns to reach");
}

#[test]
fn the_cursor_a_page_hands_back_reaches_the_turns_before_it() {
    let state = session("s1", 25);
    let first = cut_history_page(&state, None, 10).expect("a page");
    let reaching = first.next_cursor.expect("earlier turns to reach");
    let second = cut_history_page(&state, Some(&reaching), 10).expect("a second page");
    assert_eq!(second.turns, state.history.turns()[5..15].to_vec());
    let last =
        cut_history_page(&state, Some(&second.next_cursor.expect("earlier turns still")), 10).expect("a last page");
    assert_eq!(last.turns, state.history.turns()[0..5].to_vec());
    assert_eq!(last.next_cursor, None, "nothing stands before the first turn");
}

#[test]
fn a_conversation_shorter_than_a_page_is_the_whole_page() {
    let state = session("s1", 3);
    let page = cut_history_page(&state, None, 10).expect("a page");
    assert_eq!(page.turns.len(), 3);
    assert_eq!(page.next_cursor, None);
}

#[test]
fn a_page_of_no_turns_or_of_too_many_is_refused() {
    let state = session("s1", 3);
    for limit in [0, MAX_HISTORY_PAGE_LIMIT + 1] {
        assert_eq!(
            cut_history_page(&state, None, limit),
            Err(LoadHistoryPageError::InvalidHistoryPageLimit),
            "{limit} is not a page size"
        );
    }
}

#[test]
fn a_cursor_cut_from_another_session_is_refused() {
    let state = session("s1", 25);
    let elsewhere = session("s2", 25);
    let reaching = cut_history_page(&elsewhere, None, 10)
        .expect("a page")
        .next_cursor
        .expect("earlier turns to reach");
    assert_eq!(
        cut_history_page(&state, Some(&reaching), 10),
        Err(LoadHistoryPageError::InvalidHistoryPageCursor)
    );
}

#[test]
fn a_cursor_still_reaches_its_page_after_the_conversation_grows() {
    let mut state = session("s1", 25);
    let reaching = cut_history_page(&state, None, 10)
        .expect("a page")
        .next_cursor
        .expect("earlier turns to reach");
    let mut turns = state.history.turns().to_vec();
    turns.push(turn("said afterwards"));
    state.history = crate::durable_state::DurableHistory::new(turns);
    let page = cut_history_page(&state, Some(&reaching), 10).expect("a page");
    assert_eq!(page.turns, state.history.turns()[5..15].to_vec());
    assert_eq!(
        page.history_len, 25,
        "the page still speaks of the conversation it was cut from"
    );
}

#[test]
fn a_cursor_is_stale_once_the_turns_before_its_page_have_changed() {
    let state = session("s1", 25);
    let reaching = cut_history_page(&state, None, 10)
        .expect("a page")
        .next_cursor
        .expect("earlier turns to reach");
    let mut turns = state.history.turns().to_vec();
    turns.insert(0, turn("said at the very start"));
    let mut moved = session("s1", 0);
    moved.history = crate::durable_state::DurableHistory::new(turns);
    assert_eq!(
        cut_history_page(&moved, Some(&reaching), 10),
        Err(LoadHistoryPageError::StaleHistoryPageCursor)
    );
}

#[test]
fn a_cursor_is_stale_once_the_conversation_is_shorter_than_it_claims() {
    let state = session("s1", 25);
    let reaching = cut_history_page(&state, None, 10)
        .expect("a page")
        .next_cursor
        .expect("earlier turns to reach");
    let shortened = session("s1", 20);
    assert_eq!(
        cut_history_page(&shortened, Some(&reaching), 10),
        Err(LoadHistoryPageError::StaleHistoryPageCursor)
    );
}

#[test]
fn a_refusal_to_read_a_session_says_which_kind_of_refusal_it_was() {
    for (refusal, expected) in [
        (
            ReadBoundaryError::Open(SessionOpenError::NotFound),
            LoadHistoryPageError::SessionNotFound,
        ),
        (
            ReadBoundaryError::Open(SessionOpenError::PathUnsafe),
            LoadHistoryPageError::SessionPathUnsafe,
        ),
        (
            ReadBoundaryError::Marker(MarkerError::PathUnsafe),
            LoadHistoryPageError::SessionPathUnsafe,
        ),
        (
            ReadBoundaryError::Marker(MarkerError::UnsupportedSchema),
            LoadHistoryPageError::UnsupportedSessionFormat,
        ),
        (
            ReadBoundaryError::Marker(MarkerError::InvalidFormat),
            LoadHistoryPageError::CorruptSession,
        ),
        (
            ReadBoundaryError::Marker(MarkerError::CommitBoundaryUnavailable),
            LoadHistoryPageError::SessionStoreUnavailable,
        ),
    ] {
        assert_eq!(LoadHistoryPageError::from(refusal), expected);
    }
}
