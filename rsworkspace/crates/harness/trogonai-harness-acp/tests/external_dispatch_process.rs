#![allow(clippy::expect_used, clippy::panic)]
//! Cross-process dispatch faults over native journals and an independent IPC service.
//!
//! Tool intent is seeded through the public journal. These tests prove the
//! ExternalInbox dispatch seam, not a complete actual-tool or guest E1 journey.

#![cfg(unix)]

#[path = "support/external_dispatch_process.rs"]
mod support;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{DispatchState, ExternalTransportError};
use trogonai_harness_host::handoff::HandoffStore;

use support::{Boundary, Fixture, ServiceMode};

#[test]
#[ignore = "subprocess-only owned service helper"]
fn controlled_service_process() {
    support::service_helper();
}

#[test]
#[ignore = "subprocess-only native client helper"]
fn durable_client_process() {
    support::client_helper();
}

#[test]
fn killed_clients_reconcile_each_physical_dispatch_boundary_without_a_second_effect() {
    for boundary in Boundary::CRASHES {
        let mut fixture = Fixture::new(ServiceMode::Idempotent);
        let mut original = fixture.client("original", "crash", boundary, None);
        fixture.wait_stage("original", boundary.stage());
        let original_epoch = fixture.stage_epoch("original");
        let expected = match boundary {
            Boundary::IntentBeforeSend => DispatchState::Prepared,
            Boundary::AcceptedResultBeforeApplication => DispatchState::Completed,
            _ => DispatchState::Attempted,
        };
        let accepted_remotely = matches!(
            boundary,
            Boundary::RemoteAcceptanceBeforeReply
                | Boundary::ReplyBeforeLocalReceipt
                | Boundary::AcceptedResultBeforeApplication
        );
        assert_eq!(
            fixture.persisted_table()["effects"],
            json!(usize::from(accepted_remotely)),
            "the independent service table describes actual effects before client loss"
        );
        original.kill_and_reap();
        fixture.release_service_reply();
        assert_eq!(fixture.epoch(), original_epoch);
        assert_eq!(fixture.dispatch_state(), expected);
        let original_receipt = block_on(fixture.inbox().pending())
            .expect("inspect durable inputs without execution")
            .first()
            .map(|pending| serde_json::to_value(&pending.receipt).expect("receipt JSON"));
        assert_eq!(
            original_receipt.is_some(),
            boundary == Boundary::AcceptedResultBeforeApplication
        );

        if let Some(receipt) = &original_receipt {
            assert_eq!(
                *receipt,
                fixture.original_result_receipt(),
                "the reopened native receipt equals the exact API receipt whose process reply was lost"
            );
        }
        let table = fixture.inspect_service();
        assert_eq!(table, fixture.persisted_table());
        if boundary == Boundary::RemoteAcceptanceBeforeReply {
            fixture.restart_service();
            assert_eq!(fixture.inspect_service()["effects"], json!(1));
        }
        let mut recovered = fixture.client("successor", "recover", Boundary::None, Some(original_epoch));
        recovered.wait_success();
        let report = fixture.report("successor");
        assert_ne!(original.id(), recovered.id());
        assert_eq!(report["pid"], json!(recovered.id()));
        assert!(report["epoch"].as_u64().expect("confirmed epoch") > original_epoch);
        assert_eq!(report["recorded_results"], json!(1));
        assert_eq!(report["pending_after"], json!(0));
        if let Some(original_receipt) = original_receipt {
            assert_eq!(report["receipt"], original_receipt);
        }
        assert_eq!(fixture.dispatch_state(), DispatchState::Completed);
        assert!(
            block_on(fixture.inbox().pending())
                .expect("terminal pending check")
                .is_empty()
        );
        let table = fixture.inspect_service();
        assert_eq!(table["effects"], json!(1));
        assert_eq!(table["dispatches"], json!(1));
        assert_eq!(table["operations"].as_object().expect("service operations").len(), 1);
        println!(
            "{}",
            json!({"scenario":boundary.stage(),"intent_origin":"seeded-public-journal","original_pid":original.id(),"successor_pid":recovered.id(),"service_effects":table["effects"],"service_dispatches":table["dispatches"],"service_lookups":table["lookups"],"recorded_results":report["recorded_results"]})
        );
        fixture.stop_service();
    }
}

#[test]
fn an_unknown_status_from_a_non_idempotent_service_never_authorizes_resending() {
    {
        let mut control = Fixture::new(ServiceMode::UnknownNonIdempotent);
        let first = control
            .dispatch_service(&support::operation())
            .expect("first independent effect");
        let second = control
            .dispatch_service(&support::operation())
            .expect("non-idempotent repeated effect");
        assert_eq!(first.operation, second.operation);
        assert_eq!(
            control.inspect_service()["effects"],
            json!(2),
            "fixture must detect a repeated effect rather than deduplicate it for the client"
        );
        control.stop_service();
    }
    let mut fixture = Fixture::new(ServiceMode::UnknownNonIdempotent);
    let mut original = fixture.client("original", "crash", Boundary::RemoteAcceptanceBeforeReply, None);
    fixture.wait_stage("original", Boundary::RemoteAcceptanceBeforeReply.stage());
    let epoch = fixture.stage_epoch("original");
    assert_eq!(fixture.persisted_table()["effects"], json!(1));
    original.kill_and_reap();
    fixture.release_service_reply();
    let mut successor = fixture.client("successor", "unknown", Boundary::None, Some(epoch));
    successor.wait_success();
    let report = fixture.report("successor");
    assert_eq!(
        report["state"],
        serde_json::to_value(DispatchState::Indeterminate).expect("state JSON")
    );
    assert_eq!(report["pending"], json!(0));
    assert_eq!(report["ambiguous_calls"], json!(1));
    let table = fixture.inspect_service();
    assert_eq!(table["effects"], json!(1));
    assert_eq!(table["dispatches"], json!(1));
    assert_eq!(table["lookups"], json!(2));
    assert_eq!(fixture.dispatch_state(), DispatchState::Indeterminate);
    println!(
        "{}",
        json!({"scenario":"unknown-non-idempotent","service_effects":table["effects"],"service_dispatches":table["dispatches"],"service_lookups":table["lookups"],"local_state":report["state"]})
    );
    fixture.stop_service();
}

#[test]
fn the_independent_service_retains_exact_identity_and_refuses_changed_request_or_digest() {
    let mut fixture = Fixture::new(ServiceMode::Idempotent);
    let operation = support::operation();
    let first = fixture.dispatch_service(&operation).expect("actual IPC acceptance");
    assert_eq!(fixture.dispatch_service(&operation), Ok(first.clone()));
    let mut changed = operation.clone();
    changed.call.arguments_json = r#"{"value":"different"}"#.to_owned();
    assert_eq!(
        fixture.dispatch_service(&changed),
        Err(ExternalTransportError::Conflict)
    );
    changed = operation.clone();
    changed.request_digest = trogonai_harness_types::ContentHash::of(b"different admitted request");
    assert_eq!(
        fixture.dispatch_service(&changed),
        Err(ExternalTransportError::Conflict)
    );
    fixture.restart_service();
    assert_eq!(fixture.dispatch_service(&operation), Ok(first));
    let table = fixture.inspect_service();
    assert_eq!(table["effects"], json!(1));
    assert_eq!(table["dispatches"], json!(5));
    fixture.stop_service();
}

#[test]
fn a_successor_fences_a_live_process_before_new_send_and_preserves_an_already_sent_effect() {
    for boundary in [Boundary::AttemptedBeforeSend, Boundary::ReplyBeforeLocalReceipt] {
        let mut fixture = Fixture::new(ServiceMode::Idempotent);
        let mut original = fixture.client("original", "fenced", boundary, None);
        fixture.wait_stage("original", boundary.stage());
        let source_epoch = fixture.stage_epoch("original");
        let store = fixture.store();
        let intervening = block_on(store.claim(support::claim_request("intervening", Some(source_epoch))))
            .expect("actual cross-process successor claim");
        assert!(intervening.epoch().get() > source_epoch);
        fixture.release_client("original");
        original.wait_success();
        assert_eq!(fixture.report("original")["fenced"], json!(true));
        let expected_before_recovery = usize::from(boundary == Boundary::ReplyBeforeLocalReceipt);
        assert_eq!(fixture.inspect_service()["effects"], json!(expected_before_recovery));
        let inbox = ExternalInbox::new(store.clone(), support::journal_id(), support::producer());
        assert!(
            block_on(inbox.pending())
                .expect("fenced process did not apply data")
                .is_empty()
        );
        let mut successor = fixture.client("successor", "recover", Boundary::None, Some(intervening.epoch().get()));
        successor.wait_success();
        assert_eq!(fixture.report("successor")["recorded_results"], json!(1));
        let table = fixture.inspect_service();
        assert_eq!(table["effects"], json!(1));
        assert_eq!(table["dispatches"], json!(1));
        println!(
            "{}",
            json!({"scenario":"live-successor-fence","paused_at":boundary.stage(),"source_epoch":source_epoch,"intervening_epoch":intervening.epoch().get(),"service_effects":table["effects"],"service_dispatches":table["dispatches"]})
        );
        fixture.stop_service();
    }
}
