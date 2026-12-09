use super::*;

fn reported(input: u64, output: u64) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: Some(input),
        ..ProviderUsage::default()
    }
}

#[test]
fn a_session_counts_input_and_output_and_not_the_cache_breakdown() {
    let tokens = SessionTokens::starting_at(100);
    tokens.add(reported(700, 300));
    tokens.add(ProviderUsage::default());
    assert_eq!(tokens.spent(), 1100);
}

#[test]
fn a_resumed_session_starts_from_every_reply_it_persisted() {
    let mut replies = ReplyUsageState::default();
    for byte in [1, 2] {
        replies
            .record(trogonai_harness_session::reply_usage::ReplyUsage {
                id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([byte; 16]),
                usage: reported(700, 300),
            })
            .expect("distinct receipts");
    }
    assert_eq!(SessionTokens::from_persisted(&replies).spent(), 2000);
    assert_eq!(SessionTokens::from_persisted(&ReplyUsageState::default()).spent(), 0);
}
