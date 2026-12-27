use super::*;

const PIN: &str = "x-trogonai-connection-sha256";
const BODY: &str = r#" { "model":"gpt-4o-mini","stream":true,"input":"\u0061","temperature":1.00 } "#;

async fn gateway() -> Fixture {
    Fixture::configured(Mode::Native, Some((PersonalProtocol::Responses, "a".repeat(64)))).await
}

fn request(test: &Fixture) -> HttpRequest {
    HttpRequest::post(RESPONSES)
        .header("host", &test.authority)
        .header("authorization", &test.authorization)
        .header("content-type", "application/json")
        .header("idempotency-key", Uuid::new_v4().to_string())
        .header(PIN, "a".repeat(64))
        .header(CaptureDecision::HEADER, "v1")
        .extension(CaptureDecision)
        .body(Body::from(BODY))
        .unwrap()
}

#[tokio::test]
async fn captures_exact_request_only_after_admission() {
    let test = gateway().await;
    let req = request(&test);
    let id = req.headers()["idempotency-key"]
        .to_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let response = test.run(req).await;
    assert_eq!(response.status(), 200);
    let admitted = response.extensions().get::<DecisionRequest>().unwrap();
    assert_eq!(admitted.body(), BODY.as_bytes());
    assert_eq!(admitted.model(), "gpt-4o-mini");
    assert_eq!(admitted.request_id(), id);
    assert_eq!(admitted.connection_sha256(), "a".repeat(64));
    assert_eq!(admitted.person(), "fixture");
    assert!(TenantAccount::parse(admitted.tenant()).is_ok());
    assert!(response.extensions().get::<InvocationReference>().is_some());
    assert_eq!(test.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn no_capture_without_explicit_opt_in() {
    let test = gateway().await;
    let mut req = request(&test);
    req.headers_mut().remove(CaptureDecision::HEADER);
    let response = test.run(req).await;
    assert_eq!(response.status(), 200);
    assert!(response.extensions().get::<DecisionRequest>().is_none());
}

#[tokio::test]
async fn missing_or_ambiguous_authority_never_dispatches() {
    let test = gateway().await;
    let mut disabled = request(&test);
    disabled.extensions_mut().remove::<CaptureDecision>();
    assert_eq!(test.run(disabled).await.status(), 403);
    let mut wrong_pin = request(&test);
    wrong_pin.headers_mut().insert(PIN, "b".repeat(64).parse().unwrap());
    assert_eq!(test.run(wrong_pin).await.status(), 403);
    let mut unsupported = request(&test);
    unsupported
        .headers_mut()
        .insert(CaptureDecision::HEADER, HeaderValue::from_static("v2"));
    assert_eq!(test.run(unsupported).await.status(), 400);
    for (header, status) in [("authorization", 401), (PIN, 400), ("idempotency-key", 400)] {
        let mut req = request(&test);
        req.headers_mut().remove(header);
        assert_eq!(test.run(req).await.status(), status);
    }
    for (header, status) in [
        ("authorization", 401),
        (PIN, 403),
        ("idempotency-key", 400),
        (CaptureDecision::HEADER, 400),
    ] {
        let mut req = request(&test);
        let duplicate = req.headers()[header].clone();
        req.headers_mut().append(header, duplicate);
        assert_eq!(test.run(req).await.status(), status);
    }
    let mut denied = request(&test);
    *denied.body_mut() = Body::from(BODY.replace("gpt-4o-mini", "unapproved"));
    let response = test.run(denied).await;
    assert_eq!(response.status(), 403);
    assert!(response.extensions().get::<DecisionRequest>().is_none());
    assert_eq!(test.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn messages_cannot_request_capture() {
    let test = Fixture::with_mode(Mode::Native).await;
    let mut req = test.request(MESSAGES, "first");
    req.headers_mut()
        .insert(CaptureDecision::HEADER, HeaderValue::from_static("v1"));
    req.extensions_mut().insert(CaptureDecision);
    assert_eq!(test.run(req).await.status(), 403);
    assert_eq!(test.calls.load(Ordering::SeqCst), 0);
}
