mod activity_page_tests;
mod assigned_session_tests;
pub(super) use assigned_session_tests::provision_assigned_owner;
mod channel_tests;
mod delivery_review_tests;
mod group_tests;
mod host_process_tests;
mod input_tests;
mod outage_tests;
mod packaged_channel_tests;
mod packaged_tests;
mod tool_permission_tests;
pub(super) use packaged_tests::invoke;
mod presence_tests;
mod retirement_tests;
mod revision_tests;
mod route_tests;
mod supervised_tests;
use route_tests::enable_supervisor;
mod turn_retry_tests;
mod work_tests;

use super::super::{router, viewer, viewers};
use super::{Broker, Setup, assignment, enrollment, setup};
use crate::console::constants::{ACTIVITY, CONTROL, HISTORY};
use crate::handoff::Host;
use anyhow::Result;
use async_nats::jetstream;
use axum::{Router, http::HeaderMap};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use buffa::Message;
use std::{
    process::{Output, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};
use tower::ServiceExt;
use trogon_dashboard_auth::proxy::TrustedProxy;
use trogon_project_membership_domain::{ProjectRole, membership_key_for};
use trogonai_proto::{peers::v1alpha1 as peer, teams::*};

const ORIGIN: &str = "https://console.example";

async fn run_command(command: Command, input: Option<&str>) -> Result<Output> {
    run_command_within(command, input, Duration::from_secs(115)).await
}

async fn run_command_within(mut command: Command, input: Option<&str>, limit: Duration) -> Result<Output> {
    let mut process = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = process.stdin.take().ok_or_else(|| anyhow::anyhow!("missing stdin"))?;
    if let Some(text) = input {
        stdin.write_all(text.as_bytes()).await?;
    }
    drop(stdin);
    match timeout(limit, process.wait_with_output()).await {
        Ok(output) => Ok(output?),
        Err(_) => Err(anyhow::anyhow!(
            "packaged peer command exceeded {}s deadline",
            limit.as_secs()
        )),
    }
}

fn query() -> GetActivityRequest {
    GetActivityRequest {
        before_handoff_id: None,
        project_id: setup::project().into(),
        team_id: setup::team().into(),
    }
}

pub(super) struct Operator {
    proxy: TrustedProxy,
    headers: HeaderMap,
    key: String,
}

impl Operator {
    pub(super) async fn new() -> Result<Self> {
        let (proxy, headers) = viewer(ORIGIN)?;
        Self::from_proxy(proxy, headers).await
    }

    /// Two distinct Project-admin subjects that share one TrustedProxy JWKS.
    pub(super) async fn pair() -> Result<(Self, Self)> {
        let (proxy, [requester, approver]) = viewers(ORIGIN, ["viewer", "approver"])?;
        let requester = Self::from_proxy(proxy.clone(), requester).await?;
        let approver = Self::from_proxy(proxy, approver).await?;
        assert_ne!(requester.key, approver.key);
        Ok((requester, approver))
    }

    async fn from_proxy(proxy: TrustedProxy, headers: HeaderMap) -> Result<Self> {
        let actor = proxy
            .authenticate(&headers)
            .await?
            .credential()
            .claims()
            .subject_principal()?;
        Ok(Self {
            proxy,
            headers,
            key: membership_key_for("shop", actor.principal_id().as_str()),
        })
    }

    fn router(&self, setup: &Setup, host: &Arc<Host>) -> Router {
        router(
            setup.membership.clone(),
            self.proxy.clone(),
            ORIGIN.into(),
            setup::tenant(),
            Some(host.clone()),
            false,
        )
    }

    fn post(&self, path: &str, body: Vec<u8>) -> Result<Request<Body>> {
        Ok(Request::post(path)
            .header(header::ORIGIN, ORIGIN)
            .header(header::AUTHORIZATION, self.headers[header::AUTHORIZATION].clone())
            .header(header::CONTENT_TYPE, "application/proto")
            .header("connect-protocol-version", "1")
            .body(Body::from(body))?)
    }

    pub(super) async fn activity(&self, setup: &Setup, host: &Arc<Host>) -> Result<GetActivityResponse> {
        setup
            .roles
            .put(&self.key, ProjectRole::Administrator.as_str().into())
            .await?;
        let response = self
            .router(setup, host)
            .oneshot(self.post(ACTIVITY, query().encode_to_vec())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 65536).await?;
        assert!(!String::from_utf8_lossy(&bytes).contains("payment retry"));
        Ok(GetActivityResponse::decode_from_slice(&bytes)?)
    }
}

#[tokio::test]
async fn signed_operator_can_pause_resume_and_cancel_without_exposing_direct_message_content() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let send = assignment(&lead, &reviewer, "operator-1");
    let accepted = quinn.send(&send).await?;
    let key = &operator.key;
    let app = operator.router(&setup, &host);
    let post = |path: &str, body: Vec<u8>| operator.post(path, body);
    let query = query();
    let history = |before_revision| GetHandoffHistoryRequest {
        project_id: query.project_id.clone(),
        team_id: query.team_id.clone(),
        handoff_id: accepted.message.message_id.clone(),
        before_revision,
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
    setup.roles.put(key, ProjectRole::Member.as_str().into()).await?;
    assert_eq!(
        app.clone()
            .oneshot(post(HISTORY, history(None).encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let pause = control(1, "pause").encode_to_vec();
    assert_eq!(
        app.clone().oneshot(post(CONTROL, pause.clone())?).await?.status(),
        StatusCode::FORBIDDEN
    );
    setup.roles.put(key, ProjectRole::Administrator.as_str().into()).await?;
    let initial = app.clone().oneshot(post(ACTIVITY, query.encode_to_vec())?).await?;
    assert_eq!(initial.status(), StatusCode::OK);
    let bytes = to_bytes(initial.into_body(), 65536).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains("payment retry"));
    let activity = GetActivityResponse::decode_from_slice(&bytes)?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id, accepted.message.message_id);
    assert_eq!(activity.entries[0].sender_agent_id.as_deref(), Some("quinn"));
    assert_eq!(activity.entries[0].recipient_agent_id.as_deref(), Some("remy"));
    for _ in 0..2 {
        let response = app.clone().oneshot(post(CONTROL, pause.clone())?).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 65536).await?;
        let updated = ControlHandoffResponse::decode_from_slice(&bytes)?;
        assert_eq!(updated.entry.revision, Some(2));
        assert_eq!(updated.entry.status.as_deref(), Some("paused"));
    }
    host.reconcile(0).await?;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        prompt_id: None,
        expected_request_id: None,
        reserve_turn_for: None,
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
    let mut too_late = control(1, "cancel");
    too_late.request_id = Some("cancel-after-preparation".to_owned());
    too_late.handoff_id = next.message.message_id.clone();
    assert_eq!(
        app.clone()
            .oneshot(post(CONTROL, too_late.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let history_page = async |cursor| -> Result<GetHandoffHistoryResponse> {
        let response = app
            .clone()
            .oneshot(post(HISTORY, history(cursor).encode_to_vec())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 65536).await?;
        let raw = String::from_utf8_lossy(&bytes);
        assert!(!raw.contains("Review the payment retry after a timeout"));
        assert!(!raw.contains("operator-pause-"));
        Ok(GetHandoffHistoryResponse::decode_from_slice(&bytes)?)
    };
    let page = history_page(None).await?;
    assert_eq!(page.next_before_revision, Some(0));
    assert_eq!(page.decisions.len(), 4);
    for (decision, (revision, action)) in
        page.decisions
            .iter()
            .zip([(5, "cancel"), (4, "pause"), (3, "resume"), (2, "pause")])
    {
        assert_eq!(decision.revision, Some(revision));
        assert_eq!(decision.action.as_deref(), Some(action));
        assert_eq!(decision.reason.as_deref(), Some("Review payment retry"));
        assert_eq!(
            &membership_key_for(
                "shop",
                decision
                    .actor_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("missing decision actor"))?
            ),
            key
        );
        assert!(decision.timestamp_ms.is_some_and(|value| value > 0));
    }
    assert_eq!(history_page(Some(4)).await?.decisions, page.decisions[2..]);
    assert_eq!(
        app.clone()
            .oneshot(post(HISTORY, history(Some(0)).encode_to_vec())?)
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    let unknown = GetHandoffHistoryRequest {
        handoff_id: Some("missing".into()),
        ..history(None)
    };
    assert_eq!(
        app.clone()
            .oneshot(post(HISTORY, unknown.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    setup.roles.delete(key).await?;
    assert_eq!(
        app.clone()
            .oneshot(post(HISTORY, history(None).encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.oneshot(post(ACTIVITY, query.encode_to_vec())?).await?.status(),
        StatusCode::FORBIDDEN
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
