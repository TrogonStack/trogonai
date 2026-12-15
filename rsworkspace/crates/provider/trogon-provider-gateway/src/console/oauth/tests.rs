use super::*;

#[test]
fn only_one_browser_binding_crosses_the_handoff() {
    let cookie = BrowserCookie::generate().unwrap();
    let pair = format!("{BROWSER_COOKIE_NAME}={}", cookie.value());
    let mut headers = HeaderMap::new();
    headers.append(
        header::COOKIE,
        HeaderValue::from_str(&format!("other=opaque; {pair}")).unwrap(),
    );
    assert!(connector_cookie(&headers).as_deref() == Some(&pair));
    headers.append(header::COOKIE, HeaderValue::from_str(&pair).unwrap());
    assert!(connector_cookie(&headers).is_none());
}

#[test]
fn exact_revision_and_callback_only() {
    assert_eq!(
        observed(b"revision=9007199254740993&connectionId=one").unwrap(),
        ("one".into(), 9007199254740993)
    );
    for form in [
        "revision=01",
        "revision=0",
        "revision=2&revision=3",
        "revision=1&owner=other",
    ] {
        assert!(observed(format!("connectionId=one&{form}").as_bytes()).is_err());
    }
    let expected = "https://console.example/auth/provider/callback";
    let mut url = Url::parse("https://provider.example/authorize").unwrap();
    assert!(!valid_return(&url, expected));
    url.query_pairs_mut().append_pair("redirect_uri", expected);
    assert!(valid_return(&url, expected));
    url.query_pairs_mut().append_pair("redirect_uri", expected);
    assert!(!valid_return(&url, expected));
}

#[test]
fn only_active_connections_can_run() {
    let mut status = ConnectionStatus::default();
    status
        .resource
        .get_or_insert_default()
        .connection_id
        .get_or_insert_default()
        .value = "personal".into();
    status.stream_revision = 9007199254740993;
    for (lifecycle, state) in [
        (ConnectionLifecycle::Active, "active"),
        (ConnectionLifecycle::Pending, "pending"),
        (ConnectionLifecycle::ReconnectRequired, "reconnect"),
        (ConnectionLifecycle::Revoked, "disconnected"),
    ] {
        status.lifecycle = lifecycle.into();
        let view = account("Account", "project", Some(status.clone())).unwrap();
        assert_eq!(view.state, state);
        assert_eq!(view.revision.is_some(), matches!(state, "active" | "reconnect"));
    }
    status.lifecycle = ConnectionLifecycle::Suspended.into();
    assert!(account("Account", "project", Some(status)).is_err());
}

mod handoff;
pub(in crate::console) use handoff::fixture;
