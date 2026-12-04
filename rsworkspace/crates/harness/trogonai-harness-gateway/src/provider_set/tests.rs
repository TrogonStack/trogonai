use super::*;

#[test]
fn provider_set_selects_each_provider_route() {
    let flags = ByProvider::new(
        RouteCapabilities {
            trogonai_search: true,
            vision_fallback: true,
        },
        RouteCapabilities::default(),
        RouteCapabilities::default(),
    );
    assert!(select(&flags, ProviderId::Gateway).expect("gateway").trogonai_search);
    assert!(!select(&flags, ProviderId::Codex).expect("codex").trogonai_search);
    assert_eq!(empty_model_capabilities("any"), Capabilities::default());
    assert_eq!(
        ByProvider::gateway_only(AuthStrategy::Vercel)
            .get(ProviderId::Gateway)
            .expect("gateway slot"),
        &Some(AuthStrategy::Vercel)
    );
}
