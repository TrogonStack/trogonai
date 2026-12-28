use super::super::{router, viewer};
use super::{Broker, Setup, assignment, enrollment, setup};
use crate::console::constants::{ACTIVITY, CONTROL};
use anyhow::Result;
use async_nats::jetstream;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use buffa::Message;
use tower::ServiceExt;
use trogon_project_membership_domain::{ProjectRole, membership_key_for};
use trogonai_proto::{peers::v1alpha1 as peer, teams::*};

#[tokio::test]
async fn signed_operator_can_pause_resume_and_cancel_without_exposing_direct_message_content() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let send = assignment(&lead, &reviewer, "operator-1");
    let accepted = quinn.send(&send).await?;
    let origin = "https://console.example";
    let (proxy, headers) = viewer(origin)?;
    let viewer = proxy
        .authenticate(&headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    let key = membership_key_for("shop", viewer.principal_id().as_str());
    let app = router(
        setup.membership.clone(),
        proxy,
        origin.into(),
        setup::tenant(),
        Some(host.clone()),
    );
    let post = |path: &str, body: Vec<u8>| {
        Request::post(path)
            .header(header::ORIGIN, origin)
            .header(header::AUTHORIZATION, headers[header::AUTHORIZATION].clone())
            .header(header::CONTENT_TYPE, "application/proto")
            .header("connect-protocol-version", "1")
            .body(Body::from(body))
    };
    let query = GetActivityRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
    };
    let control = |revision, action: &str| ControlHandoffRequest {
        project_id: query.project_id.clone(),
        team_id: query.team_id.clone(),
        handoff_id: accepted.message.message_id.clone(),
        expected_revision: Some(revision),
        action: Some(action.to_owned()),
        reason: Some("Review payment retry".into()),
        request_id: Some(format!("operator-{action}-{revision}")),
    };
    setup.roles.put(&key, ProjectRole::Member.as_str().into()).await?;
    let pause = control(1, "pause").encode_to_vec();
    assert_eq!(
        app.clone().oneshot(post(CONTROL, pause.clone())?).await?.status(),
        StatusCode::FORBIDDEN
    );
    setup
        .roles
        .put(&key, ProjectRole::Administrator.as_str().into())
        .await?;
    let initial = app.clone().oneshot(post(ACTIVITY, query.encode_to_vec())?).await?;
    assert_eq!(initial.status(), StatusCode::OK);
    let bytes = to_bytes(initial.into_body(), 65536).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains("payment retry"));
    let activity = GetActivityResponse::decode_from_slice(&bytes)?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id, accepted.message.message_id);
    assert_eq!(activity.entries[0].sender_agent_id.as_deref(), Some("quinn"));
    assert_eq!(activity.entries[0].recipient_agent_id.as_deref(), Some("remy"));
    assert_eq!(
        app.clone().oneshot(post(CONTROL, pause)?).await?.status(),
        StatusCode::OK
    );
    host.reconcile(0).await?;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        prompt_id: None,
    };
    assert!(!remy.prepare_batch(&prepare).await?.batch.is_set());
    assert_eq!(
        app.clone()
            .oneshot(post(CONTROL, control(1, "cancel").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.clone()
            .oneshot(post(CONTROL, control(2, "resume").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );
    host.reconcile(1).await?;
    assert_eq!(
        app.clone()
            .oneshot(post(CONTROL, control(3, "pause").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );
    assert!(!remy.prepare_batch(&prepare).await?.batch.is_set());
    assert_eq!(
        app.clone()
            .oneshot(post(CONTROL, control(4, "cancel").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );
    host.reconcile(2).await?;
    assert!(!remy.prepare_batch(&prepare).await?.batch.is_set());
    let next = quinn.send(&assignment(&lead, &reviewer, "operator-2")).await?;
    host.reconcile(3).await?;
    let delivered = remy.prepare_batch(&prepare).await?;
    assert_eq!(delivered.messages.len(), 1);
    assert_eq!(delivered.messages[0].metadata, next.message);
    setup.roles.delete(&key).await?;
    assert_eq!(
        app.oneshot(post(ACTIVITY, query.encode_to_vec())?).await?.status(),
        StatusCode::FORBIDDEN
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
