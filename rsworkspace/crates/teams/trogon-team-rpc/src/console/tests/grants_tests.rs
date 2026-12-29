//! Packaged `team-grants` blocks exercised on a real TLS broker.
//!
//! Bazel supplies `TROGONAI_TEAM_TEST_GRANTS`. Cargo unit tests skip when the
//! packaged binary is absent.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use async_nats::ServerError;
use futures::StreamExt;
use nkeys::KeyPair;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::mpsc::{self, Receiver};
use trogon_nats::{NKeySeed, NatsAuth, test_support::TlsTestServer};
use trogon_std::env::{ReadEnv, SystemEnv};

const DENIAL: Duration = Duration::from_secs(2);
const REPLY: Duration = Duration::from_secs(5);
const TENANT: &str = "demo";
const CALLER: &str = "sol";
const CONNECTION: &str = "c1";
const PRIVATE_CALLER: &str = "remy";
const PRIVATE_CONNECTION: &str = "c2";
const OWN_LIST: &str = "peer.v1.sol.TeamChannelService.ListChannels";
const OTHER_LIST: &str = "peer.v1.remy.TeamChannelService.ListChannels";
const ADMIN_CREATE: &str = "peer.v1.sol.TeamChannelService.CreateChannel";
const DIRECT_HISTORY: &str = "$JS.API.STREAM.MSG.GET.CHANNEL_HISTORY";
const OTHER_INBOX: &str = "_INBOX.demo.sol.c2.>";
const OWN_INBOX: &str = "_INBOX.demo.sol.c1";
const WORK_CLAIM: &str = "peer.v1.sol.TeamWorkService.ClaimWork";
const WORK_RENEW: &str = "peer.v1.sol.TeamWorkService.RenewWork";
const WORK_PRIVATE_CLAIM: &str = "peer.v1.sol.TeamWorkService.ClaimPrivateWork";
const PRIVATE_CLAIM: &str = "peer.v1.remy.TeamWorkService.ClaimPrivateWork";
const PRIVATE_ORDINARY_CLAIM: &str = "peer.v1.remy.TeamWorkService.ClaimWork";
const PRIVATE_RENEW: &str = "peer.v1.remy.TeamWorkService.RenewWork";
const PRIVATE_INBOX: &str = "_INBOX.demo.remy.c2";
const WORK_FOREIGN_INBOX: &str = "_INBOX.demo.remy.c2.>";
const PRIVATE_FOREIGN_INBOX: &str = "_INBOX.demo.sol.c1.>";
const ACP_PREFIX: &str = "checkout_reviewer";
const ACP_SESSION: &str = "session-remy";
const ACP_RESPONDER_INBOX: &str = "_INBOX.demo.acp:responder.checkout_reviewer";
const ACP_OWN_PROMPT: &str = "checkout_reviewer.v1.session.session-remy.agent.prompt";
const ACP_OWN_CANCEL: &str = "checkout_reviewer.v1.session.session-remy.agent.cancel";
const ACP_OWN_RESPONSE: &str = "checkout_reviewer.v1.session.session-remy.agent.response";
const ACP_PEER_SEND: &str = "peer.v1.remy.PeerService.Send";
const ACP_RESPONDER_INBOX_WILDCARD: &str = "_INBOX.demo.acp:responder.checkout_reviewer.>";

pub(super) fn packaged_grants() -> Result<Option<std::path::PathBuf>> {
    let Some(path) = SystemEnv.var_os("TROGONAI_TEAM_TEST_GRANTS") else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        ensure!(
            SystemEnv.var_os("TEST_SRCDIR").is_none(),
            "missing packaged team-grants"
        );
        return Ok(None);
    };
    Ok(Some(path.into()))
}

pub(super) async fn render_permissions(program: &std::path::Path, args: &[&str]) -> Result<Value> {
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(
            SystemEnv
                .var_os("LLVM_PROFILE_FILE")
                .map(|profile| ("LLVM_PROFILE_FILE", profile)),
        )
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = command.output().await?;
    ensure!(output.status.success(), "packaged team-grants failed");
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub(super) async fn render_grant_block(
    program: &std::path::Path,
    caller: &str,
    connection: &str,
    grants: &[&str],
) -> Result<Value> {
    let mut args = Vec::with_capacity(6 + grants.len() * 2);
    args.extend(["--tenant", TENANT, "--caller", caller, "--connection", connection]);
    for grant in grants {
        args.push("--grant");
        args.push(*grant);
    }
    render_permissions(program, &args).await
}

async fn connect(
    server: &TlsTestServer,
    key: &KeyPair,
    inbox: Option<&str>,
) -> Result<(async_nats::Client, Receiver<ServerError>)> {
    let seed = NKeySeed::parse(&key.seed()?).ok_or_else(|| anyhow!("invalid generated credential"))?;
    let (send, errors) = mpsc::channel(8);
    let mut options = server
        .connect_options(NatsAuth::NKey(seed))
        .await
        .map_err(|_| anyhow!("TLS setup failed"))?
        .event_callback(move |event| {
            if let async_nats::Event::ServerError(error) = event {
                let _ = send.try_send(error);
            }
            std::future::ready(())
        });
    if let Some(inbox) = inbox {
        options = options.custom_inbox_prefix(inbox.to_owned());
    }
    let client = options.connect(server.address()).await?;
    assert!(client.server_info().tls_required);
    Ok((client, errors))
}

async fn deny_publish(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) -> Result<()> {
    client.publish(subject.to_owned(), "probe".into()).await?;
    client.flush().await?;
    let error = tokio::time::timeout(DENIAL, errors.recv())
        .await
        .map_err(|_| anyhow!("permissions denial timed out for publish {subject}"))?
        .ok_or_else(|| anyhow!("missing permissions denial for publish {subject}"))?;
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
    Ok(())
}

async fn deny_subscribe(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) -> Result<()> {
    let _subscription = client.subscribe(subject.to_owned()).await?;
    client.flush().await?;
    let error = tokio::time::timeout(DENIAL, errors.recv())
        .await
        .map_err(|_| anyhow!("permissions denial timed out for subscribe {subject}"))?
        .ok_or_else(|| anyhow!("missing permissions denial for subscribe {subject}"))?;
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Subscription to {subject:?}"))
    );
    Ok(())
}

async fn admit_request(
    responder: &async_nats::Client,
    client: &async_nats::Client,
    errors: &mut Receiver<ServerError>,
    subject: &'static str,
) -> Result<()> {
    let mut requests = responder.subscribe(subject).await?;
    trogon_nats::test_support::confirm_subscribed(responder).await?;
    let serve = async {
        let request = requests.next().await.ok_or_else(|| anyhow!("missing request"))?;
        let inbox = request.reply.ok_or_else(|| anyhow!("missing reply subject"))?;
        responder.publish(inbox, request.subject.to_string().into()).await?;
        responder.flush().await?;
        Ok::<_, anyhow::Error>(())
    };
    let ask = async {
        let response = client.request(subject, "probe".into()).await?;
        assert_eq!(response.payload.as_ref(), subject.as_bytes());
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(REPLY, async { tokio::try_join!(serve, ask) })
        .await
        .map_err(|_| anyhow!("authorized request timed out for {subject}"))??;
    ensure!(errors.try_recv().is_err(), "unexpected broker denial for {subject}");
    Ok(())
}

pub(super) fn authorization_users(users: Value) -> String {
    format!("jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {users}}}")
}

pub(super) fn service_user(service: &KeyPair) -> Value {
    json!({
        "nkey": service.public_key(),
        "permissions": { "publish": [">"], "subscribe": [">"] }
    })
}

pub(super) fn caller_user(key: &KeyPair, permissions: Value) -> Value {
    json!({
        "nkey": key.public_key(),
        "permissions": permissions
    })
}

#[tokio::test]
async fn packaged_team_grants_channel_block_admits_own_publish_and_reply_over_tls() -> Result<()> {
    let Some(program) = packaged_grants()? else {
        return Ok(());
    };
    let permissions = render_grant_block(&program, CALLER, CONNECTION, &["channel"]).await?;

    let service = KeyPair::new_user();
    let caller = KeyPair::new_user();
    let users = json!([service_user(&service), caller_user(&caller, permissions)]);
    let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;

    let (responder, _) = connect(&server, &service, None).await?;
    let (client, mut errors) = connect(&server, &caller, Some(OWN_INBOX)).await?;
    admit_request(&responder, &client, &mut errors, OWN_LIST).await?;

    deny_publish(&client, &mut errors, OTHER_LIST).await?;
    deny_publish(&client, &mut errors, ADMIN_CREATE).await?;
    deny_publish(&client, &mut errors, DIRECT_HISTORY).await?;
    deny_publish(&client, &mut errors, "peer.v1.sol.PeerService.Send").await?;
    deny_publish(&client, &mut errors, "peer.v1.sol.TeamInputService.AnswerSessionInput").await?;
    deny_subscribe(&client, &mut errors, OTHER_INBOX).await?;

    Ok(())
}

#[tokio::test]
async fn packaged_team_grants_work_and_private_role_blocks_isolate_principals_over_tls() -> Result<()> {
    let Some(program) = packaged_grants()? else {
        return Ok(());
    };
    let work_permissions = render_grant_block(&program, CALLER, CONNECTION, &["work"]).await?;
    let private_permissions =
        render_grant_block(&program, PRIVATE_CALLER, PRIVATE_CONNECTION, &["private-role"]).await?;

    let service = KeyPair::new_user();
    let work_caller = KeyPair::new_user();
    let private_caller = KeyPair::new_user();
    let users = json!([
        service_user(&service),
        caller_user(&work_caller, work_permissions),
        caller_user(&private_caller, private_permissions),
    ]);
    let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;

    let (responder, _) = connect(&server, &service, None).await?;
    let (work, mut work_errors) = connect(&server, &work_caller, Some(OWN_INBOX)).await?;
    let (private, mut private_errors) = connect(&server, &private_caller, Some(PRIVATE_INBOX)).await?;

    for subject in [WORK_CLAIM, WORK_RENEW] {
        admit_request(&responder, &work, &mut work_errors, subject).await?;
    }
    admit_request(&responder, &private, &mut private_errors, PRIVATE_CLAIM).await?;

    for subject in [WORK_PRIVATE_CLAIM, PRIVATE_ORDINARY_CLAIM] {
        deny_publish(&work, &mut work_errors, subject).await?;
    }
    deny_subscribe(&work, &mut work_errors, WORK_FOREIGN_INBOX).await?;
    for subject in [PRIVATE_ORDINARY_CLAIM, PRIVATE_RENEW, WORK_PRIVATE_CLAIM] {
        deny_publish(&private, &mut private_errors, subject).await?;
    }
    deny_subscribe(&private, &mut private_errors, PRIVATE_FOREIGN_INBOX).await?;
    Ok(())
}

#[tokio::test]
async fn packaged_team_grants_allow_requesting_but_never_answering_human_input_over_tls() -> Result<()> {
    let Some(program) = packaged_grants()? else {
        return Ok(());
    };
    let permissions = render_grant_block(&program, CALLER, CONNECTION, &["peer", "job", "input"]).await?;
    let service = KeyPair::new_user();
    let caller = KeyPair::new_user();
    let users = json!([service_user(&service), caller_user(&caller, permissions)]);
    let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;
    let (responder, _) = connect(&server, &service, None).await?;
    let (client, mut errors) = connect(&server, &caller, Some(OWN_INBOX)).await?;

    for subject in [
        "peer.v1.sol.PeerService.Send",
        "peer.v1.sol.PeerService.AcknowledgeBatch",
        "peer.v1.sol.TeamJobService.SubmitReview",
        "peer.v1.sol.TeamJobService.SubmitStepResult",
        "peer.v1.sol.TeamInputService.RequestSessionInput",
        "peer.v1.sol.TeamInputService.GetSessionInput",
    ] {
        admit_request(&responder, &client, &mut errors, subject).await?;
    }
    for subject in [
        "peer.v1.sol.TeamInputService.AnswerSessionInput",
        "peer.v1.remy.TeamInputService.GetSessionInput",
        "peer.v1.remy.PeerService.Send",
        "peer.v1.sol.TeamJobService.CancelJob",
        WORK_CLAIM,
        OWN_LIST,
    ] {
        deny_publish(&client, &mut errors, subject).await?;
    }
    Ok(())
}

#[tokio::test]
async fn packaged_team_grants_allow_exact_tool_permission_workers_but_never_decide_over_tls() -> Result<()> {
    let Some(program) = packaged_grants()? else {
        return Ok(());
    };
    let permissions = render_grant_block(&program, CALLER, CONNECTION, &["tool-permission"]).await?;
    let service = KeyPair::new_user();
    let caller = KeyPair::new_user();
    let users = json!([service_user(&service), caller_user(&caller, permissions)]);
    let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;
    let (responder, _) = connect(&server, &service, None).await?;
    let (client, mut errors) = connect(&server, &caller, Some(OWN_INBOX)).await?;

    for subject in [
        "peer.v1.sol.TeamToolPermissionService.RequestSessionToolPermission",
        "peer.v1.sol.TeamToolPermissionService.GetSessionToolPermission",
        "peer.v1.sol.TeamToolPermissionService.ConsumeSessionToolPermission",
        "peer.v1.sol.TeamToolPermissionService.WithdrawSessionToolPermission",
    ] {
        admit_request(&responder, &client, &mut errors, subject).await?;
    }
    for subject in [
        "peer.v1.sol.TeamToolPermissionService.DecideSessionToolPermission",
        "peer.v1.remy.TeamToolPermissionService.GetSessionToolPermission",
        "peer.v1.sol.TeamInputService.RequestSessionInput",
        "peer.v1.sol.PeerService.Send",
        OWN_LIST,
    ] {
        deny_publish(&client, &mut errors, subject).await?;
    }
    Ok(())
}

#[tokio::test]
async fn packaged_team_grants_acp_client_and_responder_confine_assigned_session_over_tls() -> Result<()> {
    let Some(program) = packaged_grants()? else {
        return Ok(());
    };
    let client_permissions = render_permissions(
        &program,
        &[
            "--tenant",
            TENANT,
            "--caller",
            PRIVATE_CALLER,
            "--connection",
            PRIVATE_CONNECTION,
            "--grant",
            "peer",
            "--grant",
            "acp-client",
            "--acp-prefix",
            ACP_PREFIX,
            "--acp-session",
            ACP_SESSION,
            "--acp-replies",
        ],
    )
    .await?;
    let responder_permissions = render_permissions(
        &program,
        &[
            "--tenant",
            TENANT,
            "--grant",
            "acp-responder",
            "--acp-prefix",
            ACP_PREFIX,
            "--acp-session",
            ACP_SESSION,
        ],
    )
    .await?;

    let service = KeyPair::new_user();
    let client_key = KeyPair::new_user();
    let responder_key = KeyPair::new_user();
    let users = json!([
        service_user(&service),
        caller_user(&client_key, client_permissions),
        caller_user(&responder_key, responder_permissions),
    ]);
    let server = TlsTestServer::start_with_configuration(&authorization_users(users)).await;

    let (service_client, _) = connect(&server, &service, None).await?;
    let (client, mut client_errors) = connect(&server, &client_key, Some(PRIVATE_INBOX)).await?;
    let (responder, mut responder_errors) = connect(&server, &responder_key, Some(ACP_RESPONDER_INBOX)).await?;

    for subject in [ACP_PEER_SEND, ACP_OWN_PROMPT, ACP_OWN_CANCEL] {
        admit_request(&service_client, &client, &mut client_errors, subject).await?;
    }
    admit_request(&service_client, &responder, &mut responder_errors, ACP_OWN_RESPONSE).await?;

    for subject in [
        "checkout_reviewer.v1.session.session-other.agent.prompt",
        "checkout_reviewer.v1.session.session-other.agent.cancel",
        "checkout_lead.v1.session.session-remy.agent.prompt",
        "$JS.API.STREAM.MSG.GET.CHECKOUT_LEAD_CLIENT_OPS",
        "$JS.API.STREAM.MSG.GET.CHECKOUT_LEAD_RESPONSES",
        "$JS.API.STREAM.CREATE.CHECKOUT_REVIEWER_CLIENT_OPS",
        "$KV.TEAM_SESSIONS.assigned-probe",
        "$KV.TEAM_SESSION_ASSIGNMENTS.assigned-probe",
        ADMIN_CREATE,
        "peer.v1.sol.PeerService.Send",
    ] {
        deny_publish(&client, &mut client_errors, subject).await?;
    }
    deny_subscribe(&client, &mut client_errors, PRIVATE_FOREIGN_INBOX).await?;
    deny_subscribe(&client, &mut client_errors, ACP_RESPONDER_INBOX_WILDCARD).await?;
    deny_subscribe(&client, &mut client_errors, "checkout_lead.v1.session.*.client.>").await?;

    for subject in [
        "checkout_reviewer.v1.session.session-remy.client.elicitation.create",
        "checkout_reviewer.v1.session.session-remy.client.session.request_permission",
        "checkout_reviewer.v1.session.session-other.agent.response",
        "checkout_lead.v1.session.session-remy.agent.response",
        ACP_PEER_SEND,
        "$JS.API.STREAM.MSG.GET.CHECKOUT_LEAD_COMMANDS",
        "$JS.API.STREAM.CREATE.CHECKOUT_REVIEWER_COMMANDS",
        "$KV.TEAM_SESSIONS.assigned-probe",
        "$KV.TEAM_SESSION_ASSIGNMENTS.assigned-probe",
        "peer.v1.remy.TeamChannelService.CreateChannel",
    ] {
        deny_publish(&responder, &mut responder_errors, subject).await?;
    }
    deny_subscribe(&responder, &mut responder_errors, WORK_FOREIGN_INBOX).await?;
    deny_subscribe(&responder, &mut responder_errors, "_INBOX.other.>").await?;
    deny_subscribe(&responder, &mut responder_errors, "checkout_lead.v1.global.agent.>").await?;

    Ok(())
}
