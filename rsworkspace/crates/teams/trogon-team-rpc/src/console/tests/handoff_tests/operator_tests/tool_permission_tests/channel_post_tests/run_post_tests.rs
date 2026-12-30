//! Packaged TLS: `team-peer run-post` reservation line, signed post, private ACK.

use super::*;
use crate::console::tests::handoff_tests::agent;
use crate::console::tests::handoff_tests::operator_tests::packaged_tests::invoke as peer_command;
use acp_nats::{
    AcpPrefix, AcpSessionId, NatsClientProxy, jetstream::provision::provision_streams, nats::commands::PromptSubject,
    wire::decode_request_params,
};
use agent_client_protocol::v1::schema::{ContentBlock, PromptRequest};
use anyhow::{anyhow, ensure};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::oneshot,
    time::timeout,
};
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_peer::{CallerId, TenantId as PeerTenantId, TrustedPeerOwner};
use trogon_team_nats::{SessionToolGrantPublisher, ToolOperationInventory};
use trogon_team_rpc::request_registered_post;
use trogonai_proto::teams::{CreateChannelRequest, JoinChannelRequest, PostToChannelRequest};

const ACP_PREFIX: &str = "checkout_reviewer";
const LEAD_PREFIX: &str = "checkout_lead";
const SESSION: &str = "session-remy";
const LEAD_SESSION: &str = "session-quinn";
const BROKER_ACCOUNT: &str = "demo-broker";
const RUN_POST_TOOL_CALL: &str = "tool-call-run-post-1";
const DENY_TOOL_CALL: &str = "tool-call-run-post-deny";
const RUN_POST_REQUEST_ID: &str = "run-post-1";
const DENY_REQUEST_ID: &str = "run-post-deny-1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    peer_id: String,
    connector_id: String,
    generation: u64,
    handoff_id: String,
    reserved_turn: u64,
}

fn channel_post(request_id: &str) -> PostToChannelRequest {
    PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(3),
        request_id: Some(request_id.into()),
        text: Some(FIXTURE_TEXT.into()),
        mentions: vec![],
        reply_to: None,
    }
}

fn run_post(broker: &Broker, sender: &str, handoff: &str) -> Result<tokio::process::Command> {
    let mut command = broker
        .peer_process("remy")?
        .ok_or_else(|| anyhow!("missing packaged team-peer"))?;
    broker.attach_operations_reader(&mut command)?;
    command.args([
        "run-post",
        "--acp-prefix",
        ACP_PREFIX,
        "--from",
        sender,
        "--handoff",
        handoff,
        "--broker-account",
        BROKER_ACCOUNT,
        "--project",
        "shop",
        "--team",
        "checkout",
        "--channel",
        CHANNEL_ID,
    ]);
    Ok(command)
}

#[tokio::test]
async fn packaged_run_post_commits_one_shared_post_and_private_ack() -> Result<()> {
    exercise_run_post("approve_once").await
}

#[tokio::test]
async fn packaged_run_post_denial_leaves_the_channel_empty() -> Result<()> {
    exercise_run_post("deny").await
}

async fn exercise_run_post(decision: &str) -> Result<()> {
    let Some((broker, agent_nats, remy_channels)) = Broker::packaged_run_post_grants().await? else {
        return Ok(());
    };
    let Some(_) = broker.peer_process("remy")? else {
        return Ok(());
    };
    let command = |caller| {
        broker
            .peer_process(caller)?
            .ok_or_else(|| anyhow!("missing peer executable"))
    };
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

    let mut enroll_remy = command("remy")?;
    enroll_remy.arg("enroll");
    let reviewer = peer_command(enroll_remy, None).await?;
    let mut enroll_quinn = command("quinn")?;
    enroll_quinn.arg("enroll");
    let sender = peer_command(enroll_quinn, None).await?;

    let quinn_channels = broker.channels("quinn").await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(revision),
    };
    assert_eq!(remy_channels.join_channel(&join(1)).await?.revision, Some(2));
    assert_eq!(quinn_channels.join_channel(&join(2)).await?.revision, Some(3));

    let owner = host.clone();
    let scheduler = tokio::spawn(async move { owner.run().await });

    let request_id = if decision == "deny" {
        DENY_REQUEST_ID
    } else {
        RUN_POST_REQUEST_ID
    };
    let tool_call = if decision == "deny" {
        DENY_TOOL_CALL
    } else {
        RUN_POST_TOOL_CALL
    };
    let post = channel_post(request_id);

    let mut send = command("quinn")?;
    send.args(["send", "--to", &reviewer, "--request-id", request_id]);
    let assignment = agent::assignment_text().await?;
    let handoff = peer_command(send, Some(&assignment)).await?;

    let prefix = AcpPrefix::new(ACP_PREFIX)?;
    let session = AcpSessionId::new(SESSION)?;
    provision_streams(&NatsJetStreamClient::new(jetstream::new(service.clone())), &prefix).await?;
    let mut prompts = service.subscribe(PromptSubject::new(&prefix, &session)).await?;
    service.flush().await?;

    let (reserved_tx, reserved_rx) = oneshot::channel::<ReservedHandoff>();

    let worker_task = async {
        let mut child = run_post(&broker, &sender, &handoff)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut writer = child.stdin.take().ok_or_else(|| anyhow!("missing stdin"))?;
        let mut lines = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("missing stdout"))?).lines();
        let line = timeout(Duration::from_secs(20), lines.next_line())
            .await
            .map_err(|_| anyhow!("reservation line timed out"))?
            .map_err(|_| anyhow!("reservation read failed"))?
            .ok_or_else(|| anyhow!("worker closed before reservation"))?;
        let reservation: Reservation = serde_json::from_str(&line).map_err(|_| anyhow!("invalid reservation line"))?;
        ensure!(reservation.handoff_id == handoff, "reservation handoff mismatch");
        let attempt = u32::try_from(reservation.reserved_turn).map_err(|_| anyhow!("reserved turn out of range"))?;
        ensure!(
            attempt == 1 && reservation.peer_id == reviewer,
            "unexpected reservation"
        );
        let turn = ReservedTurn {
            id: reservation.handoff_id.clone(),
            owner: TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("remy")?),
            peer_id: Some(reservation.peer_id),
            connector_id: Some(reservation.connector_id),
            generation: Some(reservation.generation),
            attempt,
        };
        let (reserved, _owner) = provision_owner(
            &setup,
            &turn,
            tool_call,
            OPERATION_NAME,
            OPERATION_BYTES.to_vec(),
            post.encode_to_vec(),
        )
        .await?;
        let (_, operation_revision) = ToolOperationInventory::open(&setup.js)
            .await?
            .resolve(&reserved.operation_id)
            .await?;
        let body = json!({
            "operation_id": reserved.operation_id,
            "operation_revision": operation_revision,
            "revision": 3,
            "request_id": request_id,
            "text": FIXTURE_TEXT,
        });
        reserved_tx
            .send(reserved)
            .map_err(|_| anyhow!("review waiter dropped"))?;

        writer
            .write_all(body.to_string().as_bytes())
            .await
            .map_err(|_| anyhow!("failed to write run-post stdin"))?;
        drop(writer);
        let status = timeout(Duration::from_secs(45), child.wait())
            .await
            .map_err(|_| anyhow!("run-post exceeded deadline"))?
            .map_err(|_| anyhow!("run-post wait failed"))?;
        ensure!(lines.next_line().await?.is_none(), "worker emitted private output");
        Ok::<_, anyhow::Error>(status)
    };

    let agent_task = async {
        let frame = timeout(Duration::from_secs(20), prompts.next())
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
                == Some(handoff.as_str()),
            "prompt must bind the handoff message id"
        );
        let [ContentBlock::Text(input)] = prompt.prompt.as_slice() else {
            anyhow::bail!("expected a single private Peer frame");
        };
        let frame: Value =
            serde_json::from_str(input.text.lines().last().ok_or_else(|| anyhow!("missing Peer frame"))?)?;
        ensure!(
            frame["messages"][0]["text"].as_str() == Some(assignment.as_str()),
            "assignment mismatch"
        );
        let proxy = NatsClientProxy::new(
            agent_nats.clone(),
            session.clone(),
            prefix.clone(),
            Duration::from_secs(30),
        );
        let result = request_registered_post(&proxy, &session, &handoff, &prompt).await;
        if decision == "deny" {
            ensure!(result.is_err(), "denied post accepted");
            return Ok(None);
        }
        result.map_err(|_| anyhow!("registered post request failed"))?;

        let reply = agent::answer_turn(&agent_nats, &prefix, &session, &headers, &input.text).await?;
        let answered = agent::responder(service.clone(), LEAD_PREFIX, LEAD_SESSION, reply).await?;
        let mut await_reply = command("quinn")?;
        await_reply.args([
            "await-reply",
            "--from",
            &reviewer,
            "--reply-to",
            &handoff,
            "--acp-prefix",
            LEAD_PREFIX,
        ]);
        ensure!(
            peer_command(await_reply, None).await?.is_empty(),
            "lead emitted private output"
        );
        answered.await??;
        Ok::<_, anyhow::Error>(Some(()))
    };

    let review_task = async {
        let reserved = reserved_rx.await.map_err(|_| anyhow!("missing reserved handoff"))?;
        review_post(&host, &reserved, &quinn_channels, &grants, &operator, &app, decision).await
    };

    let exercise = async { tokio::try_join!(worker_task, agent_task, review_task) };
    let (status, answer, ()) = timeout(Duration::from_secs(60), exercise).await??;
    let observed = quinn_channels.read_channel(&read_channel()).await?;
    match answer {
        Some(()) => {
            assert_eq!(decision, "approve_once");
            ensure!(status.success(), "run-post exited unsuccessfully");

            assert_eq!(observed.posts.len(), 1);
            ensure!(
                observed.posts[0].text.as_deref() == Some(FIXTURE_TEXT),
                "incorrect channel content"
            );
            assert_eq!(observed.posts[0].sender.as_deref(), Some("agent:remy"));
            ensure!(
                remy_channels.read_channel(&read_channel()).await?.posts == observed.posts,
                "readers disagree"
            );
            let activity = operator.activity(&setup, &host).await?;
            assert!(
                activity.entries.iter().any(|entry| {
                    entry.handoff_id.as_deref() == Some(handoff.as_str())
                        && entry.status.as_deref() == Some("acknowledged")
                }),
                "missing acknowledged original handoff"
            );
            assert_eq!(
                activity
                    .entries
                    .iter()
                    .filter(|entry| entry.reply_to.as_deref() == Some(handoff.as_str())
                        && entry.status.as_deref() == Some("acknowledged"))
                    .count(),
                1
            );
        }
        None => {
            assert_eq!(decision, "deny");
            ensure!(!status.success(), "denied run-post must fail");
            assert!(observed.posts.is_empty(), "denied post must not commit");
            assert!(remy_channels.read_channel(&read_channel()).await?.posts.is_empty());
        }
    }
    scheduler.abort();
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}
