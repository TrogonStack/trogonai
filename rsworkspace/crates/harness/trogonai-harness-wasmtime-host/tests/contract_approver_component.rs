//! Model-proposed contracts through the real `contract-approver` component.
//!
//! These need `target/components/trogonai-contract-approver.wasm`, which
//! `mise run harness:component-contract-approver` builds, and for the import refusal
//! `target/components/trogonai-contract-checker.wasm`. They are ignored by
//! default for that reason; run them with `--ignored` after building both.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_host::ApprovalDecision;
use trogonai_harness_host_native::contract_approver::ContractApproverComponent;
use trogonai_harness_types::contract::TaskContract;

fn component(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../../target/components/{name}"))
}

fn approver() -> ContractApproverComponent {
    ContractApproverComponent::from_file(&component("trogonai-contract-approver.wasm"))
        .expect("needs target/components/trogonai-contract-approver.wasm")
}

fn draft(program: &str, protect: &str, attempts: u8) -> TaskContract {
    TaskContract::from_json(&format!(
        r#"{{"id": "d", "goal": "the parser passes", "max_attempts": {attempts},
            "checks": [{{"id": "t", "run": ["{program}", "test"]}}], "protect": [{protect}]}}"#
    ))
    .unwrap()
}

#[test]
#[ignore = "needs target/components/trogonai-contract-approver.wasm"]
fn the_reference_approver_approves_a_bounded_contract() {
    let decision = block_on(approver().approver().review(&draft("cargo", r#""tests/**""#, 3)));
    assert_eq!(decision, Some(ApprovalDecision::Approve));
}

#[test]
#[ignore = "needs target/components/trogonai-contract-approver.wasm"]
fn the_reference_approver_denies_an_unlisted_program() {
    let decision = block_on(approver().approver().review(&draft("sh", r#""tests/**""#, 3)));
    let Some(ApprovalDecision::Deny { reason }) = decision else {
        panic!("a shell check is not an approved tool: {decision:?}");
    };
    assert!(reason.contains("`sh`"), "{reason}");
}

#[test]
#[ignore = "needs target/components/trogonai-contract-approver.wasm"]
fn the_reference_approver_denies_a_contract_that_protects_nothing() {
    let decision = block_on(approver().approver().review(&draft("cargo", "", 3)));
    assert!(matches!(decision, Some(ApprovalDecision::Deny { .. })), "{decision:?}");
}

#[test]
#[ignore = "needs target/components/trogonai-contract-checker.wasm"]
fn an_approver_importing_anything_is_refused() {
    // The checker imports process and workspace reads; as an approver it must
    // not instantiate, and a review through it is no answer at all.
    let impostor = ContractApproverComponent::from_file(&component("trogonai-contract-checker.wasm")).unwrap();
    assert!(impostor.ready().is_err());
    assert_eq!(
        block_on(impostor.approver().review(&draft("cargo", r#""tests/**""#, 3))),
        None
    );
}

#[test]
fn a_component_that_does_not_compile_is_no_answer() {
    let broken = ContractApproverComponent::from_bytes(b"not a component".to_vec()).unwrap();
    assert!(broken.ready().is_err());
    assert_eq!(
        block_on(broken.approver().review(&draft("cargo", r#""tests/**""#, 3))),
        None
    );
}
