//! Live TLS: signed channel post driven from a real ACP prompt elicitation.

use super::*;
use crate::console::tests::handoff_tests::{agent, broker::ReviewerGrants};
use acp_nats::{
    AcpPrefix, AcpSessionId, ClientHandler as _, NatsClientProxy, jetstream::provision::provision_streams,
    nats::commands::PromptSubject, wire::decode_request_params,
};
use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, PromptRequest,
    StringPropertySchema,
};
use anyhow::{anyhow, ensure};
use futures::StreamExt;
use serde_json::Value;
use std::num::NonZeroU64;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_team_nats::{SessionToolGrantPublisher, ToolOperationInventory};
use trogon_team_rpc::{AcpTurn, request_registered_post};
use trogonai_proto::teams::{CreateChannelRequest, JoinChannelRequest, PostToChannelRequest};

const META_POST_NONCE: &str = "trogonai/postNonce";
const POST_MESSAGE: &str = "Request the registered channel post";
const STATUS: &str = "status";
const POSTED: &str = "posted";
const ACP_PREFIX: &str = "checkout_reviewer";
const SESSION: &str = "session-remy";
const PEER_TEXT: &str = "untrusted channel post prompt";
const AGENT_REPLY: &str = "registered channel post complete";
const BROKER_ACCOUNT: &str = "demo-broker";
const WRONG_HANDOFF: &str = "wrong-handoff-1";

fn post_schema() -> ElicitationSchema {
    ElicitationSchema::new().property(
        STATUS,
        StringPropertySchema::new().enum_values(vec![POSTED.to_owned()]),
        true,
    )
}

fn post_request(nonce: &str) -> CreateElicitationRequest {
    let mut meta = serde_json::Map::new();
    meta.insert(META_POST_NONCE.to_owned(), Value::String(nonce.to_owned()));
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), post_schema());
    CreateElicitationRequest::new(mode, POST_MESSAGE).meta(meta)
}

fn post_nonce(prompt: &PromptRequest) -> Result<&str> {
    let meta = prompt.meta.as_ref().ok_or_else(|| anyhow!("missing prompt meta"))?;
    meta.get(META_POST_NONCE)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("missing prompt post nonce"))
}

fn channel_post() -> PostToChannelRequest {
    PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(3),
        request_id: Some(FIXTURE_REQUEST_ID.into()),
        text: Some(FIXTURE_TEXT.into()),
        mentions: vec![],
        reply_to: None,
    }
}

#[tokio::test]
async fn acp_registered_post_elicitation_posts_once_after_signed_approval() -> Result<()> {
    exercise_post("approve_once").await
}

#[tokio::test]
async fn acp_registered_post_denial_leaves_the_channel_empty() -> Result<()> {
    exercise_post("deny").await
}

async fn exercise_post(decision: &str) -> Result<()> {
    // The guest has dedicated ACP grants and no connection to the Team broker.
    let Some((acp_broker, agent_nats)) = Broker::packaged_review_grants(ReviewerGrants::OnDemandInput).await? else {
        return Ok(());
    };
    let broker = Broker::tool_reviewer().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.tool_permission_host().await?;
    let grants = SessionToolGrantPublisher::open(&setup.js, setup::tenant()).await?;
    let server = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    let tool_server = host.register_tool_permissions(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    assert_eq!(
        operator.activity(&setup, &host).await?.session_tool_permissions_enabled,
        Some(true)
    );
    let app = operator.router(&setup, &host);

    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
    };
    channel_invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;

    let turn = reserve_turn(&broker, host.as_ref(), "tool-permission-acp-post-1").await?;
    let remy_channels = broker.channels("remy").await?;
    let quinn_channels = broker.channels("quinn").await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(revision),
    };
    assert_eq!(remy_channels.join_channel(&join(1)).await?.revision, Some(2));
    assert_eq!(quinn_channels.join_channel(&join(2)).await?.revision, Some(3));

    let post = channel_post();
    let (handoff, _owner) = provision_owner(
        &setup,
        &turn,
        TOOL_CALL,
        OPERATION_NAME,
        OPERATION_BYTES.to_vec(),
        post.encode_to_vec(),
    )
    .await?;
    let (_, revision) = ToolOperationInventory::open(&setup.js)
        .await?
        .resolve(&handoff.operation_id)
        .await?;
    let revision = NonZeroU64::new(revision).ok_or_else(|| anyhow!("missing operation revision"))?;

    let prefix = AcpPrefix::new(ACP_PREFIX)?;
    let session = AcpSessionId::new(SESSION)?;
    let acp_service = acp_broker.service().await?;
    provision_streams(&NatsJetStreamClient::new(jetstream::new(acp_service.clone())), &prefix).await?;
    let mut prompts = acp_service.subscribe(PromptSubject::new(&prefix, &session)).await?;
    acp_service.flush().await?;

    let exercise = async {
        let mut acp = AcpTurn::connect(acp_broker.reviewer().await?, ACP_PREFIX, SESSION).await?;
        let prepare = async || {
            remy_channels
                .prepare_registered_post(
                    ToolOperationInventory::open(&setup.js).await?,
                    BROKER_ACCOUNT,
                    &handoff.operation_id,
                    revision,
                    post.clone(),
                )
                .await
        };
        assert!(
            acp.prompt_with_registered_post(WRONG_HANDOFF, PEER_TEXT, prepare().await?)
                .await
                .is_err()
        );
        assert!(quinn_channels.read_channel(&read_channel()).await?.posts.is_empty());
        let registered = prepare().await?;
        let agent = async {
            let frame = tokio::time::timeout(Duration::from_secs(15), prompts.next())
                .await?
                .ok_or_else(|| anyhow!("missing ACP prompt"))?;
            let headers = frame.headers.unwrap_or_default();
            let prompt: PromptRequest = decode_request_params("session/prompt", &headers, &frame.payload)?;
            ensure!(prompt.session_id.to_string() == SESSION, "unexpected Session");
            ensure!(
                prompt
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("message_id"))
                    .and_then(Value::as_str)
                    == Some(handoff.id.as_str()),
                "prompt must bind the handoff message id"
            );
            let nonce = post_nonce(&prompt)?.to_owned();
            let proxy = NatsClientProxy::new(
                agent_nats.clone(),
                session.clone(),
                prefix.clone(),
                Duration::from_secs(30),
            );
            ensure!(
                proxy
                    .elicitation_create(post_request("stale"))
                    .await
                    .is_err_and(|error| error.code == agent_client_protocol::ErrorCode::METHOD_NOT_FOUND),
                "stale post nonce accepted"
            );

            let result = request_registered_post(&proxy, &session, &handoff.id, &prompt).await;
            if decision == "deny" {
                ensure!(result.is_err(), "denied post accepted");
                return Ok(None);
            }
            result?;
            // Acknowledgment must mean the committed post is already readable.
            let observed = quinn_channels.read_channel(&read_channel()).await?;
            assert_eq!(observed.posts.len(), 1);
            assert_eq!(observed.posts[0].text.as_deref(), Some(FIXTURE_TEXT));
            assert_eq!(observed.posts[0].sender.as_deref(), Some("agent:remy"));
            ensure!(
                proxy
                    .elicitation_create(post_request(&nonce))
                    .await
                    .is_err_and(|error| error.code == agent_client_protocol::ErrorCode::METHOD_NOT_FOUND),
                "nonce replay accepted"
            );
            let reply = agent::answer_turn(&agent_nats, &prefix, &session, &headers, AGENT_REPLY).await?;
            Ok::<_, anyhow::Error>(Some(reply))
        };
        let review = review_post(&host, &handoff, &quinn_channels, &grants, &operator, &app, decision);
        let prompt = acp.prompt_with_registered_post(&handoff.id, PEER_TEXT, registered);
        let (reply, reviewed, answer) = tokio::join!(prompt, review, agent);
        reviewed?;
        let observed = quinn_channels.read_channel(&read_channel()).await?;
        match answer? {
            Some(text) => {
                assert_eq!(decision, "approve_once");
                assert_eq!(reply?, text);
                assert_eq!(observed.posts.len(), 1);
                assert_eq!(remy_channels.read_channel(&read_channel()).await?.posts, observed.posts);
            }
            None => {
                assert_eq!(decision, "deny");
                assert!(reply.is_err());
                assert!(observed.posts.is_empty());
            }
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(45), exercise) => result??,
        lost = maintain_attachment(&broker, &handoff) => lost?,
    }
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}
