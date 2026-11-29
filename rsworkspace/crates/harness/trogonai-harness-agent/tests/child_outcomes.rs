//! Child failures and interruptions cannot claim successful completion.

use trogonai_harness_agent::subagent_adapter::run_outcome;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;

#[test]
fn failed_interrupted_and_unfinished_children_do_not_claim_completion() {
    for (outcome, expected) in [
        (Some(TurnPresentationOutcome::Failed), ServiceError::ProviderFailed),
        (Some(TurnPresentationOutcome::Interrupted), ServiceError::Cancelled),
        (None, ServiceError::ProviderFailed),
    ] {
        assert_eq!(run_outcome(outcome), Err(expected));
    }
}

#[test]
fn successful_and_paused_children_keep_their_distinct_outcomes() {
    assert_eq!(
        run_outcome(Some(TurnPresentationOutcome::Completed)),
        Ok(RunOutcome::Completed)
    );
    assert_eq!(
        run_outcome(Some(TurnPresentationOutcome::Paused)),
        Ok(RunOutcome::Paused)
    );
}
