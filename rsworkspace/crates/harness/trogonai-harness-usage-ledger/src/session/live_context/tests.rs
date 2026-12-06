use std::sync::Arc;

use crate::session::ledger::Ledger;
use trogonai_harness_host::memory::FixedClock;

use super::*;

#[test]
fn newer_sequence_wins_over_an_older_one() {
    let mut state = LiveContextState::default();
    state.observe(
        2,
        ProviderUsage {
            input_tokens: Some(30),
            output_tokens: Some(7),
            ..ProviderUsage::default()
        },
    );
    state.observe(
        1,
        ProviderUsage {
            input_tokens: Some(1),
            output_tokens: Some(1),
            ..ProviderUsage::default()
        },
    );
    let mut ledger = Ledger::fresh(Arc::new(FixedClock::new()));
    assert_eq!(
        state.snapshot(&mut ledger),
        Some(LiveContextSnapshot {
            used: 37,
            complete_cost: Some(0.0),
        })
    );
    let _ = ledger.snapshot();
}

#[test]
fn partial_usage_does_not_publish_a_snapshot() {
    let mut state = LiveContextState::default();
    state.observe(
        1,
        ProviderUsage {
            input_tokens: Some(40),
            output_tokens: None,
            ..ProviderUsage::default()
        },
    );
    let mut ledger = Ledger::fresh(Arc::new(FixedClock::new()));
    assert!(state.snapshot(&mut ledger).is_none());
    let _ = ledger.snapshot();
}
