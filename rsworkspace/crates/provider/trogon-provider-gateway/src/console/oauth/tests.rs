use super::*;

pub(super) fn test_profiles() -> Profiles {
    Profiles::new(
        "Personal".into(),
        vec![toml::from_str("slot = 'work'\nlabel = 'Work'").unwrap()],
    )
    .unwrap()
}

#[test]
fn selection_is_explicit_and_bounded_to_configured_profiles() {
    let profiles = test_profiles();
    let first = selection(&profiles, &Action::Connect, b"").unwrap();
    assert_eq!(first.profile.slot(), "default");
    for action in [Action::Connect, Action::Status, Action::StatusWithOrigin] {
        let work = selection(&profiles, &action, b"slot=work").unwrap();
        assert_eq!(work.profile.label, "Work");
        assert_eq!(
            work.profile.return_path(),
            "/provider-settings?oauth=returned&slot=work"
        );
        assert!(work.existing.is_none());
        for form in [
            "slot=",
            "slot=other",
            "slot=work&slot=default",
            "slot=work&owner=alice",
            "connectionId=other&revision=1",
        ] {
            assert!(selection(&profiles, &action, form.as_bytes()).is_err());
        }
    }
    for action in [Action::Reconnect, Action::Disconnect] {
        assert!(selection(&profiles, &action, b"slot=work").is_err());
        let selected = selection(&profiles, &action, b"revision=4&slot=work&connectionId=two").unwrap();
        assert_eq!(selected.profile.label, "Work");
        assert_eq!(selected.existing, Some(("two".to_owned(), 4)));
    }
}

#[test]
fn reject_ambiguous_or_unbounded_account_configuration() {
    let from =
        |slot: &str, label: &str| toml::from_str::<Profile>(&format!("slot = '{slot}'\nlabel = '{label}'")).unwrap();
    for slot in ["default", "Work", "1", "", "work&another", "work/name", &"a".repeat(49)] {
        assert!(Profiles::new("Personal".into(), vec![from(slot, "Work")]).is_err());
    }
    for label in ["personal", "", " pad", &"a".repeat(257)] {
        assert!(Profiles::new("Personal".into(), vec![from("work", label)]).is_err());
    }
    assert!(Profiles::new("Personal".into(), vec![from("work", "One"), from("work", "Two")]).is_err());
    let extra = (0..16)
        .map(|i| from(&format!("slot{i}"), &format!("Account {i}")))
        .collect();
    assert!(Profiles::new("Personal".into(), extra).is_err());
}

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
    let profiles = test_profiles();
    assert_eq!(
        selection(
            &profiles,
            &Action::Reconnect,
            b"revision=9007199254740993&connectionId=one"
        )
        .unwrap()
        .existing,
        Some(("one".into(), 9007199254740993))
    );
    for form in [
        "revision=01",
        "revision=0",
        "revision=2&revision=3",
        "revision=1&owner=other",
    ] {
        assert!(
            selection(
                &profiles,
                &Action::Disconnect,
                format!("connectionId=one&{form}").as_bytes()
            )
            .is_err()
        );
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
    let profiles = test_profiles();
    let profile = profiles.select(None).unwrap();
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
        let view = account(&profiles, profile, "project", Some(status.clone())).unwrap();
        assert_eq!(view.state, state);
        assert_eq!(view.revision.is_some(), matches!(state, "active" | "reconnect"));
    }
    status.lifecycle = ConnectionLifecycle::Suspended.into();
    assert!(account(&profiles, profile, "project", Some(status)).is_err());
}

mod handoff;
pub(in crate::console) use handoff::{fixture, reload_with_gateway};

#[test]
fn named_providers_have_distinct_slots_and_local_account_labels() {
    let mut profiles = test_profiles();
    let make_profile = |slot: &str| toml::from_str::<Profile>(&format!("slot = '{slot}'\nlabel = 'Personal'")).unwrap();
    assert!(profiles.add_provider("Other", vec![make_profile("second")]).is_err());
    profiles.name_primary("First").unwrap();
    for name in ["", " Other", "first"] {
        assert!(profiles.add_provider(name, vec![make_profile("second")]).is_err());
    }
    assert!(profiles.add_provider("Other", Vec::new()).is_err());
    assert!(profiles.add_provider("Other", vec![make_profile("work")]).is_err());
    profiles.add_provider("Other", vec![make_profile("second")]).unwrap();
    let view = selection(&profiles, &Action::Connect, b"slot=second").unwrap();
    assert_eq!(view.profile.provider(), Some("Other"));
    assert_eq!(profiles.select(None).unwrap().provider(), Some("First"));
    assert!(selection(&profiles, &Action::Connect, b"slot=second&provider=First").is_err());
    let serialized = serde_json::to_value(account(&profiles, view.profile, "project", None).unwrap()).unwrap();
    assert_eq!(serialized["accounts"][2]["provider"], "Other");
    assert_eq!(serialized["accounts"][0]["provider"], "First");
}

#[test]
fn shared_redirect_requires_an_unambiguous_response_issuer() {
    assert!(callback_issuer_present(
        "state=bound&code=fixture&iss=https%3A%2F%2Flogin.example"
    ));
    for raw in [
        "state=bound&code=fixture",
        "state=bound&code=fixture&iss=",
        "state=bound&code=fixture&iss=one&iss=two",
    ] {
        assert!(!callback_issuer_present(raw));
    }
}

pub(in crate::console) use control::tests::pin_verified_link;
