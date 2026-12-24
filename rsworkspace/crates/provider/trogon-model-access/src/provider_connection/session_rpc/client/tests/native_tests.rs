use super::*;
use futures_util::StreamExt;

#[tokio::test]
async fn native_requests_require_unambiguous_scope_and_an_approved_model() {
    let test = Fixture::with_mode(Mode::Native).await;
    let mut missing = test.request(COUNT, "first");
    for header in ["x-trogon-project", "x-trogon-connection", "x-trogon-revision"] {
        missing.headers_mut().remove(header);
    }
    assert_eq!(test.run(missing).await.status(), 400);
    let mut mixed = test.request(COUNT, "first");
    mixed
        .headers_mut()
        .append("x-trogon-connection", HeaderValue::from_static("second"));
    assert_eq!(test.run(mixed).await.status(), 400);
    let mut partial = test.request(COUNT, "first");
    partial.headers_mut().remove("x-trogon-revision");
    assert_eq!(test.run(partial).await.status(), 400);
    let mut foreign = test.request(COUNT, "first");
    *foreign.body_mut() = Body::from(r#"{"model":"another","messages":[{}]}"#);
    assert_eq!(test.run(foreign).await.status(), 403);
    let mut anonymous = test.request(MESSAGES, "first");
    anonymous.headers_mut().remove("authorization");
    assert_eq!(test.run(anonymous).await.status(), 401);
    assert_eq!(test.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn native_stream_holds_account_until_clean_eof_or_withdrawal() {
    for withdrawn in [false, true] {
        let test = Fixture::with_mode(Mode::Native).await;
        let mut req = test.request(MESSAGES, "first");
        req.headers_mut().remove("idempotency-key");
        let response = test.run(req).await;
        assert_eq!(response.status(), 200);
        let mut body = response.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), ": ping\n\n");
        assert_eq!(test.run(test.request(COUNT, "first")).await.status(), 429);
        assert_eq!(test.run(test.request(COUNT, "second")).await.status(), 200);
        if withdrawn {
            test.first.cancel();
            assert!(body.next().await.unwrap().is_err());
        } else {
            test.finish.notify_one();
            assert_eq!(body.next().await.unwrap().unwrap(), "event: message_stop\ndata: {}\n\n");
            assert!(body.next().await.is_none());
            assert_eq!(test.run(test.request(COUNT, "first")).await.status(), 200);
        }
    }
}
