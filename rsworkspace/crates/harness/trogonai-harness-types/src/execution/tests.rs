use super::*;

fn call(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("a call id")
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

#[test]
fn an_action_a_person_reads_is_the_same_word_a_reader_parses() {
    for action in [
        FileEvidenceAction::Read,
        FileEvidenceAction::Write,
        FileEvidenceAction::Edit,
        FileEvidenceAction::Delete,
        FileEvidenceAction::Rename,
        FileEvidenceAction::Copy,
        FileEvidenceAction::Search,
        FileEvidenceAction::List,
        FileEvidenceAction::Unknown,
    ] {
        assert_eq!(
            serde_json::to_value(action).expect("an action is a name"),
            serde_json::Value::from(action.label())
        );
    }
}

#[test]
fn a_renamed_file_is_found_under_the_name_it_now_has() {
    let memory = ExecutionMemory {
        tool_steps: Vec::new(),
        files: vec![
            FileEvidence::new("src/old.rs", call("c1"), tool("rename"), FileEvidenceAction::Rename)
                .moved_to("src/new.rs"),
        ],
        ..ExecutionMemory::default()
    };

    assert_eq!(
        memory.evidence_for("src/new.rs").map(FileEvidence::resulting_path),
        Some("src/new.rs")
    );
    assert!(memory.evidence_for("src/old.rs").is_some());
    assert!(memory.evidence_for("src/other.rs").is_none());
}

#[test]
fn a_turn_that_touched_nothing_is_empty_even_after_the_model_spoke() {
    assert!(ExecutionMemory::default().is_empty());

    let spoke = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::default().said("thinking about it")],
        ..ExecutionMemory::default()
    };
    assert!(
        !spoke.is_empty(),
        "a recorded step is history whether or not it called anything"
    );

    let steered = ExecutionMemory {
        steering: vec![PersistedSteering::new("use the other file", 0)],
        ..ExecutionMemory::default()
    };
    assert!(
        !steered.is_empty(),
        "guidance the user gave mid-turn is history even if nothing ran"
    );
}

#[test]
fn evidence_that_named_no_destination_still_answers_where_the_file_is() {
    let read = FileEvidence::new("src/main.rs", call("c2"), tool("read"), FileEvidenceAction::Read);

    assert_eq!(read.resulting_path(), "src/main.rs");
    assert!(!read.action.has_destination());
    assert!(FileEvidenceAction::Copy.has_destination());
}

#[test]
fn a_step_answers_for_the_call_that_asked_rather_than_the_one_beside_it() {
    let step = ToolExecutionStep::new(
        Vec::new(),
        vec![
            PersistedToolResult::new(call("c1"), tool("read"), PersistedToolStatus::Success, "one"),
            PersistedToolResult::new(call("c2"), tool("read"), PersistedToolStatus::Failure, "two"),
        ],
    );

    assert_eq!(
        step.result_for(&call("c2")).map(|result| result.status),
        Some(PersistedToolStatus::Failure)
    );
    assert!(step.result_for(&call("c3")).is_none());
}

#[test]
fn a_managed_turn_carries_its_join_key_without_changing_what_the_model_sees() {
    let turn = UserTurn::new("fix the build").for_work(WorkId::new("job-9").expect("a work id"));

    assert_eq!(turn.text, "fix the build");
    assert!(turn.images.is_empty());
    assert_eq!(turn.work_id.as_ref().map(WorkId::as_str), Some("job-9"));
}
