use super::*;

const REDIRECT: &str = "https://console.example/auth/provider/callback";

#[test]
fn preserves_the_original_callback_query() {
    for raw in [
        "state=bound&code=a%2Bb%3D&iss=https%3A%2F%2Fissuer.example",
        "state=bound&error=access_denied",
        "state=bound&code=ok&client_id=registered",
    ] {
        let url = format!("{REDIRECT}?{raw}");
        assert!(query(url.as_bytes(), REDIRECT) == Some(raw));
    }
}

#[test]
fn requires_the_exact_https_redirect_without_normalization() {
    for base in [
        "http://console.example/auth/provider/callback",
        "https://console.example:443/auth/provider/callback",
        "https://other.example/auth/provider/callback",
        "https://user@localhost/auth/provider/callback",
        "https://console.example/auth/callback",
        "https://console.example/auth/../auth/provider/callback",
        "https://console.example/auth/provider/callback/",
        "https://console.example/auth/provider/call\nback",
    ] {
        let url = format!("{base}?state=bound&code=ok");
        assert!(query(url.as_bytes(), REDIRECT).is_none());
    }
}

#[test]
fn rejects_malformed_or_ambiguous_provider_replies() {
    assert!(query(REDIRECT.as_bytes(), REDIRECT).is_none());
    for raw in [
        "",
        "state=bound",
        "code=ok",
        "state=bound&code=",
        "state=bound&code=ok#fragment",
        "state=bound&code=ok\r\n",
        "state=bound&code=ok%00",
        "state=bound&code=%ff",
        "state=bound&code=%",
        "state=bound&code=%0x",
        "state=bound&code=ok&code=ok",
        "state=bound&code=ok&%73tate=other",
        "state=bound&code=ok&error=access_denied",
        "state=bound&code=ok&next=other",
        "state=bound&code=ok&client_id=first&client_id=second",
        "state=bound&code=ok&client_id=%00",
    ] {
        let url = format!("{REDIRECT}?{raw}");
        assert!(query(url.as_bytes(), REDIRECT).is_none());
    }
}

#[test]
fn accepts_only_unambiguous_plain_text() {
    let mut headers = HeaderMap::new();
    assert!(!plain_text(&headers));
    for (value, valid) in [
        ("text/plain", true),
        ("text/plain;charset=UTF-8", true),
        ("text/plain; charset=utf-8", true),
        ("text/plain; charset=utf-16", false),
        ("text/plain; charset=utf-8; charset=utf-16", false),
        ("application/json", false),
        ("application/x-www-form-urlencoded", false),
    ] {
        headers.insert(header::CONTENT_TYPE, value.parse().unwrap());
        assert_eq!(plain_text(&headers), valid);
    }
    headers.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
    headers.append(header::CONTENT_TYPE, "text/plain".parse().unwrap());
    assert!(!plain_text(&headers));
}
