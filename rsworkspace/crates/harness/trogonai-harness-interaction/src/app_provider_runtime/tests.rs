use super::*;

struct TestApp {
    provider_selection: Runtime,
}

impl HasProviderSelection for TestApp {
    fn provider_selection(&self) -> &Runtime {
        &self.provider_selection
    }

    fn provider_selection_mut(&mut self) -> &mut Runtime {
        &mut self.provider_selection
    }
}

#[derive(Debug)]
struct RecordingPool;

impl GatewayHttpPool for RecordingPool {
    fn warm_async(self: Arc<Self>, _url: &str) {}
}

#[test]
fn provider_runtime_adopts_an_owned_selection_without_a_fallible_publication() {
    let mut runtime = Runtime::new();
    runtime.adopt_owned(ProviderId::Gateway, "gateway/model");
    assert_eq!(runtime.selection().provider, ProviderId::Gateway);
    assert_eq!(runtime.selection().model, "gateway/model");

    runtime.adopt_owned(ProviderId::Codex, "gpt-model");
    assert_eq!(runtime.selection().provider, ProviderId::Codex);
    assert_eq!(runtime.selection().model, "gpt-model");
}

#[test]
fn provider_runtime_helpers_read_and_replace_through_the_app_surface() {
    let mut app = TestApp {
        provider_selection: Runtime::new(),
    };
    replace_selection(&mut app, ProviderId::Grok, "grok-2");
    assert_eq!(provider(&app), ProviderId::Grok);
    assert_eq!(model(&app), "grok-2");
    replace_model(&mut app, "grok-3");
    assert_eq!(provider(&app), ProviderId::Grok);
    assert_eq!(model(&app), "grok-3");
}

#[test]
fn validated_selection_rejects_an_empty_model_slug() {
    let selection = BorrowedSelection {
        provider: ProviderId::Gateway,
        model: "",
    };
    assert!(validated_selection(selection).is_err());
}

#[test]
fn ensure_gateway_http_pool_installs_once_and_leaves_creation_to_the_host() {
    let mut runtime = Runtime::new();
    let mut created = 0;
    runtime.ensure_gateway_http_pool(|| {
        created += 1;
        Some(Arc::new(RecordingPool) as Arc<dyn GatewayHttpPool>)
    });
    runtime.ensure_gateway_http_pool(|| {
        created += 1;
        Some(Arc::new(RecordingPool) as Arc<dyn GatewayHttpPool>)
    });
    assert_eq!(created, 1);
    assert!(runtime.gateway_http_pool().is_some());
}
