use super::*;

#[tokio::test]
async fn picker_requires_an_interactive_valid_request_and_does_not_issue_a_grant() {
    const REDIRECT: &str = "https://localhost/auth/callback";
    let certificate = rcgen::generate_simple_self_signed(vec![Ipv4Addr::LOCALHOST.to_string()]).unwrap();
    let issuer = BoardIssuer::start(
        &certificate,
        Registration {
            id: CLIENT,
            redirects: vec![REDIRECT.to_owned()],
        },
    )
    .await;
    let mut query = HashMap::from([
        ("client_id".into(), CLIENT.into()),
        ("redirect_uri".into(), REDIRECT.into()),
        ("response_type".into(), "code".into()),
        ("scope".into(), "openid".into()),
        ("state".into(), "a&b<script>".into()),
        ("nonce".into(), "fixture-nonce".into()),
        ("code_challenge".into(), "fixture-challenge".into()),
        ("code_challenge_method".into(), "S256".into()),
    ]);
    let mut headers = HeaderMap::new();
    let request = |headers, query| authorize(State(issuer.clone()), headers, Query(query));
    assert_eq!(
        request(headers.clone(), query.clone()).await.status(),
        StatusCode::BAD_REQUEST
    );
    headers.insert(header::ACCEPT, "text/html".parse().unwrap());
    let reply = request(headers.clone(), query.clone()).await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(reply.headers()[header::REFERRER_POLICY], "no-referrer");
    let body = axum::body::to_bytes(reply.into_body(), 8192).await.unwrap();
    let html = std::str::from_utf8(&body).unwrap();
    assert!(html.contains("state=a%26b%3Cscript%3E"));
    assert!(!html.contains("<script>"));
    for name in FIXTURE_ACCOUNTS {
        assert!(html.contains(&format!("&amp;login_hint={name}")));
    }
    query.insert("login_hint".into(), String::new());
    assert_eq!(
        request(headers.clone(), query.clone()).await.status(),
        StatusCode::BAD_REQUEST
    );
    query.remove("login_hint");
    query.insert("redirect_uri".into(), "https://other.example/callback".into());
    assert_eq!(request(headers, query).await.status(), StatusCode::BAD_REQUEST);
    assert!(issuer.grants.lock().unwrap().is_empty());
}
