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
