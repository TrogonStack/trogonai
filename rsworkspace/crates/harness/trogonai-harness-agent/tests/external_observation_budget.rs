//! External data consumes context even when it is not a user or tool message.
use trogonai_harness_agent::prompt_context::{SelectRecentContextOptions, select_recent_context};
use trogonai_harness_session::compaction::estimate_history_turn_tokens;
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::{AssistantHistoryTurn, ExecutionMemory, HistoryTurn, UserTurn};

fn history(with_data: bool) -> HistoryTurn {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect"), "done");
    if with_data {
        turn.execution = ExecutionMemory {
            external_observations: vec![PersistedExternalObservation {
                after_tool_steps: 0,
                observation: ExternalObservation {
                    producer: "producer".into(),
                    subscription: "watch".into(),
                    generation: 1,
                    delivery: "event".into(),
                    position: 1,
                    text: "external observation payload ".repeat(500),
                },
            }],
            ..ExecutionMemory::default()
        };
    }
    HistoryTurn::Assistant(Box::new(turn))
}

#[test]
fn retained_context_accounts_for_external_data_in_its_measured_exchange_cost() {
    let baseline = select_recent_context(&[history(false)], 100_000, None, SelectRecentContextOptions::default());
    let observed = select_recent_context(&[history(true)], 100_000, None, SelectRecentContextOptions::default());
    assert!(
        observed.newest_exchange_tokens > baseline.newest_exchange_tokens + 1000,
        "external data must consume the retained context budget: base={}, observed={}",
        baseline.newest_exchange_tokens,
        observed.newest_exchange_tokens
    );
}

#[test]
fn persisted_history_estimates_include_external_data_in_the_turn_budget() {
    assert!(
        estimate_history_turn_tokens(&history(true)) > estimate_history_turn_tokens(&history(false)) + 1000,
        "durable external data cannot evade the history budget"
    );
}
