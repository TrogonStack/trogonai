use super::*;

#[test]
fn write_network_record_body_renders_completed_and_failed_outcomes() {
    let completed = ProviderCompletion {
        finish_reason: Some(FinishReason::Stop),
        generation_id: trogonai_harness_types::GenerationId::parse("gen_01234567890123456789012345").ok(),
        served_provider: trogonai_harness_types::ServedProvider::parse("bedrock").ok(),
        usage: ProviderUsage {
            input_tokens: Some(1240),
            output_tokens: Some(56),
            cache_read_tokens: Some(900),
            ..ProviderUsage::default()
        },
        ..ProviderCompletion::default()
    };
    assert_eq!(
        write_network_record_body("gateway", "kimi-k3", 812, NetworkStreamOutcome::Completed(&completed),),
        "provider: gateway · model: kimi-k3 · 812ms\n\
             finish: stop · generation: gen_01234567890123456789012345 · served-by: bedrock\n\
             tokens: 1240 in · 56 out · 900 cache-read"
    );

    assert_eq!(
        write_network_record_body(
            "codex",
            "gpt-5.2",
            1503,
            NetworkStreamOutcome::Failed {
                kind: ProviderStreamFailureKind::RateLimited,
                retry_after_seconds: Some(4),
            },
        ),
        "provider: codex · model: gpt-5.2 · 1503ms\nfailed: rate_limited · retry after: 4s"
    );
}

#[test]
fn write_network_record_body_omits_absent_finish_reason_and_generation() {
    let completed = ProviderCompletion::default();
    assert_eq!(
        write_network_record_body("gateway", "m", 0, NetworkStreamOutcome::Completed(&completed),),
        "provider: gateway · model: m · 0ms\nfinish: unknown"
    );
}
