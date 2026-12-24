use super::*;

#[test]
fn a_uri_without_a_scheme_is_not_a_uri() {
    assert_eq!(parse("example.test/path"), Err(UriError::InvalidFormat));
    assert_eq!(parse("1http://example.test"), Err(UriError::UnexpectedCharacter));
    assert_eq!(parse(":///"), Err(UriError::UnexpectedCharacter));
}

#[test]
fn the_authority_gives_up_userinfo_host_and_port_in_that_order() {
    let uri = parse("https://user:secret@example.test:8443/path?q=1#top").expect("a URI");
    assert_eq!(uri.scheme, "https");
    assert_eq!(uri.user, Some("user"));
    assert_eq!(uri.password, Some("secret"));
    assert_eq!(uri.host, Some("example.test"));
    assert_eq!(uri.port, Some(8443));
    assert_eq!(uri.path, "/path");
    assert_eq!(uri.query, Some("q=1"));
    assert_eq!(uri.fragment, Some("top"));

    let empty_password = parse("https://user:@example.test/").expect("a URI");
    assert_eq!(empty_password.user, Some("user"));
    assert_eq!(empty_password.password, None);
}

#[test]
fn an_ipv6_literal_keeps_its_brackets_and_its_own_colons() {
    let uri = parse("http://[::1]:9000/").expect("a URI");
    assert_eq!(uri.host, Some("[::1]"));
    assert_eq!(uri.port, Some(9000));

    let no_port = parse("http://[::1]/").expect("a URI");
    assert_eq!(no_port.host, Some("[::1]"));
    assert_eq!(no_port.port, None);

    assert_eq!(parse("http://[::1/"), Err(UriError::InvalidFormat));
    assert_eq!(parse("http://]/"), Err(UriError::InvalidFormat));
}

#[test]
fn a_port_that_is_not_a_number_is_refused() {
    assert_eq!(parse("https://example.test:port/"), Err(UriError::InvalidPort));
    assert_eq!(parse("https://example.test:99999/"), Err(UriError::InvalidPort));
    assert_eq!(parse("https://example.test:/"), Err(UriError::InvalidPort));
    assert_eq!(parse("https://example.test:8_443/").expect("a URI").port, Some(8443));
}

#[test]
fn an_empty_authority_is_only_allowed_before_a_path() {
    let uri = parse("file:///etc/hosts").expect("a URI");
    assert_eq!(uri.host, None);
    assert_eq!(uri.path, "/etc/hosts");
    assert_eq!(parse("https://"), Err(UriError::InvalidFormat));
    assert_eq!(
        parse("https://?q").expect_err("no authority and no path"),
        UriError::InvalidFormat
    );
}

#[test]
fn a_scheme_without_an_authority_keeps_the_rest_as_a_path() {
    let uri = parse("mailto:someone@example.test").expect("a URI");
    assert_eq!(uri.scheme, "mailto");
    assert_eq!(uri.host, None);
    assert_eq!(uri.path, "someone@example.test");
}

#[test]
fn escapes_in_the_host_resolve_and_anything_else_stays_literal() {
    let uri = parse("https://ex%61mple%zz%.test/").expect("a URI");
    assert_eq!(
        uri.host_bytes(MAX_HOST_NAME_BYTES).as_deref(),
        Some(b"example%zz%.test".as_slice())
    );

    let plain = parse("https://example.test/").expect("a URI");
    assert!(matches!(plain.host_bytes(4), Some(Cow::Borrowed(b"example.test"))));

    let long = format!("https://{}/", "%41".repeat(8));
    assert_eq!(parse(&long).expect("a URI").host_bytes(4), None);
}
