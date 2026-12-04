use super::*;

#[test]
fn a_comma_list_is_trimmed_and_keeps_the_gateways_mixed_case_slugs() {
    let order = ProviderOrder::parse_list(" azure, vertexAnthropic ,bedrock")
        .expect("valid list")
        .expect("names providers");
    let slugs: Vec<&str> = order.slugs().iter().map(ProviderSlug::as_str).collect();
    assert_eq!(slugs, ["azure", "vertexAnthropic", "bedrock"]);
}

#[test]
fn a_blank_list_names_nobody() {
    assert_eq!(ProviderOrder::parse_list("  ,  "), Ok(None));
}

#[test]
fn a_bad_slug_a_repeat_or_too_many_providers_are_refused() {
    assert_eq!(
        ProviderOrder::parse_list("azure,Bad Slug"),
        Err(ProviderRoutingError::Slug)
    );
    assert_eq!(ProviderOrder::parse_list("-azure"), Err(ProviderRoutingError::Slug));
    assert_eq!(
        ProviderOrder::parse_list("azure,azure"),
        Err(ProviderRoutingError::Duplicate("azure".to_owned()))
    );
    assert_eq!(
        ProviderOrder::parse_list("a,b,c,d,e,f,g,h,i"),
        Err(ProviderRoutingError::TooMany)
    );
    let long = "a".repeat(MAX_PROVIDER_SLUG_BYTES + 1);
    assert_eq!(ProviderSlug::parse(&long), Err(ProviderRoutingError::Slug));
}

#[test]
fn routing_only_rides_on_gateway_turns() {
    let routing = ProviderRouting::new(ProviderOrder::from_slugs(["bedrock"]).expect("valid"), true);
    assert_eq!(routing.for_provider(ProviderId::Gateway), routing);
    assert!(routing.for_provider(ProviderId::Codex).is_gateway_default());
}

#[test]
fn launch_flags_replace_only_what_they_state() {
    let base = ProviderRouting::new(ProviderOrder::from_slugs(["azure"]).expect("valid"), true);
    let mut flags = ProviderRoutingOverride::default();
    assert_eq!(flags.applied_to(&base), base);

    flags.set_order(ProviderOrder::from_slugs(["bedrock"]).expect("valid"));
    assert_eq!(
        flags.applied_to(&base),
        ProviderRouting::new(ProviderOrder::from_slugs(["bedrock"]).expect("valid"), true)
    );
    assert_eq!(flags.set_strict(false), Ok(()));
    assert_eq!(flags.set_strict(true), Err(ConflictingStrictnessError));
    assert!(!flags.applied_to(&base).strict());
}

#[test]
fn a_served_provider_is_bounded_and_printable() {
    assert_eq!(
        ServedProvider::parse("bedrock").map(|p| p.as_str().to_owned()),
        Ok("bedrock".to_owned())
    );
    assert!(ServedProvider::parse("").is_err());
    assert!(ServedProvider::parse("has space").is_err());
    assert!(ServedProvider::parse(&"x".repeat(MAX_SERVED_PROVIDER_BYTES + 1)).is_err());
}
