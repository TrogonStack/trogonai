use super::*;
use futures_executor::block_on;

#[test]
fn duplicate_live_claims_are_active_then_terminal_results_replay() {
    let policy = MemoryExecutionPolicy::default();
    let id = OperationId::new("r-turn").expect("id");
    let fingerprint = ContentHash::of(b"prompt");
    assert_eq!(
        block_on(policy.admit(&id, fingerprint)),
        Ok(ExecutionAdmission::Execute)
    );
    assert_eq!(block_on(policy.admit(&id, fingerprint)), Ok(ExecutionAdmission::Active));
    block_on(policy.complete(
        &id,
        fingerprint,
        ExecutionTerminal::Result(serde_json::json!({"stopReason":"end_turn"})),
    ))
    .expect("complete");
    assert!(matches!(
        block_on(policy.admit(&id, fingerprint)),
        Ok(ExecutionAdmission::Terminal(_))
    ));
}

#[test]
fn released_claim_resumes_and_changed_input_conflicts() {
    let policy = MemoryExecutionPolicy::default();
    let id = OperationId::new("r-turn").expect("id");
    let fingerprint = ContentHash::of(b"prompt");
    assert_eq!(
        block_on(policy.admit(&id, fingerprint)),
        Ok(ExecutionAdmission::Execute)
    );
    block_on(policy.release(&id));
    assert_eq!(block_on(policy.admit(&id, fingerprint)), Ok(ExecutionAdmission::Resume));
    assert_eq!(
        block_on(policy.admit(&id, ContentHash::of(b"other"))),
        Ok(ExecutionAdmission::Conflict)
    );
}

#[test]
fn a_remembered_operation_replays_its_answer_and_one_without_an_answer_resumes() {
    let operation = |id: &str, answer: Option<serde_json::Value>| TurnOperation {
        id: OperationId::new(id).expect("id"),
        fingerprint: ContentHash::of(id.as_bytes()),
        answer,
    };
    let answered = serde_json::json!({"stopReason":"end_turn"});
    let mut kept: Vec<_> = (0..MAX_RETAINED_OPERATIONS)
        .map(|index| operation(&format!("old-{index}"), Some(answered.clone())))
        .collect();
    kept.push(operation("done", Some(answered.clone())));
    kept.push(operation("cut-off", None));
    let policy = MemoryExecutionPolicy::remembering(kept);
    let admit = |id: &str, input: &str| {
        block_on(policy.admit(&OperationId::new(id).expect("id"), ContentHash::of(input.as_bytes())))
    };

    assert_eq!(
        admit("done", "done"),
        Ok(ExecutionAdmission::Terminal(ExecutionTerminal::Result(answered)))
    );
    assert_eq!(admit("done", "another prompt"), Ok(ExecutionAdmission::Conflict));
    assert_eq!(admit("cut-off", "cut-off"), Ok(ExecutionAdmission::Resume));
    assert_eq!(
        admit("old-0", "old-0"),
        Ok(ExecutionAdmission::Execute),
        "the oldest beyond the limit is forgotten"
    );
}

#[test]
fn would_run_agrees_with_admit_without_claiming() {
    let policy = MemoryExecutionPolicy::default();
    let id = OperationId::new("r-turn").expect("id");
    let fingerprint = ContentHash::of(b"prompt");
    let other = ContentHash::of(b"other");
    let runs = |admission: &Result<ExecutionAdmission, _>| {
        matches!(admission, Ok(ExecutionAdmission::Execute | ExecutionAdmission::Resume))
    };

    // Asking binds nothing: an unknown operation still executes after it.
    assert!(policy.would_run(&id, fingerprint));
    assert!(policy.would_run(&id, fingerprint));
    let admission = block_on(policy.admit(&id, fingerprint));
    assert_eq!(admission, Ok(ExecutionAdmission::Execute));

    // Running, then bound to other input.
    assert!(!policy.would_run(&id, fingerprint));
    assert!(!runs(&block_on(policy.admit(&id, fingerprint))));
    assert!(!policy.would_run(&id, other));
    assert!(!runs(&block_on(policy.admit(&id, other))));

    // Released: it resumes, and asking did not claim it.
    block_on(policy.release(&id));
    assert!(policy.would_run(&id, fingerprint));
    assert!(policy.would_run(&id, fingerprint));
    assert!(runs(&block_on(policy.admit(&id, fingerprint))));

    // Finished.
    block_on(policy.complete(&id, fingerprint, ExecutionTerminal::Result(serde_json::json!({})))).expect("complete");
    assert!(!policy.would_run(&id, fingerprint));
    assert!(!runs(&block_on(policy.admit(&id, fingerprint))));
    assert!(!policy.would_run(&id, other));
}
