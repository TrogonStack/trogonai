use super::*;

fn check(id: &str) -> AcceptanceCheck {
    AcceptanceCheck::new(
        CheckId::new(id).unwrap(),
        vec!["cargo".into(), "test".into()],
        DEFAULT_CHECK_TIMEOUT,
    )
    .unwrap()
}

fn document(checks: &str, protect: &str, attempts: u8, goal: &str) -> TaskContract {
    TaskContract::from_json(&format!(
        r#"{{"id": "c", "goal": "{goal}", "max_attempts": {attempts},
                "checks": [{checks}], "protect": [{protect}]}}"#
    ))
    .unwrap()
}

#[test]
fn a_contract_tightens_only_by_adding_checks_or_protection_or_lowering_its_budget() {
    let a = r#"{"id": "a", "run": ["true"]}"#;
    let b = r#"{"id": "b", "run": ["true"]}"#;
    let base = document(a, r#""tests/**""#, 3, "g");
    assert!(base.tightens(&base));
    assert!(document(&format!("{a}, {b}"), r#""tests/**""#, 3, "g").tightens(&base));
    assert!(document(a, r#""tests/**", "Cargo.lock""#, 3, "g").tightens(&base));
    assert!(document(a, r#""tests/**""#, 2, "g").tightens(&base));

    assert!(!document(a, r#""tests/**""#, 4, "g").tightens(&base), "more claims");
    assert!(!document(a, "", 3, "g").tightens(&base), "less protection");
    assert!(
        !document(b, r#""tests/**""#, 3, "g").tightens(&base),
        "a replaced check"
    );
    assert!(
        !document(&format!("{b}, {a}"), r#""tests/**""#, 3, "g").tightens(&base),
        "a check moved"
    );
    assert!(!document(a, r#""tests/**""#, 3, "other").tightens(&base), "a new goal");
}

#[test]
fn a_baseline_extends_another_only_by_adding_files() {
    let one = Baseline::new([("a".to_owned(), ContentHash::of(b"1"))]);
    let more = one.merged(&Baseline::new([("b".to_owned(), ContentHash::of(b"2"))]));
    assert!(more.extends(&one));
    assert!(!one.extends(&more));
    let remeasured = one.merged(&Baseline::new([("a".to_owned(), ContentHash::of(b"x"))]));
    assert_eq!(remeasured, one, "merging never re-measures a file already recorded");
}

#[test]
fn a_contract_reads_back_from_the_document_it_writes() {
    let contract = TaskContract::from_json(
        r#"{"id": "fix", "goal": "g", "max_attempts": 4,
                "checks": [{"id": "t", "run": ["cargo", "test", "-p", "x"], "timeout_secs": 90}],
                "protect": ["b/**", "a/**"]}"#,
    )
    .unwrap();
    let written = contract.to_json();
    assert_eq!(TaskContract::from_json(&written).unwrap(), contract);
    assert_eq!(TaskContract::from_json(&written).unwrap().to_json(), written);
    assert_eq!(
        written,
        r#"{"checks":[{"id":"t","run":["cargo","test","-p","x"],"timeout_secs":90}],"goal":"g","id":"fix","max_attempts":4,"protect":["a/**","b/**"]}"#,
        "keys are written in one order whatever serde_json features are on"
    );
}

#[test]
fn a_contract_document_reads_with_its_defaults() {
    let contract = TaskContract::from_json(
        r#"{"goal": " fix the parser ", "checks": [{"id": "tests", "run": ["cargo", "test"]}]}"#,
    )
    .unwrap();
    assert_eq!(contract.goal(), "fix the parser");
    assert_eq!(contract.budget().get(), DEFAULT_ATTEMPTS);
    assert_eq!(contract.checks()[0].program(), "cargo");
    assert_eq!(contract.checks()[0].args(), ["test"]);
    assert_eq!(contract.checks()[0].timeout(), DEFAULT_CHECK_TIMEOUT);
    assert!(contract.id().as_str().starts_with("contract-"));
}

#[test]
fn the_same_document_always_names_the_same_contract() {
    let document = r#"{"goal": "g", "checks": [{"id": "t", "run": ["true"]}]}"#;
    assert_eq!(
        TaskContract::from_json(document).unwrap().id(),
        TaskContract::from_json(document).unwrap().id()
    );
}

#[test]
fn a_contract_file_with_duplicate_check_ids_is_rejected() {
    let error =
        TaskContract::from_json(r#"{"goal": "g", "checks": [{"id": "t", "run": ["a"]}, {"id": "t", "run": ["b"]}]}"#)
            .unwrap_err();
    assert_eq!(error, ContractError::DuplicateCheck(CheckId::new("t").unwrap()));
}

#[test]
fn a_contract_document_with_an_unknown_key_is_malformed() {
    let error = TaskContract::from_json(r#"{"goal": "g", "checks": [{"id": "t", "run": ["a"]}], "shell": "bash"}"#)
        .unwrap_err();
    assert!(matches!(error, ContractError::Malformed(_)));
}

#[test]
fn a_contract_without_checks_decides_nothing_and_is_rejected() {
    assert_eq!(
        TaskContract::from_json(r#"{"goal": "g", "checks": []}"#).unwrap_err(),
        ContractError::NoChecks
    );
}

#[test]
fn a_check_with_an_empty_command_is_rejected() {
    let error = TaskContract::from_json(r#"{"goal": "g", "checks": [{"id": "t", "run": []}]}"#).unwrap_err();
    assert_eq!(error, ContractError::EmptyCommand(CheckId::new("t").unwrap()));
}

#[test]
fn a_check_timeout_must_be_positive_and_bounded() {
    for seconds in [0, MAX_CHECK_TIMEOUT.as_secs() + 1] {
        let document =
            format!(r#"{{"goal": "g", "checks": [{{"id": "t", "run": ["a"], "timeout_secs": {seconds}}}]}}"#);
        assert!(matches!(
            TaskContract::from_json(&document),
            Err(ContractError::TimeoutOutOfRange { .. })
        ));
    }
}

#[test]
fn an_attempt_budget_of_zero_is_rejected() {
    assert_eq!(
        AttemptBudget::new(0),
        Err(ContractError::AttemptsOutOfRange { limit: MAX_ATTEMPTS })
    );
    assert!(AttemptBudget::new(MAX_ATTEMPTS + 1).is_err());
}

#[test]
fn a_protected_pattern_cannot_reach_outside_the_workspace() {
    for raw in ["", "/etc/passwd", "../secrets", "tests/../../x", "C:\\x", "a\0b"] {
        assert!(ProtectedPattern::new(raw).is_err(), "{raw:?} should be refused");
    }
    assert!(ProtectedPattern::new("tests/acceptance/**").is_ok());
}

#[test]
fn protected_patterns_are_sorted_and_deduplicated() {
    let contract = TaskContract::new(
        ContractId::new("c").unwrap(),
        "g",
        vec![check("t")],
        vec![
            ProtectedPattern::new("b/**").unwrap(),
            ProtectedPattern::new("a/**").unwrap(),
            ProtectedPattern::new("b/**").unwrap(),
        ],
        AttemptBudget::default(),
    )
    .unwrap();
    let patterns: Vec<_> = contract.protected().iter().map(ProtectedPattern::as_str).collect();
    assert_eq!(patterns, ["a/**", "b/**"]);
}

#[test]
fn a_baseline_reports_added_modified_and_removed_files_in_path_order() {
    let before = Baseline::new([
        ("a".to_owned(), ContentHash::of(b"1")),
        ("b".to_owned(), ContentHash::of(b"2")),
    ]);
    let after = Baseline::new([
        ("b".to_owned(), ContentHash::of(b"changed")),
        ("c".to_owned(), ContentHash::of(b"3")),
    ]);
    assert_eq!(
        before.changes_in(&after),
        vec![
            PathChange::new("a", PathChangeKind::Removed),
            PathChange::new("b", PathChangeKind::Modified),
            PathChange::new("c", PathChangeKind::Added),
        ]
    );
}

#[test]
fn an_unchanged_baseline_is_not_tampered() {
    let baseline = Baseline::new([("a".to_owned(), ContentHash::of(b"1"))]);
    assert_eq!(ContractVerdict::tampered(&baseline, &baseline.clone()), None);
}

#[test]
fn one_failing_check_makes_the_contract_unmet() {
    let passing = CheckReport::new(CheckId::new("a").unwrap(), CheckOutcome::Passed);
    let failing = CheckReport::new(
        CheckId::new("b").unwrap(),
        CheckOutcome::Failed {
            code: Some(1),
            tail: "boom".into(),
        },
    );
    assert!(ContractVerdict::judge(vec![passing.clone()]).is_met());
    assert!(matches!(
        ContractVerdict::judge(vec![passing, failing]),
        ContractVerdict::Unmet { reports } if reports.len() == 2
    ));
}
