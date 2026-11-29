use std::sync::Mutex;

use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::EffortName;

use super::*;

#[derive(Clone, Default)]
struct Capture {
    statuses: std::sync::Arc<Mutex<Vec<SubagentStatus>>>,
}

impl ProgressSink for Capture {
    fn publish(&self, status: &SubagentStatus) {
        self.statuses.lock().expect("capture lock").push(status.clone());
    }
}

#[test]
fn status_publisher_throttles_unchanged_metrics() {
    let capture = Capture::default();
    let mut publisher = StatusPublisher::with_fallback(&Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("openai/gpt-5.5").expect("model"),
        effort: ReasoningEffort::Named(EffortName::new("high").expect("effort")),
        fast_mode: false,
        conversation_language: trogonai_harness_types::config::ConversationLanguage::default(),
    })
    .with_sink(
        Box::new(capture.clone()),
        "openai/gpt-5.5".to_owned(),
        ReasoningEffort::Named(EffortName::new("high").expect("effort")),
        Some(100_000),
    );

    publisher.tick(Snapshot { input_tokens: 12_000 }, UnixMillis::new(1_000));
    publisher.tick(Snapshot { input_tokens: 12_000 }, UnixMillis::new(2_000));
    publisher.tick(Snapshot { input_tokens: 13_000 }, UnixMillis::new(2_001));
    publisher.tick(Snapshot { input_tokens: 13_000 }, UnixMillis::new(2_250));

    let published = capture.statuses.lock().expect("capture lock");
    assert_eq!(published.len(), 2);
    assert_eq!(published[1].model, "openai/gpt-5.5");
    assert_eq!(
        published[1].effort,
        ReasoningEffort::Named(EffortName::new("high").expect("effort"))
    );
    assert_eq!(published[1].input_tokens, 13_000);
    assert_eq!(published[1].context_window, Some(100_000));
}
