use futures_executor::block_on;
use trogonai_harness_host::ScriptedContractChecker;
use trogonai_harness_types::contract::{PathChange, PathChangeKind};
use trogonai_harness_types::{CheckId, ContentHash};

use super::*;

fn contract(attempts: u8) -> TaskContract {
    TaskContract::from_json(&format!(
        r#"{{"id": "fix", "goal": "make it pass", "max_attempts": {attempts},
                "checks": [{{"id": "tests", "run": ["cargo", "test"]}}],
                "protect": ["tests/**"]}}"#
    ))
    .unwrap()
}

fn failing() -> ContractVerdict {
    ContractVerdict::Unmet {
        reports: vec![CheckReport::new(
            CheckId::new("tests").unwrap(),
            CheckOutcome::Failed {
                code: Some(101),
                tail: "assertion failed".into(),
            },
        )],
    }
}

fn passing() -> ContractVerdict {
    ContractVerdict::Met {
        passed: vec![CheckId::new("tests").unwrap()],
    }
}

fn active(attempts: u8, checker: ScriptedContractChecker) -> ActiveContract {
    block_on(ActiveContract::activate(contract(attempts), Arc::new(checker))).unwrap()
}

fn judge(active: &ActiveContract, can_continue: bool) -> ClaimJudgement {
    let tracer = Tracer::disabled();
    block_on(judge_claim(
        active,
        ClaimSeams {
            cancel: &CancelToken::new(),
            tracer: &tracer,
            context: TraceContext::default(),
            can_continue,
        },
    ))
}

#[test]
fn final_inspection_evaluates_again_without_spending_a_claim() {
    let active = active(
        2,
        ScriptedContractChecker::new().answering(passing()).answering(failing()),
    );
    let terms = active.contract();
    assert!(matches!(judge(&active, true), ClaimJudgement::Accepted));
    assert_eq!(
        block_on(active.verify_workspace(&terms, &CancelToken::new())).unwrap(),
        failing()
    );
    assert_eq!(active.claims_used(), 1);
}

#[test]
fn final_inspection_cannot_run_checks_added_after_the_caller_opted_in() {
    let active = active(2, ScriptedContractChecker::new().answering(passing()));
    let original = active.contract();
    let extra = trogonai_harness_types::contract::AcceptanceCheck::new(
        CheckId::new("extra").unwrap(),
        vec!["true".into()],
        std::time::Duration::from_secs(1),
    )
    .unwrap();
    block_on(active.tighten(original.with_check(extra).unwrap())).unwrap();
    assert!(block_on(active.verify_workspace(&original, &CancelToken::new())).is_err());
    assert_eq!(active.claims_used(), 0);
}

#[test]
fn a_failing_check_sends_its_report_back_while_attempts_remain() {
    let active = active(3, ScriptedContractChecker::new().answering(failing()));
    let ClaimJudgement::Retry { continuation } = judge(&active, true) else {
        panic!("a first failed claim should be retried");
    };
    assert!(continuation.contains("`tests` failed with exit code 101"));
    assert!(continuation.contains("    assertion failed"));
    assert!(continuation.contains("claim 1 of 3"));
}

#[test]
fn the_last_attempt_ends_the_turn_unmet() {
    let active = active(2, ScriptedContractChecker::new().answering(failing()));
    assert!(matches!(judge(&active, true), ClaimJudgement::Retry { .. }));
    let ClaimJudgement::Unmet { report } = judge(&active, true) else {
        panic!("the second failed claim of two should end the turn");
    };
    assert!(report.contains("attempts are used up"));
}

#[test]
fn no_step_left_ends_the_turn_unmet_even_with_attempts_left() {
    let active = active(5, ScriptedContractChecker::new().answering(failing()));
    let ClaimJudgement::Unmet { report } = judge(&active, false) else {
        panic!("a claim with no step after it cannot be retried");
    };
    assert!(report.contains("no steps left"));
}

#[test]
fn a_met_contract_accepts_the_claim() {
    let active = active(3, ScriptedContractChecker::new().answering(passing()));
    assert_eq!(judge(&active, true), ClaimJudgement::Accepted);
}

#[test]
fn a_tampered_verdict_ends_the_turn_without_a_retry() {
    let tampered = ContractVerdict::Tampered {
        changes: vec![PathChange::new("tests/a.rs", PathChangeKind::Modified)],
    };
    let active = active(3, ScriptedContractChecker::new().answering(tampered));
    let ClaimJudgement::Unmet { report } = judge(&active, true) else {
        panic!("tampering must not be retried");
    };
    assert!(report.contains("- modified `tests/a.rs`"));
}

#[test]
fn a_broken_checker_ends_the_turn_rather_than_blaming_the_model() {
    let checker = ScriptedContractChecker::new().failing(CheckerError::Failed("trap".into()));
    let ClaimJudgement::Unmet { report } = judge(&active(3, checker), true) else {
        panic!("an unjudged claim must not be retried");
    };
    assert!(report.contains("could not be judged"));
}

#[test]
fn a_contract_cannot_start_without_a_baseline() {
    struct Unreadable;
    #[async_trait::async_trait(?Send)]
    impl ContractChecker for Unreadable {
        async fn baseline(&self, _: &TaskContract) -> Result<Baseline, CheckerError> {
            Err(CheckerError::Unreadable {
                path: "tests/a.rs".into(),
                reason: "denied".into(),
            })
        }
        async fn evaluate(
            &self,
            _: &TaskContract,
            _: &Baseline,
            _: &CancelToken,
        ) -> Result<ContractVerdict, CheckerError> {
            unreachable!("an inactive contract is never evaluated")
        }
    }
    assert!(block_on(ActiveContract::activate(contract(3), Arc::new(Unreadable))).is_err());
}

#[test]
fn guidance_renders_the_same_bytes_for_the_same_state() {
    let checker =
        ScriptedContractChecker::new().with_baseline(Baseline::new([("tests/a.rs".to_owned(), ContentHash::of(b"x"))]));
    let active = active(3, checker);
    let text = guidance(&active);
    assert_eq!(text, guidance(&active));
    assert!(text.contains("Goal: make it pass"));
    assert!(text.contains("- `tests`: cargo test"));
    assert!(text.contains("- `tests/**`"));
    assert!(text.contains("Completion claims used: 0 of 3."));
}

#[test]
fn a_restored_contract_keeps_its_baseline_and_spent_claims() {
    let recorded = Baseline::new([("tests/a.rs".to_owned(), ContentHash::of(b"original"))]);
    let record = TaskContractRecord::new(contract(3), recorded.clone(), 2);
    let checker = ScriptedContractChecker::new()
        .with_baseline(Baseline::new([(
            "tests/a.rs".to_owned(),
            ContentHash::of(b"edited while the session was closed"),
        )]))
        .answering(failing());

    let restored = ActiveContract::restore(&record, Arc::new(checker));

    assert_eq!(restored.baseline(), recorded, "no baseline is retaken");
    assert_eq!(restored.claims_used(), 2);
    let ClaimJudgement::Unmet { report } = judge(&restored, true) else {
        panic!("the third claim of three cannot be retried");
    };
    assert!(report.contains("claim 3 of 3"), "{report}");
    assert_eq!(restored.record().claims_used(), 3);
}

#[test]
fn an_added_check_is_part_of_the_contract_judged_next() {
    let active = active(3, ScriptedContractChecker::new().answering(passing()));
    let added = trogonai_harness_types::contract::AcceptanceCheck::new(
        CheckId::new("lint").unwrap(),
        vec!["cargo".into(), "clippy".into()],
        std::time::Duration::from_secs(60),
    )
    .unwrap();
    block_on(active.tighten(active.contract().with_check(added).unwrap())).unwrap();
    let ids: Vec<_> = active
        .contract()
        .checks()
        .iter()
        .map(|check| check.id().to_string())
        .collect();
    assert_eq!(ids, ["tests", "lint"]);
    assert!(guidance(&active).contains("- `lint`: cargo clippy"));
}

#[test]
fn tighten_refuses_a_loosening() {
    let active = active(3, ScriptedContractChecker::new());
    let looser = TaskContract::from_json(
        r#"{"id": "fix", "goal": "make it pass", "max_attempts": 9,
                "checks": [{"id": "tests", "run": ["cargo", "test"]}], "protect": ["tests/**"]}"#,
    )
    .unwrap();
    assert_eq!(block_on(active.tighten(looser)), Err(TightenError::Loosens));
    assert_eq!(active.contract().budget().get(), 3);
}

#[test]
fn protecting_more_measures_only_the_new_files_and_keeps_the_old_digests() {
    let original = Baseline::new([("tests/a.rs".to_owned(), ContentHash::of(b"original"))]);
    let checker = ScriptedContractChecker::new().with_baseline(original.clone());
    let active = block_on(ActiveContract::activate(contract(3), Arc::new(checker))).unwrap();
    // The scripted checker answers every baseline request with the same
    // digests; the merge must keep the digest the contract started with.
    let wider = active
        .contract()
        .protecting(vec![
            trogonai_harness_types::contract::ProtectedPattern::new("Cargo.lock").unwrap(),
        ])
        .unwrap();
    block_on(active.tighten(wider)).unwrap();
    assert!(active.baseline().extends(&original));
    assert_eq!(active.contract().protected().len(), 2);
}

fn stored(attempts: u8, claims: u8) -> TaskContractRecord {
    TaskContractRecord::new(contract(attempts), Baseline::default(), claims)
}

#[test]
fn contract_start_follows_the_stored_and_given_contracts() {
    assert_eq!(contract_start(None, None), Ok(ContractStart::Unheld));
    assert_eq!(
        contract_start(None, Some(contract(3))),
        Ok(ContractStart::Activate(contract(3)))
    );
    assert_eq!(
        contract_start(Some(stored(3, 2)), None),
        Ok(ContractStart::Restore {
            record: stored(3, 2),
            tightened: None
        })
    );
    assert_eq!(
        contract_start(Some(stored(3, 2)), Some(contract(3))),
        Ok(ContractStart::Restore {
            record: stored(3, 2),
            tightened: None
        }),
        "naming the same contract again never retakes its baseline"
    );
    assert_eq!(
        contract_start(Some(stored(3, 2)), Some(contract(2))),
        Ok(ContractStart::Restore {
            record: stored(3, 2),
            tightened: Some(contract(2))
        }),
        "a tighter version of the same contract is restored, then tightened"
    );
    assert!(
        contract_start(Some(stored(3, 2)), Some(contract(9))).is_err(),
        "a looser version of the same contract is refused"
    );
}

#[test]
fn a_slot_shows_a_contract_held_after_it_was_shared() {
    let slot = ContractSlot::default();
    let shared = slot.clone();
    assert!(shared.current().is_none());
    slot.hold(Arc::new(active(3, ScriptedContractChecker::new())));
    assert!(shared.current().is_some(), "every clone sees the contract now held");
}

#[test]
fn a_report_is_cut_on_a_character_boundary() {
    let text = "\u{e9}".repeat(MAX_REPORT_BYTES);
    let cut = cap_bytes(text, MAX_REPORT_BYTES);
    assert!(cut.len() <= MAX_REPORT_BYTES);
    assert!(cut.ends_with("[report cut to fit]"));
}
