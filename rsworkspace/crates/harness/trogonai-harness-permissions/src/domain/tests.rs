use super::*;

#[test]
fn a_host_is_lowercased_and_prefixed() {
    assert_eq!(
        DomainPattern::parse("Example.COM").unwrap().as_str(),
        "domain:example.com"
    );
    assert_eq!(
        DomainPattern::parse("domain:example.com.").unwrap().as_str(),
        "domain:example.com",
        "the root dot names the same host"
    );
}

#[test]
fn anything_that_is_not_a_bare_host_is_refused() {
    for raw in [
        "",
        "https://example.com",
        "example.com/path",
        "*.example.com",
        "exa?mple.com",
        "example.com:443",
        "example..com",
        ".example.com",
        "exam ple.com",
        "example.com\\x",
    ] {
        assert_eq!(DomainPattern::parse(raw), Err(DomainPatternError::Host), "{raw}");
    }
}

#[test]
fn an_ipv6_literal_survives_only_if_it_parses() {
    assert_eq!(DomainPattern::parse("[::1]").unwrap().as_str(), "domain:[::1]");
    for raw in ["[]", "[::1", "[::1%eth0]", "[gg::1]", "[::FFFF:1.2.3.4]"] {
        assert_eq!(DomainPattern::parse(raw), Err(DomainPatternError::Host), "{raw}");
    }
}

#[test]
fn a_url_yields_the_host_it_would_reach() {
    assert_eq!(
        DomainPattern::from_url("https://Example.com:8443/a?b=1#c")
            .unwrap()
            .as_str(),
        "domain:example.com"
    );
    assert_eq!(
        DomainPattern::from_url("https://[::1]:8443/a").unwrap().as_str(),
        "domain:[::1]"
    );
    for raw in [
        "example.com",
        "https://",
        "https:///path",
        "https://user:pass@example.com",
    ] {
        assert_eq!(DomainPattern::from_url(raw), Err(DomainPatternError::Url), "{raw}");
    }
}

#[test]
fn only_the_canonical_spelling_is_accepted_as_a_stored_rule() {
    assert!(DomainPattern::is_canonical("domain:example.com"));
    for raw in [
        "example.com",
        "domain:Example.com",
        "domain:example.com.",
        "domain:*.example.com",
        "domain:",
    ] {
        assert!(!DomainPattern::is_canonical(raw), "{raw}");
    }
}
