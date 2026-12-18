use super::*;
use axum::routing::post as serve_post;
use tokio::sync::mpsc;

fn probe() -> Request<Body> {
    Request::post("/internal/provider-ready")
        .header(header::ORIGIN, CONSOLE)
        .body(Body::empty())
        .unwrap()
}
use trogon_model_access::provider_connection::validation::session::oauth::gateway_connection_sha256;
use trogonai_proto::connections::{
    connections::v1alpha1::ConnectionLifecycle, control::v1alpha1 as rpc, types::v1alpha1 as types,
};

fn submit(cookie: &str, form: String) -> Request<Body> {
    let mut request = provider_post("/auth/provider/test", cookie);
    *request.body_mut() = Body::from(form);
    request
}

pub(super) const STREAM: &str = concat!(
    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-6\",\"output\":[]}}\n\n",
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ready\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"gpt-6\",\"output\":[{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"ready\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"input_tokens_details\":{\"cached_tokens\":1},\"output_tokens_details\":{\"reasoning_tokens\":1}}}}\n\n"
);

#[tokio::test]
async fn signed_in_prompt_rechecks_connection_and_releases_only_settled_text() {
    let tenant = tenant();
    let issuer = Issuer::new().await;
    let (server, oauth, _callbacks) = crate::console::oauth::tests::fixture(&tenant).await;
    let relay = || Relay {
        tenant: tenant.clone(),
        nats: NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled),
    };
    let sessions = Sessions::default();
    let sign_in = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oidc: issuer.discover(issuer.metadata(), &tenant).await.unwrap(),
            sessions: sessions.clone(),
            oauth: None,
        },
        relay(),
    );
    send(&sign_in, probe(), StatusCode::SERVICE_UNAVAILABLE).await;
    let active = login(&sign_in, &issuer, "other=1", "person.example").await;
    let person = sessions.authenticate(post("/", &active).headers()).unwrap();
    let client = server.client().await;
    let mut reads = client
        .subscribe(format!(
            "{tenant}.connections.v1.{person}.ConnectionControlService.GetConnectionStatus"
        ))
        .await
        .unwrap();
    client.flush().await.unwrap();
    let revoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = revoked.clone();
    let status_worker = tokio::spawn(async move {
        while let Some(read) = reads.next().await {
            let request = rpc::GetConnectionStatusRequest::decode_from_slice(&read.payload).unwrap();
            let status = rpc::ConnectionStatus {
                resource_parent: request.resource.resource_parent.clone(),
                resource: request.resource,
                lifecycle: if state.load(std::sync::atomic::Ordering::Acquire) {
                    ConnectionLifecycle::Revoked
                } else {
                    ConnectionLifecycle::Active
                }
                .into(),
                authorization_generation: Some(1),
                stream_revision: 2,
                connector_id: types::ConnectorId { value: "test".into() }.into(),
                ..Default::default()
            };
            let reply = rpc::GetConnectionStatusResponse { status: status.into() };
            client
                .publish(read.reply.unwrap(), reply.encode_to_vec().into())
                .await
                .unwrap();
        }
    });
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let bearer = URL_SAFE_NO_PAD.encode(Sha256::digest(uuid::Uuid::new_v4().as_bytes()));
    drop(sign_in);
    let app = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oidc: issuer.discover(issuer.metadata(), &tenant).await.unwrap(),
            sessions: sessions.clone(),
            oauth: Some(oauth),
        },
        relay(),
    );
    send(&app, probe(), StatusCode::NO_CONTENT).await;
    let mut wrong = probe();
    wrong.headers_mut().remove(header::ORIGIN);
    send(&app, wrong, StatusCode::FORBIDDEN).await;
    send(&app, post("/internal/provider-ready", &active), StatusCode::FORBIDDEN).await;
    send(
        &app,
        provider_post("/auth/provider/connect", &active),
        StatusCode::SEE_OTHER,
    )
    .await;
    let mut status = provider_post("/auth/provider/status", &active);
    status
        .headers_mut()
        .insert(header::ACCEPT, "application/json".parse().unwrap());
    let reply = send(&app, status, StatusCode::OK).await;
    let account: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
    assert!(account.get("gatewayModel").is_none());
    drop(app);
    drop(sessions);
    let restarted = crate::console::oauth::tests::reload_with_gateway(
        &tenant,
        &relay().nats,
        person.id().as_str(),
        port,
        &bearer,
        CONSOLE,
    )
    .await;
    let app = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oidc: issuer.discover(issuer.metadata(), &tenant).await.unwrap(),
            sessions: Sessions::default(),
            oauth: Some(restarted),
        },
        relay(),
    );
    send(
        &app,
        provider_post("/auth/provider/status", &active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let active = login(&app, &issuer, "other=1", "person.example").await;
    let mut status = provider_post("/auth/provider/status", &active);
    status
        .headers_mut()
        .insert(header::ACCEPT, "application/json".parse().unwrap());
    let reply = send(&app, status, StatusCode::OK).await;
    let restored: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(restored["gatewayModel"], "gpt-6");
    assert_eq!(restored["connectionId"], account["connectionId"]);
    assert_eq!(restored["revision"], account["revision"]);
    let id = account["connectionId"].as_str().unwrap();
    let pin = gateway_connection_sha256(tenant.as_str(), person.id().as_str(), "project", id, 2, "gpt-6");
    let (tx, mut rx) = mpsc::channel(4);
    let gateway = Router::new().route(
        "/v1/responses",
        serve_post(move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
            let valid = headers
                .get(header::AUTHORIZATION)
                .is_some_and(|h| h.as_bytes() == format!("Bearer {bearer}").as_bytes())
                && headers
                    .get("x-trogonai-connection-sha256")
                    .is_some_and(|h| h.as_bytes() == pin.as_bytes())
                && !headers.contains_key(header::COOKIE)
                && !headers.contains_key(header::ORIGIN);
            let tx = tx.clone();
            async move {
                let piece = match body["input"][0]["content"][0]["text"].as_str() {
                    Some("ready") => STREAM,
                    _ => STREAM.split("data: {\"type\":\"response.completed").next().unwrap(),
                };
                tx.send(valid && body["model"] == "gpt-6" && body["stream"] == true && body["store"] == false)
                    .await
                    .unwrap();
                ([(header::CONTENT_TYPE, "text/event-stream")], piece)
            }
        }),
    );
    let serving = tokio::spawn(async move { axum::serve(listener, gateway).await.unwrap() });
    let form = format!("slot=default&connectionId={id}&revision=2&expectedModel=gpt-6&prompt=ready");
    send(
        &app,
        submit(&active, form.replace("expectedModel=gpt-6&", "")),
        StatusCode::BAD_REQUEST,
    )
    .await;
    send(
        &app,
        submit(&active, form.replace("gpt-6", "other")),
        StatusCode::CONFLICT,
    )
    .await;
    for extra in ["&prompt=again", "&model=other", "&person=another", "&endpoint=another"] {
        send(&app, submit(&active, format!("{form}{extra}")), StatusCode::BAD_REQUEST).await;
    }
    send(
        &app,
        submit(&active, form.replace("default", "work")),
        StatusCode::FORBIDDEN,
    )
    .await;
    send(
        &app,
        submit(&active, form.replace("revision=2", "revision=1")),
        StatusCode::CONFLICT,
    )
    .await;
    send(&app, submit(&active, form.replace(id, "wrong")), StatusCode::CONFLICT).await;
    assert!(rx.try_recv().is_err());
    let reply = send(&app, submit(&active, form.clone()), StatusCode::OK).await;
    let answer: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(answer["text"], "ready");
    assert_eq!(answer["trace"]["httpStatus"], 200);
    assert_eq!(rx.recv().await, Some(true));
    let reply = send(
        &app,
        submit(&active, form.replace("prompt=ready", "prompt=interrupt")),
        StatusCode::BAD_GATEWAY,
    )
    .await;
    let answer: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(answer["error"], "incomplete");
    assert!(answer.get("text").is_none());
    assert_eq!(rx.recv().await, Some(true));
    let other = login(&app, &issuer, "other=1", "different.example").await;
    send(&app, submit(&other, form.clone()), StatusCode::FORBIDDEN).await;
    revoked.store(true, std::sync::atomic::Ordering::Release);
    send(&app, submit(&active, form.clone()), StatusCode::CONFLICT).await;
    send(&app, post("/auth/logout", &active), StatusCode::NO_CONTENT).await;
    send(&app, submit(&active, form), StatusCode::UNAUTHORIZED).await;
    assert!(rx.try_recv().is_err());
    serving.abort();
    status_worker.abort();
}
