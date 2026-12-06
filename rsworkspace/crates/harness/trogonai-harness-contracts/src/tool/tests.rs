use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;

use super::*;

#[test]
fn a_deadline_runs_down_with_the_host_clock() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(5));
    let deadline = ToolDeadline::after(&clock, Duration::from_secs(10));
    assert_eq!(deadline.remaining(&clock), Duration::from_secs(10));
    clock.advance(Duration::from_secs(4));
    assert_eq!(deadline.remaining(&clock), Duration::from_secs(6));
    clock.advance(Duration::from_secs(60));
    assert_eq!(deadline.remaining(&clock), Duration::ZERO);
}

#[test]
fn a_budget_past_the_end_of_time_saturates() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(1));
    let deadline = ToolDeadline::after(&clock, Duration::MAX);
    assert_eq!(deadline.remaining(&clock), Duration::MAX - Duration::from_secs(1));
}

#[test]
fn only_read_only_is_auto_approvable() {
    assert!(ToolRisk::ReadOnly.is_auto_approvable());
    assert!(!ToolRisk::Reversible.is_auto_approvable());
    assert!(!ToolRisk::Irreversible.is_auto_approvable());
}

#[test]
fn outcome_records_touched_paths() {
    let outcome = ToolOutcome::text("done").touching("/tmp/a");
    assert_eq!(outcome.touched_paths, vec![std::path::PathBuf::from("/tmp/a")]);
}

#[test]
fn a_call_that_says_two_things_says_both() {
    let outcome = ToolOutcome::text("done")
        .noticing("the skill was loaded")
        .noticing("one skill could not be read");
    let reports = outcome.observations.expect("two notices were reported");
    assert_eq!(
        reports.context_notices,
        vec![
            "the skill was loaded".to_owned(),
            "one skill could not be read".to_owned()
        ]
    );
}

#[test]
fn selecting_twice_has_selected_the_second() {
    let selected = |name: &str| SelectedDynamicTool {
        name: ToolName::new(name).expect("a tool name"),
        schema_json: format!("{{\"name\":\"{name}\"}}"),
        binding: None,
    };
    let outcome = ToolOutcome::text("done")
        .selecting_tool(selected("mcp_first"))
        .selecting_tool(selected("mcp_second"));
    let reports = outcome.observations.expect("a tool was selected");
    assert_eq!(
        reports.selected_dynamic_tool.expect("a selection").name,
        ToolName::new("mcp_second").expect("a tool name")
    );
}

#[test]
fn a_call_that_reports_nothing_carries_no_room_for_reports() {
    assert!(ToolOutcome::text("done").observations.is_none());
}

#[test]
fn a_tool_is_approved_the_standard_way_unless_it_says_otherwise() {
    assert_eq!(ApprovalPolicy::default(), ApprovalPolicy::Standard);
}
