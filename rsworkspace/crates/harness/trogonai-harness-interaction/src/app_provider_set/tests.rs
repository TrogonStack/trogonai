use super::*;
use trogonai_harness_config::configured_provider::Registry;

struct App {
    routes: ProviderSet<'static>,
}

impl HasProviderSet for App {
    fn provider_set(&self) -> &ProviderSet<'_> {
        &self.routes
    }
}

#[test]
fn provider_set_selects_each_route_and_permission_reviewer() {
    let mut gateway = ProviderBundle::new();
    gateway.permission_reviewer = Some(PermissionReviewerProvider::Gateway);
    let app = App {
        routes: ProviderSet::gateway_only(gateway),
    };
    assert_eq!(
        permission_reviewer_provider(&app, ProviderId::Gateway),
        Some(PermissionReviewerProvider::Gateway)
    );
    assert_eq!(permission_reviewer_provider(&app, ProviderId::Codex), None);
}

#[test]
fn provider_set_selects_configured_routes_through_the_bundle_factory() {
    let registry = Registry::parse_json(
            r#"{"local":{"protocol":"openai-chat-completions","base_url":"http://127.0.0.1:1234/v1","auth":{"type":"none"}}}"#,
        )
        .expect("configured provider registry");
    let routes = ProviderSet::native(ProviderBundle::new(), ProviderBundle::new(), ProviderBundle::new())
        .with_definitions(&registry);
    let provider = ProviderId::parse("local").expect("configured provider id");
    let bundle = routes.select_configured(provider).expect("configured bundle");
    assert_eq!(bundle.provider_id().label(), "local");
    assert_eq!(bundle.spec().base_url, "http://127.0.0.1:1234/v1");
}
