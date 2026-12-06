use super::{LiveEvent, LivePresentation, LivePresentationState, LiveToolName, PresentationRevision};
use crate::communication::ToolActivityPhase;
use trogonai_harness_types::{ToolName, WorkId};

#[derive(Debug, Clone, PartialEq, Eq)]
enum TestEvent {
    Presentation(usize),
    NotPresentation,
}

impl LiveEvent for TestEvent {
    fn live_byte_cost(&self) -> Option<usize> {
        match self {
            Self::Presentation(bytes) => Some(*bytes),
            Self::NotPresentation => None,
        }
    }
}

fn work(raw: &str) -> WorkId {
    WorkId::new(raw).expect("the test names valid work")
}

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("the test names a valid tool")
}

fn started() -> ToolActivityPhase {
    ToolActivityPhase::Started
}

fn begun() -> LivePresentationState<TestEvent> {
    let mut state = LivePresentationState::default();
    state.begin(&work("work-live"));
    state
}

fn snapshot(state: &LivePresentationState<TestEvent>) -> LivePresentation<TestEvent> {
    state.snapshot().expect("work is in flight")
}

#[test]
fn nothing_is_presented_until_work_begins() {
    let mut state: LivePresentationState<TestEvent> = LivePresentationState::default();
    state.append_text("hello");
    state.append_tool(&tool("read_file"), started());
    state.append_event(&TestEvent::Presentation(4));

    assert!(state.snapshot().is_none());
}

#[test]
fn a_snapshot_carries_what_the_turn_has_said() {
    let mut state = begun();
    state.append_text("hello");
    state.append_tool(&tool("read_file"), started());
    state.append_event(&TestEvent::Presentation(5));

    let taken = snapshot(&state);
    assert_eq!(taken.work_id, work("work-live"));
    assert_eq!(taken.text, "hello");
    assert_eq!(taken.tools.len(), 1);
    assert_eq!(taken.tools[0].tool_name.as_str(), "read_file");
    assert_eq!(taken.events, vec![TestEvent::Presentation(5)]);
    assert!(!taken.text_truncated);
    assert!(!taken.tools_truncated);
    assert!(!taken.events_truncated);
}

#[test]
fn a_snapshot_does_not_move_when_the_turn_says_more() {
    let mut state = begun();
    state.append_text("hello");
    state.append_tool(&tool("read_file"), started());
    let taken = snapshot(&state);

    state.append_text(" world");
    state.append_tool(&tool("read_file"), ToolActivityPhase::Succeeded);

    assert_eq!(taken.text, "hello");
    assert_eq!(taken.tools.len(), 1);
    assert_eq!(snapshot(&state).text, "hello world");
}

#[test]
fn text_past_the_limit_is_cut_and_marked() {
    let mut state = begun();
    let oversized = "x".repeat(super::MAX_LIVE_PRESENTATION_BYTES + 8);
    state.append_text(&oversized);

    let taken = snapshot(&state);
    assert_eq!(taken.text.len(), super::MAX_LIVE_PRESENTATION_BYTES);
    assert!(taken.text_truncated);
}

#[test]
fn text_is_cut_at_a_character_rather_than_inside_one() {
    let mut state = begun();
    let filler = "x".repeat(super::MAX_LIVE_PRESENTATION_BYTES - 1);
    state.append_text(&filler);
    state.append_text("é");

    let taken = snapshot(&state);
    assert_eq!(taken.text, filler);
    assert!(taken.text_truncated);
}

#[test]
fn tool_activity_past_the_limit_is_dropped_and_marked() {
    let mut state = begun();
    for _ in 0..super::MAX_LIVE_TOOL_ACTIVITY + 2 {
        state.append_tool(&tool("bounded-tool"), started());
    }

    let taken = snapshot(&state);
    assert_eq!(taken.tools.len(), super::MAX_LIVE_TOOL_ACTIVITY);
    assert!(taken.tools_truncated);
}

#[test]
fn a_tool_name_is_kept_only_as_far_as_it_is_drawn() {
    let long = "t".repeat(LiveToolName::MAX_BYTES + 16);
    assert_eq!(
        LiveToolName::truncating(&tool(&long)).as_str().len(),
        LiveToolName::MAX_BYTES
    );
}

#[test]
fn a_tool_name_is_cut_at_a_character_rather_than_inside_one() {
    let long = "€".repeat(LiveToolName::MAX_BYTES);
    let kept = LiveToolName::truncating(&tool(&long));

    assert_eq!(LiveToolName::MAX_BYTES % 3, 2, "the limit must split a character");
    assert_eq!(kept.as_str().len(), LiveToolName::MAX_BYTES - 2);
    assert!(long.starts_with(kept.as_str()));
}

#[test]
fn events_past_the_count_limit_are_dropped_and_marked() {
    let mut state = begun();
    for _ in 0..super::MAX_LIVE_PRESENTATION_EVENTS + 2 {
        state.append_event(&TestEvent::Presentation(1));
    }

    let taken = snapshot(&state);
    assert_eq!(taken.events.len(), super::MAX_LIVE_PRESENTATION_EVENTS);
    assert!(taken.events_truncated);
}

#[test]
fn an_event_that_would_burst_the_byte_budget_is_dropped_and_marked() {
    let mut state = begun();
    state.append_event(&TestEvent::Presentation(super::MAX_LIVE_PRESENTATION_EVENT_BYTES));
    state.append_event(&TestEvent::Presentation(1));

    let taken = snapshot(&state);
    assert_eq!(taken.events.len(), 1);
    assert!(taken.events_truncated);
}

#[test]
fn an_event_that_is_not_presentation_is_not_a_truncation() {
    let mut state = begun();
    let before = snapshot(&state).revision;
    state.append_event(&TestEvent::NotPresentation);

    let taken = snapshot(&state);
    assert!(taken.events.is_empty());
    assert!(!taken.events_truncated);
    assert_eq!(taken.revision, before);
}

#[test]
fn clearing_ends_the_presentation_and_counts_as_a_change() {
    let mut state = begun();
    state.append_text("hello");
    let before = snapshot(&state).revision;

    state.clear();
    assert!(state.snapshot().is_none());

    state.begin(&work("work-live"));
    assert_ne!(snapshot(&state).revision, before);
    assert_eq!(snapshot(&state).text, "");
}

#[test]
fn beginning_again_discards_what_the_last_turn_said() {
    let mut state = begun();
    state.append_text("hello");
    state.append_tool(&tool("read_file"), started());
    state.append_event(&TestEvent::Presentation(5));

    state.begin(&work("work-next"));

    let taken = snapshot(&state);
    assert_eq!(taken.work_id, work("work-next"));
    assert_eq!(taken.text, "");
    assert!(taken.tools.is_empty());
    assert!(taken.events.is_empty());
}

#[test]
fn every_kind_of_addition_is_a_change() {
    let mut state = begun();
    let mut seen = vec![snapshot(&state).revision];
    state.append_text("hello");
    seen.push(snapshot(&state).revision);
    state.append_tool(&tool("read_file"), started());
    seen.push(snapshot(&state).revision);
    state.append_event(&TestEvent::Presentation(1));
    seen.push(snapshot(&state).revision);

    for (index, revision) in seen.iter().enumerate() {
        assert!(
            !seen[index + 1..].contains(revision),
            "a change left the revision where it was"
        );
    }
}

#[test]
fn a_revision_only_answers_whether_it_moved() {
    let mut revision = PresentationRevision::default();
    let start = revision;
    revision.bump();
    assert_ne!(revision, start);
}
