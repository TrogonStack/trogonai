mod agent;
mod broker;
mod setup;

use std::time::Duration;

use anyhow::Result;
use async_nats::jetstream;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use buffa::Message;
use tower::ServiceExt;
use trogon_peer_nats::{PeerRpcClient, PeerRpcClientError};
use trogon_project_membership_domain::{ProjectRole, membership_key_for};
use trogonai_proto::{peers::v1alpha1 as peer, teams::*};

use self::{broker::Broker, setup::Setup};
use super::{router, viewer};
use crate::console::constants::{ACTIVITY, CONTROL};

fn enrollment(name: &str, connector: &str) -> peer::EnrollRequest {
    peer::EnrollRequest {
        installation_id: Some(format!("installation-{name}")),
        native_session_id: Some(format!("session-{name}")),
        connector_id: Some(connector.into()),
        collaboration_ref: Some("checkout".into()),
        display_name: Some(name.into()),
    }
}

fn assignment(from: &peer::EnrollResponse, to: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: to.peer_id.clone(),
        idempotency_key: Some(key.into()),
        text: Some("Review the payment retry after a timeout".into()),
        ..Default::default()
    }
}

fn denied(error: PeerRpcClientError) -> bool {
    matches!(error, PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) if fault.status().code == 7)
}

async fn receive(client: &PeerRpcClient, enrollment: &peer::EnrollResponse) -> Result<peer::PrepareBatchResponse> {
    let request = peer::PrepareBatchRequest {
        attachment_ref: enrollment.attachment.attachment_ref.clone(),
        prompt_id: None,
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut ticks = tokio::time::interval(Duration::from_millis(150));
        loop {
            ticks.tick().await;
            let batch = client.prepare_batch(&request).await?;
            if batch.batch.is_set() {
                return Ok(batch);
            }
        }
    })
    .await?
}

#[tokio::test]
async fn offline_handoff_recovers_over_tls_and_revocation_denies_new_work() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let js = jetstream::new(service.clone());
    let setup = Setup::new(js.clone()).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    assert!(quinn.enroll(&enrollment("remy", "one")).await.is_err_and(denied));
    let mut lead_request = enrollment("quinn", "one");
    lead_request.display_name = Some("remy".into());
    let lead = quinn.enroll(&lead_request).await?;
    let offline = remy.enroll(&enrollment("remy", "one")).await?;
    let roster = remy
        .roster(&peer::RosterRequest {
            attachment_ref: offline.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await?;
    assert!(
        roster
            .peers
            .iter()
            .any(|p| p.peer_id == lead.peer_id && p.display_name.as_deref() == Some("quinn"))
    );
    remy.detach(&peer::DetachRequest {
        attachment_ref: offline.attachment.attachment_ref.clone(),
    })
    .await?;
    drop(remy);
    let work = assignment(&lead, &offline, "checkout-1");
    let accepted = quinn.send(&work).await?;
    assert_eq!(quinn.send(&work).await?, accepted);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let remy = broker.rpc("remy").await?;
    let current = remy.enroll(&enrollment("remy", "two")).await?;
    assert_eq!(offline.peer_id, current.peer_id);
    assert_ne!(offline.attachment.attachment_ref, current.attachment.attachment_ref);
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: offline.attachment.attachment_ref.clone(),
            prompt_id: None,
        })
        .await
        .is_err()
    );
    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });
    let (mut turn, agent) = agent::start(broker.service().await?, broker.service().await?).await?;
    let worker = trogon_team_rpc::run_attached(
        &remy,
        &current.attachment.attachment_ref,
        std::num::NonZeroU32::MIN,
        async |id, prompt| turn.prompt(id, prompt).await,
    );
    tokio::time::timeout(Duration::from_secs(15), worker).await??;
    let replies = receive(&quinn, &lead).await?;
    let expected = agent.await??;
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(replies.messages[0].metadata.sender_peer_id, current.peer_id);
    assert_eq!(replies.messages[0].text.as_deref(), Some(expected.as_str()));
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id,
        accepted.message.message_id
    );
    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 2);
    assert!(
        activity
            .entries
            .iter()
            .any(|e| e.reply_to == accepted.message.message_id
                && e.sender_agent_id.as_deref() == Some("remy")
                && e.recipient_agent_id.as_deref() == Some("quinn"))
    );
    assert!(
        activity
            .entries
            .iter()
            .any(|e| e.handoff_id == accepted.message.message_id && e.status.as_deref() == Some("acknowledged"))
    );
    setup.remove_remy().await?;
    assert!(
        quinn
            .send(&assignment(&lead, &offline, "checkout-2"))
            .await
            .is_err_and(denied)
    );
    assert!(
        quinn
            .prepare_batch(&peer::PrepareBatchRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                prompt_id: None,
            })
            .await
            .is_err_and(denied)
    );
    scheduler.abort();
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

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
