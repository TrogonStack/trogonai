//! Task-contract checks through the real `contract-checker` component.
//!
//! These need `target/components/trogonai-contract-checker.wasm`, which
//! `mise run harness:component-contract-checker` builds, and a POSIX `sh`. They are
//! ignored by default for that reason; run them with `--ignored` after
//! building it.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use futures_executor::block_on;
use trogonai_harness_host::{CancelToken, ContractChecker};
use trogonai_harness_host_native::contract_checker::ContractCheckerComponent;
use trogonai_harness_types::contract::{CheckOutcome, ContractVerdict, PathChange, PathChangeKind, TaskContract};

const NEEDS: &str =
    "needs target/components/trogonai-contract-checker.wasm; run mise run harness:component-contract-checker";

fn component() -> &'static ContractCheckerComponent {
    static COMPONENT: OnceLock<ContractCheckerComponent> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-contract-checker.wasm");
        ContractCheckerComponent::from_file(&path).expect(NEEDS)
    })
}

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("trogonai-contract-component-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("tests/deep")).unwrap();
        std::fs::write(root.join("tests/a.rs"), "assert!(true);\n").unwrap();
        std::fs::write(root.join("tests/deep/b.rs"), "assert!(true);\n").unwrap();
        std::fs::write(root.join("src.rs"), "fn main() {}\n").unwrap();
        Self {
            root: std::fs::canonicalize(root).unwrap(),
        }
    }

    fn checker(&self) -> Arc<dyn ContractChecker> {
        component().checker(self.root.clone())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn contract(checks: &str) -> TaskContract {
    TaskContract::from_json(&format!(
        r#"{{"id": "c", "goal": "g", "checks": [{checks}], "protect": ["tests/**"]}}"#
    ))
    .expect("a valid contract")
}

fn judge(workspace: &Workspace, contract: &TaskContract) -> ContractVerdict {
    let checker = workspace.checker();
    let baseline = block_on(checker.baseline(contract)).expect("a baseline");
    block_on(checker.evaluate(contract, &baseline, &CancelToken::new())).expect("a verdict")
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn the_baseline_digests_every_file_a_glob_protects_and_nothing_else() {
    let workspace = Workspace::new("baseline");
    let contract = contract(r#"{"id": "t", "run": ["true"]}"#);
    let baseline = block_on(workspace.checker().baseline(&contract)).unwrap();
    let paths: Vec<_> = baseline.files().map(|(path, _)| path.to_owned()).collect();
    assert_eq!(paths, ["tests/a.rs", "tests/deep/b.rs"]);
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn the_checker_runs_checks_in_declared_order() {
    let workspace = Workspace::new("order");
    let verdict = judge(
        &workspace,
        &contract(r#"{"id": "first", "run": ["true"]}, {"id": "second", "run": ["true"]}"#),
    );
    let ContractVerdict::Met { passed } = verdict else {
        panic!("two passing checks meet the contract: {verdict:?}");
    };
    let ids: Vec<_> = passed.iter().map(ToString::to_string).collect();
    assert_eq!(ids, ["first", "second"]);
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn a_failing_check_reports_its_exit_code_and_what_it_printed() {
    let workspace = Workspace::new("failing");
    let verdict = judge(
        &workspace,
        &contract(r#"{"id": "t", "run": ["sh", "-c", "echo the parser broke; exit 3"]}"#),
    );
    let ContractVerdict::Unmet { reports } = verdict else {
        panic!("a failing check leaves the contract unmet: {verdict:?}");
    };
    assert_eq!(
        reports[0].outcome(),
        &CheckOutcome::Failed {
            code: Some(3),
            tail: "the parser broke".to_owned()
        }
    );
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn a_failing_check_reports_what_it_wrote_to_stderr() {
    let workspace = Workspace::new("stderr");
    let verdict = judge(
        &workspace,
        &contract(r#"{"id": "t", "run": ["sh", "-c", "echo progress; echo the reason >&2; exit 1"]}"#),
    );
    let ContractVerdict::Unmet { reports } = verdict else {
        panic!("a failing check leaves the contract unmet: {verdict:?}");
    };
    assert_eq!(
        reports[0].outcome(),
        &CheckOutcome::Failed {
            code: Some(1),
            tail: "progress\nthe reason".to_owned()
        }
    );
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn the_checker_reports_tampering_before_running_any_check() {
    let workspace = Workspace::new("tampered");
    let marker = workspace.root.join("ran");
    let contract = contract(&format!(
        r#"{{"id": "t", "run": ["sh", "-c", "touch {}"]}}"#,
        marker.display()
    ));
    let checker = workspace.checker();
    let baseline = block_on(checker.baseline(&contract)).unwrap();
    std::fs::write(workspace.root.join("tests/a.rs"), "assert!(false);\n").unwrap();

    let verdict = block_on(checker.evaluate(&contract, &baseline, &CancelToken::new())).unwrap();

    assert_eq!(
        verdict,
        ContractVerdict::Tampered {
            changes: vec![PathChange::new("tests/a.rs", PathChangeKind::Modified)]
        }
    );
    assert!(!marker.exists(), "no check may run against tampered inputs");
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn a_protected_file_created_after_the_baseline_counts_as_tampering() {
    let workspace = Workspace::new("added");
    let contract = contract(r#"{"id": "t", "run": ["true"]}"#);
    let checker = workspace.checker();
    let baseline = block_on(checker.baseline(&contract)).unwrap();
    std::fs::write(workspace.root.join("tests/skip.rs"), "").unwrap();

    let verdict = block_on(checker.evaluate(&contract, &baseline, &CancelToken::new())).unwrap();

    assert_eq!(
        verdict,
        ContractVerdict::Tampered {
            changes: vec![PathChange::new("tests/skip.rs", PathChangeKind::Added)]
        }
    );
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn an_unprotected_change_does_not_count_as_tampering() {
    let workspace = Workspace::new("unprotected");
    let contract = contract(r#"{"id": "t", "run": ["true"]}"#);
    let checker = workspace.checker();
    let baseline = block_on(checker.baseline(&contract)).unwrap();
    std::fs::write(workspace.root.join("src.rs"), "fn main() { fixed(); }\n").unwrap();

    let verdict = block_on(checker.evaluate(&contract, &baseline, &CancelToken::new())).unwrap();

    assert!(verdict.is_met(), "{verdict:?}");
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn a_check_that_outlives_its_timeout_is_stopped() {
    let workspace = Workspace::new("timeout");
    let verdict = judge(
        &workspace,
        &contract(r#"{"id": "slow", "run": ["sh", "-c", "echo waiting; sleep 30"], "timeout_secs": 1}"#),
    );
    let ContractVerdict::Unmet { reports } = verdict else {
        panic!("a timed-out check leaves the contract unmet: {verdict:?}");
    };
    assert!(
        matches!(reports[0].outcome(), CheckOutcome::TimedOut { tail } if tail == "waiting"),
        "{:?}",
        reports[0].outcome()
    );
}

/// A check that passes only when it can see `CARGO_PKG_NAME`, which cargo sets
/// for this test process and which is not in a check's fixed baseline.
fn sees_package_name() -> TaskContract {
    contract(r#"{"id": "env", "run": ["sh", "-c", "test \"$CARGO_PKG_NAME\" = trogonai-harness-wasmtime-host"]}"#)
}

fn judged_with(pass_env: Vec<String>, label: &str) -> ContractVerdict {
    let workspace = Workspace::new(label);
    let checker = component()
        .clone()
        .with_pass_env(pass_env)
        .checker(workspace.root.clone());
    let contract = sees_package_name();
    let baseline = block_on(checker.baseline(&contract)).expect("a baseline");
    block_on(checker.evaluate(&contract, &baseline, &CancelToken::new())).expect("a verdict")
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn a_passed_through_variable_reaches_the_check() {
    let verdict = judged_with(vec!["CARGO_PKG_NAME".to_owned()], "pass-env");
    assert!(matches!(verdict, ContractVerdict::Met { .. }), "{verdict:?}");
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn an_unnamed_variable_does_not_reach_the_check() {
    let verdict = judged_with(Vec::new(), "no-pass-env");
    assert!(matches!(verdict, ContractVerdict::Unmet { .. }), "{verdict:?}");
}
