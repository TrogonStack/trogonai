use super::*;

#[test]
fn each_built_in_route_is_titled_with_its_own_title_model() {
    assert_eq!(title_model(ProviderId::Gateway), Some(crate::TITLE_MODEL));
    assert_eq!(title_model(ProviderId::Codex), Some(crate::CODEX_TITLE_MODEL));
    assert_eq!(title_model(ProviderId::Grok), Some(crate::GROK_TITLE_MODEL));
}

#[test]
fn a_configured_provider_spends_no_model_call_on_a_title() {
    let configured = ProviderId::parse("in-house").expect("a configured id");
    assert!(matches!(configured, ProviderId::Configured(_)));
    assert_eq!(title_model(configured), None);
}
