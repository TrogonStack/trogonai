use super::*;

fn contract(id: &str, attempts: u8) -> TaskContract {
    TaskContract::from_json(&format!(
        r#"{{"id": "{id}", "goal": "g", "max_attempts": {attempts},
                "checks": [{{"id": "t", "run": ["true"]}}], "protect": ["tests/**"]}}"#
    ))
    .unwrap()
}

fn baseline(content: &[u8]) -> Baseline {
    Baseline::new([
        ("tests/a.rs".to_owned(), ContentHash::of(content)),
        ("tests/b.rs".to_owned(), ContentHash::of(b"b")),
    ])
}

fn record(id: &str, content: &[u8], claims: u8) -> TaskContractRecord {
    TaskContractRecord::new(contract(id, 3), baseline(content), claims)
}

#[test]
fn a_record_reads_back_from_the_json_it_writes() {
    let record = record("fix", b"a", 2);
    assert_eq!(TaskContractRecord::parse(&record.json()), Some(record));
}

#[test]
fn a_record_with_a_baseline_out_of_path_order_is_refused() {
    let mut value = record("fix", b"a", 0).json();
    value["baseline"].as_array_mut().unwrap().reverse();
    assert_eq!(TaskContractRecord::parse(&value), None);
}

#[test]
fn spending_more_claims_on_the_same_contract_is_recorded() {
    let mut state = TaskContractState::default();
    assert_eq!(state.record(record("fix", b"a", 0)), Ok(true));
    assert_eq!(state.record(record("fix", b"a", 0)), Ok(false));
    assert_eq!(state.record(record("fix", b"a", 2)), Ok(true));
    assert_eq!(state.current().unwrap().claims_used(), 2);
}

#[test]
fn a_conflicting_snapshot_for_the_same_contract_is_refused() {
    let mut state = TaskContractState::default();
    state.record(record("fix", b"a", 2)).unwrap();
    assert_eq!(
        state.record(record("fix", b"a", 1)),
        Err(ConflictingTaskContractError),
        "a claim handed back"
    );
    assert_eq!(
        state.record(record("fix", b"changed", 3)),
        Err(ConflictingTaskContractError),
        "a retaken baseline"
    );
    assert_eq!(
        state.record(TaskContractRecord::new(contract("fix", 9), baseline(b"a"), 3)),
        Err(ConflictingTaskContractError),
        "loosened terms under the same name"
    );
}

#[test]
fn a_tightened_contract_is_recorded_and_keeps_every_original_digest() {
    let mut state = TaskContractState::default();
    state.record(record("fix", b"a", 1)).unwrap();
    let tightened = contract("fix", 3)
        .protecting(vec![
            trogonai_harness_types::contract::ProtectedPattern::new("Cargo.lock").unwrap(),
        ])
        .unwrap();
    let grown = baseline(b"a").merged(&Baseline::new([("Cargo.lock".to_owned(), ContentHash::of(b"lock"))]));
    assert_eq!(
        state.record(TaskContractRecord::new(tightened.clone(), grown, 1)),
        Ok(true)
    );
    assert_eq!(
        state.record(TaskContractRecord::new(tightened, baseline(b"a"), 1)),
        Err(ConflictingTaskContractError),
        "a snapshot that forgets a measured file is not a tightening"
    );
}

#[test]
fn a_different_contract_replaces_the_one_held() {
    let mut state = TaskContractState::default();
    state.record(record("fix", b"a", 3)).unwrap();
    assert_eq!(state.record(record("next", b"a", 0)), Ok(true));
    assert_eq!(state.current().unwrap().contract().id().as_str(), "next");
}

#[test]
fn a_replacement_may_not_forget_the_contract_or_refund_a_claim() {
    let mut previous = TaskContractState::default();
    previous.record(record("fix", b"a", 2)).unwrap();
    assert!(!TaskContractState::default().retains(&previous));
    let mut refunded = TaskContractState::default();
    refunded.record(record("fix", b"a", 1)).unwrap();
    assert!(!refunded.retains(&previous));
    assert!(previous.clone().retains(&previous));
    assert!(previous.retains(&TaskContractState::default()));
}
