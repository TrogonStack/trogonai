mod constants;
mod discover;
mod watch;

use anyhow::{Result, anyhow, ensure};
use clap::{Parser, Subcommand};
use std::io::{Read, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;
use trogon_peer::{IdempotencyKey, PeerId};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequester, PeerRequesterConfig, PeerRpcClient,
    PeerTenant,
};
use trogon_team_rpc::{
    AcpTurn, ClaimedAssignment, PrivateRole, WorkRpcClient, authenticated_worker, run_attached, run_claimed,
    wait_for_private_role,
};
use trogonai_proto::peers::v1alpha1::{AttachmentRef, DetachRequest, EnrollRequest, SendRequest};
use trogonai_proto::teams::{GetWorkRequest, ProjectId, TeamId};
use uuid::Uuid;

use constants::{MAX_OPAQUE_BYTES, MAX_WAIT_SECONDS};

/// Connect a managed Agent to its existing ACP Session and process private assignments.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    /// Subject principal bound to this worker by the broker.
    #[arg(long)]
    caller: String,
    /// Broker-granted reply inbox partition.
    #[arg(long)]
    connection: String,
    #[arg(long)]
    installation: String,
    /// Native Session ID from the authoritative Session binding.
    #[arg(long)]
    session: String,
    #[arg(long)]
    collaboration: String,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Print this Session's stable Peer ID and detach.
    Enroll,
    /// Assign a private task from standard input. Prints the accepted message ID.
    Send {
        #[arg(long)]
        to: String,
        /// Reuse the original key and identical input bytes on retry.
        #[arg(long)]
        request_id: String,
    },
    /// Deliver assignments and correlated replies to this dedicated ACP Session.
    Run {
        #[arg(long)]
        acp_prefix: String,
        /// Maximum number of autonomous ACP turns in this worker invocation.
        #[arg(long, default_value = "32")]
        max_turns: std::num::NonZeroU32,
    },
    /// Complete a specific role claim with the reply to its private request.
    RunClaimed {
        #[arg(long)]
        acp_prefix: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        team: String,
        #[arg(long)]
        task: String,
        #[arg(long)]
        revision: std::num::NonZeroU64,
        #[arg(long)]
        fencing_token: std::num::NonZeroU64,
    },
    /// Claim one offer for this Session’s next private request and reply through ACP.
    RunRole {
        #[arg(long)]
        acp_prefix: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        team: String,
        #[arg(long)]
        role: String,
        /// Only claim work whose full offered budget fits this limit.
        #[arg(long)]
        max_budget: NonZeroU64,
        /// Keep scanning until a claim, an error, or this many seconds elapse.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=MAX_WAIT_SECONDS))]
        wait_seconds: Option<u64>,
    },
    /// Print eligible Peer identities, Agent labels and live availability as JSON.
    Discover {
        #[arg(long)]
        page_size: Option<u32>,
        #[arg(long)]
        page_token: Option<String>,
    },
    /// Stream complete live roster snapshots as JSON lines while remaining attached.
    Watch {
        #[arg(long)]
        page_size: Option<u32>,
        /// Stop after this many emitted snapshots, including the initial empty roster.
        #[arg(long)]
        max_snapshots: Option<NonZeroU32>,
    },
}

fn opaque(label: &str, value: impl Into<String>) -> Result<String> {
    let value = value.into();
    ensure!(
        !value.is_empty()
            && value.trim() == value.as_str()
            && value.len() <= MAX_OPAQUE_BYTES
            && !value.chars().any(char::is_control),
        "invalid {label}"
    );
    Ok(value)
}

fn read_assignment(operation: &Operation, input: impl Read) -> Result<Option<SendRequest>> {
    let Operation::Send { to, request_id } = operation else {
        return Ok(None);
    };
    let recipient = PeerId::parse(to)?;
    let key = IdempotencyKey::new(request_id)?;
    ensure!(!key.as_str().starts_with("managed-reply-"), "reserved request ID");
    let mut text = String::new();
    input
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| anyhow!("cannot read UTF-8 assignment"))?;
    ensure!(
        !text.trim().is_empty() && text.len() <= MAX_MESSAGE_BYTES,
        "invalid private assignment size"
    );
    Ok(Some(SendRequest {
        recipient_peer_id: Some(recipient.to_string()),
        idempotency_key: Some(key.as_str().to_owned()),
        text: Some(text),
        ..Default::default()
    }))
}

async fn execute(
    rpc: &PeerRpcClient,
    client: async_nats::Client,
    config: PeerRequesterConfig,
    reference: &AttachmentRef,
    session: &str,
    operation: Operation,
    assignment: Option<SendRequest>,
) -> Result<()> {
    match operation {
        Operation::Enroll => {
            let peer = PeerId::parse(reference.peer_id.as_deref().ok_or_else(|| anyhow!("missing peer ID"))?)?;
            writeln!(std::io::stdout().lock(), "{peer}")?;
        }
        Operation::Send { .. } => {
            let mut request = assignment.ok_or_else(|| anyhow!("missing assignment"))?;
            request.attachment_ref = reference.clone().into();
            let accepted = rpc
                .send(&request)
                .await
                .map_err(|_| anyhow!("assignment unconfirmed, retry with the same request ID"))?;
            let id = accepted
                .message
                .message_id
                .as_deref()
                .ok_or_else(|| anyhow!("missing assignment ID"))?;
            writeln!(
                std::io::stdout().lock(),
                "{}",
                trogon_peer::MessageId::new(id)?.as_str()
            )?;
        }
        Operation::Run { acp_prefix, max_turns } => {
            let mut turn = AcpTurn::connect(client, &acp_prefix, session).await?;
            run_attached(rpc, reference, max_turns, async |id, prompt| {
                turn.prompt(id, prompt).await
            })
            .await?;
        }
        Operation::RunClaimed {
            acp_prefix,
            project,
            team,
            task,
            revision,
            fencing_token,
        } => {
            let work = WorkRpcClient::new(client.clone(), config);
            let claim = ClaimedAssignment {
                task: GetWorkRequest {
                    project_id: ProjectId { value: project }.into(),
                    team_id: TeamId { value: Some(team) }.into(),
                    task_id: Some(task),
                },
                revision,
                fencing_token,
            };
            run_claimed(rpc, reference, &work, &claim, async |id, frame| {
                let mut turn = AcpTurn::connect(client.clone(), &acp_prefix, session).await?;
                turn.prompt(id, frame).await
            })
            .await?;
        }
        Operation::RunRole {
            acp_prefix,
            project,
            team,
            role,
            max_budget,
            wait_seconds,
        } => {
            let project = ProjectId {
                value: opaque("project", project)?,
            };
            let team = TeamId {
                value: Some(opaque("team", team)?),
            };
            let role = opaque("role", role)?;
            let work = WorkRpcClient::new(client.clone(), config);
            // Bind the local ACP consumer before reserving a task. A broken
            // prefix or missing Session stream must not strand a claim.
            let mut turn = AcpTurn::connect(client, &acp_prefix, session).await?;
            let request = PrivateRole {
                project,
                team,
                role,
                maximum_budget: max_budget,
                wait: Duration::from_secs(wait_seconds.unwrap_or_default()),
            };
            let Some(claim) = wait_for_private_role(&work, rpc, reference, request).await? else {
                writeln!(std::io::stdout().lock(), "no_work")?;
                return Ok(());
            };
            run_claimed(rpc, reference, &work, &claim, async |id, frame| {
                turn.prompt(id, frame).await
            })
            .await?;
        }
        Operation::Discover { page_size, page_token } => {
            let document = discover::discover(rpc, reference, page_size, page_token).await?;
            writeln!(std::io::stdout().lock(), "{}", serde_json::to_string(&document)?)?;
        }
        Operation::Watch {
            page_size,
            max_snapshots,
        } => {
            watch::watch(rpc, reference, page_size, max_snapshots, std::io::stdout().lock()).await?;
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let assignment = read_assignment(&options.operation, std::io::stdin().lock())?;
    let account = PeerAccount::TenantAccount {
        tenant: PeerTenant::new(options.tenant)?,
    };
    let config = PeerRequesterConfig::new(
        account,
        PeerCaller::new(&options.caller)?,
        PeerConnectionId::new(options.connection)?,
        PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
    );
    let client = authenticated_worker(&config).await?;
    let rpc = PeerRpcClient::new(
        PeerRequester::new(client.clone(), config.clone()),
        grpc_nats_micro::ContentType::Protobuf,
    );
    let enrollment = rpc
        .enroll(&EnrollRequest {
            installation_id: Some(options.installation),
            native_session_id: Some(options.session.clone()),
            collaboration_ref: Some(options.collaboration),
            connector_id: Some(Uuid::new_v4().simple().to_string()),
            display_name: Some(options.caller),
        })
        .await
        .map_err(|_| anyhow!("managed enrollment denied or unavailable"))?;
    let reference = enrollment
        .attachment
        .attachment_ref
        .as_option()
        .ok_or_else(|| anyhow!("missing attachment"))?;
    let outcome = tokio::select! {
        outcome = execute(&rpc, client.clone(), config, reference, &options.session, options.operation, assignment) => outcome,
        signal = tokio::signal::ctrl_c() => signal.map_err(Into::into),
    };
    let detach = rpc
        .detach(&DetachRequest {
            attachment_ref: reference.clone().into(),
        })
        .await;
    client.drain().await?;
    outcome?;
    detach.map_err(|_| anyhow!("cannot detach managed peer"))?;
    Ok(())
}

#[cfg(test)]
mod tests;
