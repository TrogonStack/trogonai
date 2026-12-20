use super::*;

fn credential() -> Credential {
    Credential::new("id-token".into())
}

fn person() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "alice").unwrap()
}

fn headers(cookie: &HeaderValue) -> HeaderMap {
    assert!(cookie.is_sensitive());
    let (pair, attributes) = cookie.to_str().unwrap().split_once("; ").unwrap();
    let value = pair.strip_prefix("__Host-trogon_console=").unwrap();
    assert!(URL_SAFE_NO_PAD.decode(value).is_ok_and(|bytes| bytes.len() == 32));
    let age = attributes
        .strip_prefix("Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=")
        .unwrap();
    assert!(age.parse::<u64>().is_ok_and(|seconds| (1..=3600).contains(&seconds)));
    let mut headers = HeaderMap::new();
    let mut value = HeaderValue::from_str(pair).unwrap();
    value.set_sensitive(true);
    headers.insert(COOKIE, value);
    headers
}

fn exchange(sessions: &Sessions) -> (HeaderMap, Pending) {
    let login = sessions.begin(&HeaderMap::new()).unwrap();
    let browser = headers(&login.cookie);
    let pending = sessions.consume(&browser, &login.state).unwrap();
    (browser, pending)
}

fn establish(sessions: &Sessions, pending: Pending) -> HeaderValue {
    sessions
        .establish(pending, person(), SystemTime::now() + SESSION_TTL, credential())
        .unwrap()
}

#[test]
fn login_binds_the_browser_nonce_and_s256_verifier_and_rotates_the_cookie() {
    let sessions = Sessions::default();
    let login = sessions.begin(&HeaderMap::new()).unwrap();
    assert!(login.cookie.to_str().unwrap().ends_with("; Max-Age=300"));
    let browser = headers(&login.cookie);
    for value in [&login.nonce, &login.state, &login.challenge] {
        assert_eq!(URL_SAFE_NO_PAD.decode(value).unwrap().len(), RANDOM_BYTES);
    }
    assert!(login.nonce != login.state);
    assert!(sessions.authenticate(&browser).is_none());
    let other = sessions.begin(&HeaderMap::new()).unwrap();
    assert!(sessions.consume(&headers(&other.cookie), &login.state).is_none());
    assert!(sessions.consume(&browser, &other.state).is_none());
    let pending = sessions.consume(&browser, &login.state).unwrap();
    assert!(pending.nonce == login.nonce);
    assert_eq!(pending.verifier.len(), 43);
    assert!(URL_SAFE_NO_PAD.encode(Sha256::digest(pending.verifier.as_bytes())) == login.challenge);
    assert!(sessions.consume(&browser, &login.state).is_none());
    assert!(sessions.authenticate(&browser).is_none());
    let mut authenticated = headers(&establish(&sessions, pending));
    authenticated.append(COOKIE, HeaderValue::from_static("other=ignored"));
    assert_eq!(sessions.authenticate(&authenticated), Some(person()));
    assert!(sessions.authenticate(&browser).is_none());
    assert!(sessions.consume(&browser, &login.state).is_none());
    let cleared = sessions.logout(&authenticated);
    assert!(cleared == "__Host-trogon_console=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0");
    assert!(sessions.authenticate(&authenticated).is_none());
}

#[test]
fn logout_or_relogin_cancels_an_in_flight_exchange_and_invalidates_prior_sessions() {
    let sessions = Sessions::default();
    let (browser, pending) = exchange(&sessions);
    let _ = sessions.logout(&browser);
    assert!(
        sessions
            .establish(pending, person(), SystemTime::now() + SESSION_TTL, credential())
            .is_none()
    );
    let (browser, pending) = exchange(&sessions);
    let replacement = sessions.begin(&browser).unwrap();
    assert!(
        sessions
            .establish(pending, person(), SystemTime::now() + SESSION_TTL, credential())
            .is_none()
    );
    let pending = sessions
        .consume(&headers(&replacement.cookie), &replacement.state)
        .unwrap();
    let current = headers(&establish(&sessions, pending));
    assert_eq!(sessions.authenticate(&current), Some(person()));
    assert!(sessions.begin(&current).is_some());
    assert!(sessions.authenticate(&current).is_none());
}

#[test]
fn logout_with_the_login_cookie_also_cancels_a_completed_exchange_before_cookie_delivery() {
    let sessions = Sessions::default();
    let (browser, pending) = exchange(&sessions);
    let authenticated = headers(&establish(&sessions, pending));
    let _ = sessions.logout(&browser);
    assert!(sessions.authenticate(&authenticated).is_none());
}

#[test]
fn duplicate_or_malformed_cookies_do_not_authorize_login_or_session_use() {
    let sessions = Sessions::default();
    let login = sessions.begin(&HeaderMap::new()).unwrap();
    let mut browser = headers(&login.cookie);
    browser.append(COOKIE, browser[COOKIE].clone());
    assert!(sessions.begin(&browser).is_none());
    assert!(sessions.consume(&browser, &login.state).is_none());
    let pending = sessions.consume(&headers(&login.cookie), &login.state).unwrap();
    let authenticated = headers(&establish(&sessions, pending));
    let mut repeated = authenticated.clone();
    repeated.append(COOKIE, authenticated[COOKIE].clone());
    assert!(sessions.authenticate(&repeated).is_none());
    let pair = authenticated[COOKIE].to_str().unwrap();
    for extra in [pair, COOKIE_NAME, &format!("{COOKIE_NAME}=invalid")] {
        let mut ambiguous = HeaderMap::new();
        ambiguous.insert(COOKIE, HeaderValue::from_str(&format!("{pair}; {extra}")).unwrap());
        assert!(sessions.authenticate(&ambiguous).is_none());
        assert!(sessions.begin(&ambiguous).is_none());
    }
    assert_eq!(sessions.authenticate(&authenticated), Some(person()));
}

#[test]
fn only_unexpired_person_grants_establish_a_session() {
    let sessions = Sessions::default();
    let (_, pending) = exchange(&sessions);
    assert!(
        sessions
            .establish(pending, person(), SystemTime::UNIX_EPOCH, credential())
            .is_none()
    );
    let (_, pending) = exchange(&sessions);
    let service = SubjectPrincipal::from_tokens("service", "worker").unwrap();
    assert!(
        sessions
            .establish(pending, service, SystemTime::now() + SESSION_TTL, credential())
            .is_none()
    );
    let (_, pending) = exchange(&sessions);
    let expires = SystemTime::now() + Duration::from_secs(45);
    let cookie = sessions.establish(pending, person(), expires, credential()).unwrap();
    assert!(sessions.remaining(&headers(&cookie)).unwrap() <= Duration::from_secs(45));
    let seconds: u64 = cookie
        .to_str()
        .unwrap()
        .split_once("Max-Age=")
        .unwrap()
        .1
        .parse()
        .unwrap();
    assert!((1..=45).contains(&seconds));
    let Browser::Known(id) = Browser::parse(&headers(&cookie)).unwrap() else {
        panic!("missing session cookie")
    };
    assert_eq!(sessions.entries.lock().unwrap()[&id].expires, expires);
    let (_, pending) = exchange(&sessions);
    let cookie = sessions
        .establish(pending, person(), SystemTime::now() + SESSION_TTL * 2, credential())
        .unwrap();
    assert!(sessions.remaining(&headers(&cookie)).unwrap() <= SESSION_TTL);
    assert!(
        cookie
            .to_str()
            .unwrap()
            .ends_with(&format!("Max-Age={}", SESSION_TTL.as_secs()))
    );
}

#[test]
fn expiry_is_checked_at_consumption_exchange_completion_and_each_use() {
    let sessions = Sessions::default();
    let login = sessions.begin(&HeaderMap::new()).unwrap();
    let (browser, pending) = exchange(&sessions);
    let (_, active) = exchange(&sessions);
    let authenticated = headers(&establish(&sessions, active));
    for entry in sessions.entries.lock().unwrap().values_mut() {
        entry.deadline = Instant::now();
    }
    assert!(sessions.consume(&headers(&login.cookie), &login.state).is_none());
    assert!(
        sessions
            .establish(pending, person(), SystemTime::now() + SESSION_TTL, credential())
            .is_none()
    );
    assert!(sessions.authenticate(&browser).is_none());
    assert!(sessions.remaining(&authenticated).is_none());
    assert!(sessions.authenticate(&authenticated).is_none());
}

#[test]
fn capacity_rejects_new_logins_without_evicting_live_entries_and_reclaims_expired_slots() {
    let sessions = Sessions::default();
    let (_, pending) = exchange(&sessions);
    let active = headers(&establish(&sessions, pending));
    for _ in 1..MAX_ENTRIES {
        assert!(sessions.begin(&HeaderMap::new()).is_some());
    }
    assert!(sessions.begin(&HeaderMap::new()).is_none());
    assert_eq!(sessions.authenticate(&active), Some(person()));
    for entry in sessions.entries.lock().unwrap().values_mut() {
        entry.expires = SystemTime::UNIX_EPOCH;
    }
    assert!(sessions.authenticate(&active).is_none());
    assert!(sessions.begin(&HeaderMap::new()).is_some());
    assert_eq!(sessions.entries.lock().unwrap().len(), 1);
}
<<<<<<< HEAD

#[test]
fn the_credential_follows_the_active_session_and_nothing_else() {
    let sessions = Sessions::default();
    let (waiting, pending) = exchange(&sessions);
    assert!(
        sessions.credential(&waiting).is_none(),
        "an unfinished login has no credential"
    );
    assert!(sessions.credential(&HeaderMap::new()).is_none());

    let cookie = sessions
        .establish(
            pending,
            person(),
            SystemTime::now() + SESSION_TTL,
            Credential::new("token-a".into()),
        )
        .unwrap();
    let active = headers(&cookie);
    assert_eq!(sessions.credential(&active).unwrap().expose(), "token-a");
    assert_eq!(format!("{:?}", sessions.credential(&active).unwrap()), "Credential(..)");

    let (_, other) = exchange(&sessions);
    let other = headers(&establish(&sessions, other));
    assert_eq!(sessions.credential(&other).unwrap().expose(), "id-token");
    assert_eq!(sessions.credential(&active).unwrap().expose(), "token-a");

    sessions.logout(&active);
    assert!(sessions.credential(&active).is_none());
}

#[test]
fn an_expired_session_releases_no_credential() {
    let sessions = Sessions::default();
    let (_, pending) = exchange(&sessions);
    let active = headers(&establish(&sessions, pending));
    assert!(sessions.credential(&active).is_some());
    for entry in sessions.entries.lock().unwrap().values_mut() {
        entry.deadline = Instant::now();
    }
    assert!(sessions.credential(&active).is_none());
}

fn id(browser: &HeaderMap) -> SessionId {
    let known = |browser| match browser {
        Browser::Known(id) => Some(id),
        Browser::New => None,
    };
    Browser::parse(browser).and_then(known).unwrap()
}

/// Two signed-in browsers: the first stays live, the second is abandoned and expires.
fn live_and_abandoned(sessions: &Sessions) -> (HeaderMap, SessionId) {
    let (_, pending) = exchange(sessions);
    let live = headers(&establish(sessions, pending));
    let (_, pending) = exchange(sessions);
    let abandoned = id(&headers(&establish(sessions, pending)));
    sessions.entries.lock().unwrap().get_mut(&abandoned).unwrap().deadline = Instant::now();
    (live, abandoned)
}

fn held(sessions: &Sessions) -> Vec<SessionId> {
    sessions.entries.lock().unwrap().keys().copied().collect()
}

#[test]
fn any_session_operation_drops_other_expired_sessions_and_their_credentials() {
    type Operation = fn(&Sessions, &HeaderMap);
    let operations: [(&str, Operation); 6] = [
        ("authenticate", |sessions, browser| drop(sessions.authenticate(browser))),
        ("remaining", |sessions, browser| {
            let _ = sessions.remaining(browser);
        }),
        ("binding", |sessions, browser| {
            let _ = sessions.binding(browser);
        }),
        ("credential", |sessions, browser| drop(sessions.credential(browser))),
        ("consume", |sessions, browser| drop(sessions.consume(browser, "state"))),
        ("begin", |sessions, _| drop(sessions.begin(&HeaderMap::new()))),
    ];
    for (name, operation) in operations {
        let sessions = Sessions::default();
        let (live, abandoned) = live_and_abandoned(&sessions);
        operation(&sessions, &live);
        let held = held(&sessions);
        assert!(!held.contains(&abandoned), "{name} kept an expired session");
        assert!(held.contains(&id(&live)), "{name} dropped a live session");
    }
    let sessions = Sessions::default();
    let (live, _) = live_and_abandoned(&sessions);
    sessions.logout(&live);
    assert!(held(&sessions).is_empty(), "logout kept an expired session");
}

#[tokio::test]
async fn the_sweep_drops_expired_sessions_without_any_session_operation() {
    let sessions = Sessions::swept_every(Duration::from_millis(5));
    let (live, abandoned) = live_and_abandoned(&sessions);
    let live = id(&live);
    let deadline = Instant::now() + Duration::from_secs(5);
    while held(&sessions).contains(&abandoned) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(held(&sessions) == [live], "the sweep removed only the expired session");

    let entries = Arc::downgrade(&sessions.entries);
    drop(sessions);
    while entries.strong_count() != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!sweep(&entries), "the sweep ends once the sessions are gone");
}
||||||| parent of a2eb2585 (feat(provider-gateway): expose the signed-in console person through a session route)
=======

#[test]
fn identity_names_the_signed_in_person_and_nobody_once_signed_out() {
    let sessions = Sessions::default();
    let (browser, pending) = exchange(&sessions);
    assert!(sessions.identity(&browser).is_none());
    assert!(sessions.identity(&HeaderMap::new()).is_none());
    let authenticated = headers(&establish(&sessions, pending));
    let body: serde_json::Value = serde_json::from_str(&sessions.identity(&authenticated).unwrap()).unwrap();
    assert_eq!(body, serde_json::json!({"principalId": "alice", "subject": "alice"}));
    let _ = sessions.logout(&authenticated);
    assert!(sessions.identity(&authenticated).is_none());
}
>>>>>>> a2eb2585 (feat(provider-gateway): expose the signed-in console person through a session route)

#[test]
fn identity_names_the_signed_in_person_and_nobody_once_signed_out() {
    let sessions = Sessions::default();
    let (browser, pending) = exchange(&sessions);
    assert!(sessions.identity(&browser).is_none());
    assert!(sessions.identity(&HeaderMap::new()).is_none());
    let authenticated = headers(&establish(&sessions, pending));
    let body: serde_json::Value = serde_json::from_str(&sessions.identity(&authenticated).unwrap()).unwrap();
    assert_eq!(body, serde_json::json!({"principalId": "alice", "subject": "alice"}));
    let _ = sessions.logout(&authenticated);
    assert!(sessions.identity(&authenticated).is_none());
}
