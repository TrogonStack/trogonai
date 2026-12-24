use super::{PropagateError, UsageCounters, turn_acknowledgement, work_to_commit};
use crate::runtime_deps::{ParentTurnDeliveryAck, ReportedUsage};
use crate::subagent_adapter::delivery_ack;
use trogonai_harness_subagent::communication::ParentAcknowledgement;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::parent_delivery_projector::{DiscoveryWindow, TurnAcknowledgement};
use trogonai_harness_types::{SessionId, WorkId};

fn reported(input: Option<u64>, output: Option<u64>) -> ReportedUsage {
    ReportedUsage { input, output }
}

#[test]
fn a_turn_still_running_its_work_files_the_frame_against_that_work() {
    let work = WorkId::new("r-work").expect("a work id");

    let filed = work_to_commit(Some(&work)).expect("the work to file against");

    assert_eq!(filed, work);
}

#[test]
fn a_turn_that_outlived_its_work_refuses_rather_than_filing_the_frame() {
    let refusal = work_to_commit(None).expect_err("a refusal");

    assert_eq!(refusal, PropagateError::StaleWork);
}

#[test]
fn a_report_carrying_both_halves_writes_both() {
    let counters = UsageCounters::default();

    counters.record(reported(Some(11), Some(22)));

    assert_eq!(counters.snapshot().total_input_tokens, 11);
    assert_eq!(counters.snapshot().total_output_tokens, 22);
}

#[test]
fn a_report_that_mentions_only_the_prompt_leaves_the_completion_alone() {
    let counters = UsageCounters::default();
    counters.record(reported(Some(11), Some(22)));

    counters.record(reported(Some(33), None));

    assert_eq!(counters.snapshot().total_input_tokens, 33);
    assert_eq!(counters.snapshot().total_output_tokens, 22);
}

#[test]
fn a_report_that_mentions_only_the_completion_leaves_the_prompt_alone() {
    let counters = UsageCounters::default();
    counters.record(reported(Some(11), Some(22)));

    counters.record(reported(None, Some(44)));

    assert_eq!(counters.snapshot().total_input_tokens, 11);
    assert_eq!(counters.snapshot().total_output_tokens, 44);
}

#[test]
fn a_report_carrying_nothing_changes_nothing() {
    let counters = UsageCounters::default();
    counters.record(reported(Some(11), Some(22)));

    counters.record(reported(None, None));

    assert_eq!(counters.snapshot().total_input_tokens, 11);
    assert_eq!(counters.snapshot().total_output_tokens, 22);
}

#[test]
fn a_later_report_replaces_the_earlier_one_rather_than_adding_to_it() {
    let counters = UsageCounters::default();
    counters.record(reported(Some(100), Some(200)));

    counters.record(reported(Some(140), Some(260)));

    assert_eq!(counters.snapshot().total_input_tokens, 140);
    assert_eq!(counters.snapshot().total_output_tokens, 260);
}

#[test]
fn a_turn_nothing_has_reported_on_has_spent_nothing() {
    let counters = UsageCounters::default();

    assert_eq!(counters.snapshot().total_input_tokens, 0);
    assert_eq!(counters.snapshot().total_output_tokens, 0);
}

fn acknowledgement(discovery: Option<DiscoveryWindow>) -> TurnAcknowledgement {
    TurnAcknowledgement {
        child_id: SessionId::new("child-1").expect("a session id"),
        target_session_id: SessionId::new("parent-1").expect("a session id"),
        delivery: ParentAcknowledgement {
            sequence: 4,
            delivery_id: OperationId::new("delivery-1").expect("a delivery id"),
            start_offset: 10,
            end_offset: 20,
            total_bytes: 30,
        },
        discovery,
    }
}

#[test]
fn a_walk_survives_the_round_trip_through_the_runtimes_flat_shape() {
    let original = acknowledgement(Some(DiscoveryWindow {
        start_offset: 1,
        next_offset: 2,
    }));

    let returned = turn_acknowledgement(&delivery_ack(&original)).expect("names trogonai issued");

    assert_eq!(returned, original);
}

#[test]
fn an_acknowledgement_that_found_nothing_round_trips_as_having_found_nothing() {
    let original = acknowledgement(None);

    let returned = turn_acknowledgement(&delivery_ack(&original)).expect("names trogonai issued");

    assert_eq!(returned, original);
    assert_eq!(returned.discovery, None);
}

#[test]
fn half_a_discovery_window_is_read_as_no_walk_rather_than_as_a_failure() {
    let mut flat = delivery_ack(&acknowledgement(Some(DiscoveryWindow {
        start_offset: 1,
        next_offset: 2,
    })));
    flat.discovery_next_offset = None;

    let returned = turn_acknowledgement(&flat).expect("a walk half written is still a delivery");

    assert_eq!(returned.discovery, None);
    assert_eq!(returned.delivery.sequence, 4);
}

#[test]
fn a_delivery_named_by_something_trogonai_never_issued_is_refused() {
    let mut flat = delivery_ack(&acknowledgement(None));
    flat.delivery_id = String::new();

    assert_eq!(turn_acknowledgement(&flat), None);
}

#[test]
fn an_acknowledgement_addressed_to_no_session_is_refused() {
    let mut flat = delivery_ack(&acknowledgement(None));
    flat.target_session_id = String::new();

    assert_eq!(turn_acknowledgement(&flat), None);
}

#[test]
fn every_offset_the_contract_carries_is_the_one_the_projector_gets_back() {
    let flat = ParentTurnDeliveryAck {
        child_id: "child-2".to_owned(),
        target_session_id: "parent-2".to_owned(),
        through_sequence: 9,
        delivery_id: "delivery-2".to_owned(),
        start_offset: 100,
        end_offset: 200,
        total_bytes: 300,
        discovery_start_offset: Some(7),
        discovery_next_offset: Some(8),
    };

    let returned = turn_acknowledgement(&flat).expect("names trogonai issued");

    assert_eq!(returned.child_id.as_str(), "child-2");
    assert_eq!(returned.target_session_id.as_str(), "parent-2");
    assert_eq!(returned.delivery.sequence, 9);
    assert_eq!(returned.delivery.delivery_id.as_str(), "delivery-2");
    assert_eq!(returned.delivery.start_offset, 100);
    assert_eq!(returned.delivery.end_offset, 200);
    assert_eq!(returned.delivery.total_bytes, 300);
    assert_eq!(
        returned.discovery,
        Some(DiscoveryWindow {
            start_offset: 7,
            next_offset: 8,
        })
    );
}
