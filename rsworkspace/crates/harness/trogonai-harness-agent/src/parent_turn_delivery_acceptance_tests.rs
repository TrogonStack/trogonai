use super::loop_recovery_acceptance_tests::{
    RunControls, ScriptedRecovery, StoredTurn, run_recording_with_controls, terminal,
};
use super::*;
use std::cell::RefCell;

use crate::runtime_deps::ParentTurnDeliveryAck;

const CHILD_REPORT: &str = "The child finished the migration.";

fn a_delivery() -> ParentTurnDeliveryAck {
    ParentTurnDeliveryAck {
        child_id: "child".into(),
        target_session_id: "parent".into(),
        through_sequence: 1,
        delivery_id: "delivery-1".into(),
        start_offset: 0,
        end_offset: 10,
        total_bytes: 10,
        discovery_start_offset: None,
        discovery_next_offset: None,
    }
}

/// A child with one report, which it stops offering once the report is acknowledged.
#[derive(Default)]
struct OneChildReport {
    acknowledged: RefCell<Vec<Vec<ParentTurnDeliveryAck>>>,
}

#[async_trait(?Send)]
impl ParentTurnContext for OneChildReport {
    async fn prepare(&self) -> Option<PreparedParentTurnContext> {
        if !self.acknowledged.borrow().is_empty() {
            return None;
        }
        Some(PreparedParentTurnContext {
            content: CHILD_REPORT.into(),
            acknowledgements: vec![a_delivery()],
        })
    }

    async fn acknowledge(&self, acknowledgements: &[ParentTurnDeliveryAck]) {
        self.acknowledged.borrow_mut().push(acknowledgements.to_vec());
    }
}

fn run_with_parent(provider: &Arc<ScriptedRecovery>, parent: &OneChildReport) -> Result<(), TurnExecutionError> {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    run_recording_with_controls(
        &rig,
        &config,
        &a_named_job(),
        provider,
        &storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: Some(parent),
            usage: None,
            telemetry: None,
        },
    )
}

fn times_carried(request: &ProviderRequest) -> usize {
    request
        .messages
        .iter()
        .filter_map(Message::content)
        .map(|content| content.matches(CHILD_REPORT).count())
        .sum()
}

fn carried_the_report(request: &ProviderRequest) -> bool {
    times_carried(request) > 0
}

#[test]
fn a_parent_turn_acknowledges_the_child_report_its_request_carried() {
    let provider = ScriptedRecovery::with(vec![terminal("Noted.")]);
    let parent = OneChildReport::default();

    run_with_parent(&provider, &parent).unwrap();

    assert!(carried_the_report(&provider.requests()[0]));
    assert_eq!(*parent.acknowledged.borrow(), vec![vec![a_delivery()]]);
}

#[test]
fn a_request_the_provider_refused_leaves_the_child_report_for_the_next_turn() {
    let provider = ScriptedRecovery::with(vec![vec![Err(ProviderError::BadRequest(
        "the request was rejected".into(),
    ))]]);
    let parent = OneChildReport::default();

    let _ = run_with_parent(&provider, &parent);

    assert!(carried_the_report(&provider.requests()[0]));
    assert!(parent.acknowledged.borrow().is_empty());
}

#[test]
fn the_step_after_the_one_that_showed_a_child_report_keeps_it_in_history_without_showing_it_again() {
    let calling = ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("peek", "peek_file")],
        ..answering(None, FinishReason::ToolCalls)
    };
    let provider = ScriptedRecovery::with(vec![
        vec![Ok(StreamEvent::Finished(Box::new(calling)))],
        terminal("Noted."),
    ]);
    let parent = OneChildReport::default();

    run_with_parent(&provider, &parent).unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(times_carried(&requests[0]), 1);
    assert_eq!(
        times_carried(&requests[1]),
        1,
        "the report rides in the turn's history once"
    );
    assert_eq!(*parent.acknowledged.borrow(), vec![vec![a_delivery()]]);
}
