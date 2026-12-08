use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use super::*;

#[test]
fn context_cut_keeps_only_the_suffix_after_tool_steps() {
    let history = vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: trogonai_harness_types::UserTurn::new("request"),
        assistant: "FINAL".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![
                ToolExecutionStep::default().said("CANDIDATE"),
                ToolExecutionStep::default().said("FINAL"),
            ],
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))];
    let slice = context_history_range(
        &history,
        ContextHistoryCut {
            tool_steps: 1,
            ..ContextHistoryCut::default()
        },
        None,
    )
    .expect("valid cut");
    assert_eq!(slice.len(), 1);
    assert_eq!(slice[0].assistant_text(), Some("FINAL"));
    assert_eq!(slice[0].execution().expect("execution").tool_steps.len(), 1);
}
