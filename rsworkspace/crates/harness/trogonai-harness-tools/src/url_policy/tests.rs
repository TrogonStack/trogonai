use super::*;

fn follow(current: &ValidatedUrl, location: &str) -> ValidatedUrl {
    match redirect_target(current, location) {
        Ok(Redirect::Follow(target)) => *target,
        other => panic!("expected a followed redirect, got {other:?}"),
    }
}

#[test]
fn a_url_that_is_not_a_fetchable_url_is_refused_before_anything_is_resolved() {
    assert_eq!(
        normalize("ftp://example.com/file"),
        Err(UrlRejectionError::UnsupportedScheme)
    );
    assert_eq!(
        normalize("https://token@example.com/private"),
        Err(UrlRejectionError::CredentialedUrl)
    );
    assert_eq!(
        normalize("https://intranet/path"),
        Err(UrlRejectionError::SingleLabelHost)
    );
    assert_eq!(normalize(""), Err(UrlRejectionError::EmptyUrl));
    assert_eq!(
        normalize(&"a".repeat(MAX_URL_BYTES + 1)),
        Err(UrlRejectionError::UrlTooLong)
    );
}

#[test]
fn a_host_is_lowercased_rooted_and_read_as_ascii_or_it_is_refused() {
    let normalized = normalize("http://Example.COM./docs?q=1#frag").expect("a valid url");

    assert_eq!(normalized.scheme(), Scheme::Https);
    assert_eq!(normalized.canonical_host(), "example.com");
    assert_eq!(normalized.port(), 443);
    assert_eq!(normalized.explicit_port(), None);
    assert_eq!(normalized.path_query(), "/docs?q=1");
    assert_eq!(normalized.retrieval_url(), "https://example.com/docs?q=1");

    assert_eq!(
        normalize("https://example.com/%zz"),
        Err(UrlRejectionError::MalformedPercentEncoding)
    );
    assert_eq!(
        normalize("https://exa%6dple.com/"),
        Err(UrlRejectionError::PercentEncodedHost)
    );
    assert_eq!(normalize("https://éxample.com/"), Err(UrlRejectionError::UnicodeHost));
}

#[test]
fn a_space_in_the_request_target_is_refused_wherever_it_arrives() {
    assert_eq!(
        normalize("https://example.com/a b"),
        Err(UrlRejectionError::RequestTargetWhitespace)
    );
    assert_eq!(
        normalize("https://example.com/search?q=a b"),
        Err(UrlRejectionError::RequestTargetWhitespace)
    );

    let current = normalize("https://example.com/docs").expect("a valid url");
    assert_eq!(
        redirect_target(&current, "/a b"),
        Err(UrlRejectionError::RequestTargetWhitespace)
    );
}

#[test]
fn every_reserved_ipv4_range_is_refused_and_a_public_one_is_not() {
    const BLOCKED: [&str; 15] = [
        "0.1.2.3",
        "10.0.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.0.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
    ];
    for text in BLOCKED {
        let address: IpAddr = text.parse().expect("an address");
        assert!(!is_public_address(address), "{text} should be refused");
    }

    let public: IpAddr = "93.184.216.34".parse().expect("an address");
    assert!(is_public_address(public));
}

#[test]
fn every_reserved_ipv6_envelope_is_refused_and_a_public_one_is_not() {
    const BLOCKED: [&str; 10] = [
        "::1",
        "fc00::1",
        "fe80::1",
        "ff00::1",
        "2001::1",
        "2001:db8::1",
        "2002::1",
        "3fff::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.0.1",
    ];
    for text in BLOCKED {
        let address: IpAddr = text.parse().expect("an address");
        assert!(!is_public_address(address), "{text} should be refused");
    }

    let public: IpAddr = "2606:4700:4700::1111".parse().expect("an address");
    assert!(is_public_address(public));
}

#[test]
fn an_ipv4_mapped_literal_is_refused_however_public_the_address_inside_it_is() {
    for embedded in ["93.184.216.34", "127.0.0.1", "192.168.0.1"] {
        let literal = format!("::ffff:{embedded}");
        let address: IpAddr = literal.parse().expect("an address");
        assert!(!is_public_address(address), "{literal} should be refused");

        assert_eq!(
            normalize(&format!("https://[{literal}]/")),
            Err(UrlRejectionError::NonPublicAddress)
        );
    }
}

#[test]
fn a_nat64_address_is_judged_by_the_ipv4_address_inside_it() {
    for text in ["64:ff9b::5db8:d822", "64:ff9b::40ef:7b41"] {
        let address: IpAddr = text.parse().expect("an address");
        assert!(is_public_address(address), "{text} should be admitted");
    }

    const BLOCKED: [&str; 12] = [
        "64:ff9b::",
        "64:ff9b::7f00:1",
        "64:ff9b::a00:1",
        "64:ff9b::6440:1",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b::ac10:1",
        "64:ff9b::c0a8:1",
        "64:ff9b::ffff:ffff",
        "64:ff9b:1::5db8:d822",
        "64:ff9b::1:5db8:d822",
        "::a9fe:a9fe",
        "::5db8:d822",
    ];
    for text in BLOCKED {
        let address: IpAddr = text.parse().expect("an address");
        assert!(!is_public_address(address), "{text} should be refused");
    }
}

#[test]
fn a_nat64_literal_of_a_public_address_is_admitted_and_a_private_one_is_not() {
    let admitted = normalize("https://[64:ff9b::5db8:d822]/").expect("a valid url");
    assert_eq!(
        admitted.literal_address(),
        Some("64:ff9b::5db8:d822".parse().expect("an address"))
    );

    for literal in ["64:ff9b::7f00:1", "64:ff9b::a9fe:a9fe", "64:ff9b:1::5db8:d822"] {
        assert_eq!(
            normalize(&format!("https://[{literal}]/")),
            Err(UrlRejectionError::NonPublicAddress),
            "{literal} should be refused"
        );
    }
}

#[test]
fn a_host_written_as_a_number_any_other_way_is_refused_rather_than_guessed_at() {
    assert_eq!(normalize("https://0x7f.0.0.1/"), Err(UrlRejectionError::InvalidIpv4));
    assert_eq!(normalize("https://2130706433/"), Err(UrlRejectionError::InvalidIpv4));
    assert_eq!(normalize("https://127.1/"), Err(UrlRejectionError::InvalidIpv4));
    assert_eq!(normalize("https://010.0.0.1/"), Err(UrlRejectionError::InvalidIpv4));
    assert_eq!(
        normalize("https://127.0.0.1/"),
        Err(UrlRejectionError::NonPublicAddress)
    );
}

#[test]
fn a_name_that_only_this_machine_can_reach_is_refused_by_name() {
    for host in [
        "localhost.localdomain",
        "metadata.google.internal",
        "metadata.goog",
        "printer.local",
        "db.internal",
        "app.localhost",
    ] {
        assert_eq!(
            normalize(&format!("https://{host}/")),
            Err(UrlRejectionError::NonPublicAddress),
            "{host} should be refused"
        );
    }
}

#[test]
fn a_relative_redirect_is_resolved_before_it_is_admitted() {
    let current = normalize("https://example.com/a/b/page").expect("a valid url");

    let followed = follow(&current, "../next?q=1");
    assert_eq!(followed.retrieval_url(), "https://example.com/a/next?q=1");

    assert_eq!(
        redirect_target(&current, "javascript:alert(1)"),
        Err(UrlRejectionError::UnsupportedScheme)
    );
    assert_eq!(
        redirect_target(&current, "https://exa mple.com/"),
        Err(UrlRejectionError::MalformedLocation)
    );
}

#[test]
fn a_redirect_is_held_to_everything_the_first_url_was_held_to() {
    let current = normalize("https://example.com/docs").expect("a valid url");

    assert_eq!(
        redirect_target(&current, "https://token@example.com/"),
        Err(UrlRejectionError::CredentialedUrl)
    );
    assert_eq!(
        redirect_target(&current, "https://[2606:4700:4700::1111%25en0]/"),
        Err(UrlRejectionError::ScopeIdRejected)
    );
    assert_eq!(
        redirect_target(&current, "https://example.com/a\nb"),
        Err(UrlRejectionError::ControlByte)
    );
    assert_eq!(
        redirect_target(&current, "https://example.com:8443/docs"),
        Err(UrlRejectionError::PortChanged)
    );
    assert_eq!(redirect_target(&current, ""), Err(UrlRejectionError::MalformedLocation));
}

#[test]
fn a_scheme_relative_or_fragment_only_redirect_lands_somewhere_definite() {
    let current = normalize("https://example.com/docs/index.html?x=1").expect("a valid url");

    let scheme_relative = follow(&current, "//example.com/next#frag");
    assert_eq!(scheme_relative.retrieval_url(), "https://example.com/next");

    let fragment = follow(&current, "#section");
    assert_eq!(fragment.retrieval_url(), "https://example.com/docs/index.html?x=1");
}

#[test]
fn a_move_to_another_host_is_handed_back_rather_than_followed() {
    let current = normalize("https://example.com/docs").expect("a valid url");

    assert_eq!(
        redirect_target(&current, "https://example.org/docs"),
        Ok(Redirect::CrossHost("https://example.org/docs".to_owned()))
    );

    let www = follow(&current, "https://www.example.com/docs");
    assert_eq!(www.canonical_host(), "www.example.com");
}

#[test]
fn a_cleartext_url_comes_out_over_tls_and_keeps_a_port_that_was_meant() {
    let upgraded = normalize("http://example.com:80/a").expect("a valid url");
    assert_eq!(upgraded.scheme(), Scheme::Https);
    assert_eq!(upgraded.port(), 443);
    assert_eq!(upgraded.retrieval_url(), "https://example.com/a");

    let kept = normalize("http://example.com:8080/a").expect("a valid url");
    assert_eq!(kept.port(), 8080);
    assert_eq!(kept.explicit_port(), Some(8080));
    assert_eq!(kept.retrieval_url(), "https://example.com:8080/a");

    let default = normalize("https://example.com:443/a").expect("a valid url");
    assert_eq!(default.explicit_port(), None);
    assert_eq!(default.retrieval_url(), "https://example.com/a");
}

#[test]
fn a_port_that_is_not_a_number_is_refused_and_a_missing_host_is_named() {
    assert_eq!(
        normalize("https://example.com:http/"),
        Err(UrlRejectionError::InvalidPort)
    );
    assert_eq!(normalize("https://example.com:/"), Err(UrlRejectionError::InvalidPort));
    assert_eq!(normalize("https:///path"), Err(UrlRejectionError::MissingHost));
    assert_eq!(normalize("https://:443/"), Err(UrlRejectionError::MissingHost));
    assert_eq!(normalize("https://[]/"), Err(UrlRejectionError::MissingHost));
}

#[test]
fn a_hostname_that_is_not_a_hostname_is_refused() {
    for host in ["-lead.example.com", "trail-.example.com", "under_score.com"] {
        assert_eq!(
            normalize(&format!("https://{host}/")),
            Err(UrlRejectionError::MalformedHost),
            "{host} should be refused"
        );
    }
    assert_eq!(
        normalize(&format!("https://{}.example.com/", "a".repeat(64))),
        Err(UrlRejectionError::MalformedHost)
    );

    // An empty label reads as a malformed address before it reads as a
    // malformed name, because a host that is trying to be a number is
    // answered by the check that knows about numbers.
    assert_eq!(normalize("https://a..b.com/"), Err(UrlRejectionError::InvalidIpv4));
}

#[test]
fn an_ipv6_literal_keeps_its_brackets_when_it_is_written_back_out() {
    let normalized = normalize("https://[2606:4700:4700::1111]/a").expect("a valid url");

    assert_eq!(normalized.canonical_host(), "2606:4700:4700::1111");
    assert_eq!(normalized.retrieval_url(), "https://[2606:4700:4700::1111]/a");
    assert_eq!(
        normalized.literal_address(),
        Some("2606:4700:4700::1111".parse().expect("an address"))
    );
}

#[test]
fn a_path_that_walks_above_the_root_stops_at_it() {
    let current = normalize("https://example.com/a/b/page").expect("a valid url");

    assert_eq!(
        follow(&current, "../../../../x").retrieval_url(),
        "https://example.com/x"
    );
    assert_eq!(
        follow(&current, "./sibling/").retrieval_url(),
        "https://example.com/a/b/sibling/"
    );
}
