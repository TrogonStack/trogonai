mod constants;
mod cycle;
mod discover;
#[path = "../common/operations_reader.rs"]
mod operations_reader;
mod run_post;
mod status;
mod watch;

use anyhow::{Result, anyhow, ensure};
use buffa::Enumeration as _;
use clap::{ArgGroup, Parser, Subcommand};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;
use tokio::time::{Instant, sleep_until, timeout_at};
use trogon_peer::{IdempotencyKey, MessageId, PeerId};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequester, PeerRequesterConfig, PeerRpcClient,
    PeerRpcClientError, PeerTenant,
};
use trogon_team::ChannelScope;
use trogon_team_rpc::{
    AcpTurn, ChannelRpcClient, ClaimedAssignment, InputRpcClient, PrivateRole, ReviewPromptStrategy, ReviewScope,
    WorkRpcClient, authenticated_worker, prompt_managed_turn, run_attached, run_attached_post, run_attached_reply,
    run_claimed, wait_for_private_role,
};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1::{
    AttachmentRef, DetachRequest, EnrollRequest, PrivateRoleTarget, SendRequest, SendResponse,
};
use trogonai_proto::teams::{GetWorkRequest, ProjectId, TeamId};
use uuid::Uuid;

use constants::{
    MAX_OPAQUE_BYTES, MAX_REQUIRED_CAPABILITIES, MAX_WAIT_SECONDS, NO_ELIGIBLE_WORKER, QUEUE_BACKOFF, SENDER_HEARTBEAT,
    WORKER_BACKOFF,
};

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
    #[command(group(ArgGroup::new("address").required(true).args(["to", "role"])))]
    Send {
        /// Direct peer recipient. Exclusive with `--role`.
        #[arg(long, conflicts_with_all = ["role", "budget", "require_capability", "wait_for_worker_seconds", "queue_for_seconds"])]
        to: Option<String>,
        /// Private role target. Exclusive with `--to`; requires `--budget`.
        #[arg(long, requires = "budget", conflicts_with = "to")]
        role: Option<String>,
        /// Positive budget the selected private role worker must cover.
        #[arg(long, requires = "role", conflicts_with = "to")]
        budget: Option<NonZeroU64>,
        /// Opaque capabilities the selected worker must hold. Duplicates are rejected.
        #[arg(long = "require-capability", requires = "role", conflicts_with = "to")]
        require_capability: Vec<String>,
        /// Reuse the original key and identical input bytes on retry.
        #[arg(long = "request-id", alias = "key")]
        key: String,
        /// Retry only an explicit no-eligible-worker fault until a worker appears or this many seconds elapse.
        #[arg(
            long = "wait-for-worker-seconds",
            requires = "role",
            conflicts_with_all = ["to", "queue_for_seconds"],
            value_parser = clap::value_parser!(u64).range(1..=MAX_WAIT_SECONDS)
        )]
        wait_for_worker_seconds: Option<u64>,
        /// Queue the encrypted role request until a worker accepts or the deadline passes.
        #[arg(
            long = "queue-for-seconds",
            requires = "role",
            conflicts_with_all = ["to", "wait_for_worker_seconds"],
            value_parser = clap::value_parser!(u32).range(1..=300)
        )]
        queue_for_seconds: Option<u32>,
    },
    /// Run one implementation, private review and revision, then deliver the final reply to this Session.
    ReviewCycle(cycle::Options),
    /// Deliver assignments and correlated replies to this dedicated ACP Session.
    Run {
        #[arg(long)]
        acp_prefix: String,
        /// Maximum number of autonomous ACP turns in this worker invocation.
        #[arg(long, default_value = "32")]
        max_turns: std::num::NonZeroU32,
        /// Opt-in Team project for a signed review choice before each prompt.
        /// Requires `--review-team`.
        #[arg(long, requires = "review_team")]
        review_project: Option<String>,
        /// Opt-in Team ID paired with `--review-project`.
        #[arg(long, requires = "review_project")]
        review_team: Option<String>,
        /// Let ACP request one review during the prompt instead of requiring it up front.
        #[arg(long, requires_all = ["review_project", "review_team"])]
        review_on_demand: bool,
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
    /// Look up an original sender receipt by request ID. Prints JSON status.
    Status {
        /// Reuse the original send key. Never a managed-reply prefix.
        #[arg(long = "request-id", alias = "key", value_parser = status::request_key)]
        key: IdempotencyKey,
    },
    /// Consume exactly one correlated reply for this Session through ACP.
    AwaitReply {
        /// Reviewer Peer that must send the reply.
        #[arg(long, value_parser = |s: &str| PeerId::parse(s))]
        from: PeerId,
        /// Original request the reply must correlate to.
        #[arg(long, value_parser = |s: &str| MessageId::new(s))]
        reply_to: MessageId,
        #[arg(long)]
        acp_prefix: String,
    },
    /// Reserve one pinned handoff turn and prepare a registered channel post.
    RunPost {
        #[arg(long)]
        acp_prefix: String,
        /// Peer that must send the original handoff.
        #[arg(long, value_parser = |s: &str| PeerId::parse(s))]
        from: PeerId,
        /// Exact handoff message the worker must consume.
        #[arg(long, value_parser = |s: &str| MessageId::new(s))]
        handoff: MessageId,
        /// Broker account recorded on the trusted tool operation.
        #[arg(long)]
        broker_account: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        team: String,
        #[arg(long)]
        channel: String,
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

fn required_capabilities(values: &[String]) -> Result<Vec<String>> {
    let mut capabilities = BTreeSet::new();
    for value in values {
        let capability = opaque("capability", value.clone())?;
        ensure!(capabilities.insert(capability), "duplicate required capability");
    }
    ensure!(
        capabilities.len() <= MAX_REQUIRED_CAPABILITIES,
        "too many required capabilities"
    );
    Ok(capabilities.into_iter().collect())
}

fn read_private_body(input: impl Read) -> Result<String> {
    let mut text = String::new();
    input
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| anyhow!("cannot read UTF-8 assignment"))?;
    ensure!(
        !text.trim().is_empty() && text.len() <= MAX_MESSAGE_BYTES,
        "invalid private assignment size"
    );
    Ok(text)
}

fn read_assignment(operation: &Operation, input: impl Read) -> Result<Option<SendRequest>> {
    if let Operation::ReviewCycle(options) = operation {
        return Ok(Some(options.assignment(read_private_body(input)?)?));
    }
    let Operation::Send {
        to,
        role,
        budget,
        require_capability,
        key,
        wait_for_worker_seconds: _,
        queue_for_seconds,
    } = operation
    else {
        return Ok(None);
    };
    let key = status::request_key(key)?;
    let text = read_private_body(input)?;
    match (to.as_deref(), role.as_deref(), *budget, require_capability.as_slice()) {
        (Some(to), None, None, []) => {
            let recipient = PeerId::parse(to)?;
            Ok(Some(SendRequest {
                recipient_peer_id: Some(recipient.to_string()),
                idempotency_key: Some(key.as_str().to_owned()),
                text: Some(text),
                ..Default::default()
            }))
        }
        (None, Some(role), Some(budget), capabilities) => {
            let role_id = opaque("role", role)?;
            let required_capabilities = required_capabilities(capabilities)?;
            Ok(Some(SendRequest {
                idempotency_key: Some(key.as_str().to_owned()),
                text: Some(text),
                private_role: PrivateRoleTarget {
                    role_id: Some(role_id),
                    budget: Some(budget.get()),
                    required_capabilities,
                }
                .into(),
                queue_for_seconds: *queue_for_seconds,
                ..Default::default()
            }))
        }
        _ => Err(anyhow!("malformed send address")),
    }
}

/// True only for the host's explicit empty private-role selection. Auth,
/// conflicts and transport ambiguity must never match.
fn is_no_eligible_worker(code: i32, message: &str) -> bool {
    code == Code::NOT_FOUND.to_i32() && message == NO_ELIGIBLE_WORKER
}

fn no_eligible_worker(error: &PeerRpcClientError) -> bool {
    match error {
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) => {
            is_no_eligible_worker(fault.status().code, fault.message())
        }
        _ => false,
    }
}

fn unconfirmed() -> anyhow::Error {
    anyhow!("assignment unconfirmed, retry with the same request ID")
}

/// Retry an explicit selection miss with identical terms. Once the host
/// confirms durable queuing, poll by key without sending the private body.
async fn wait_for_role_worker(
    rpc: &PeerRpcClient,
    reference: &AttachmentRef,
    request: &SendRequest,
    wait: Duration,
) -> Result<MessageId> {
    let deadline = Instant::now() + wait;
    let queued = request.queue_for_seconds.is_some();
    let backoff = if queued { QUEUE_BACKOFF } else { WORKER_BACKOFF };
    let mut receipt_deadline = None;
    let mut renew_at = Instant::now() + SENDER_HEARTBEAT;
    loop {
        if let Some(until) = receipt_deadline {
            let key = request.idempotency_key.as_deref().ok_or_else(unconfirmed)?;
            match timeout_at(deadline, status::lookup(rpc, reference, key)).await {
                Ok(Ok(status::Receipt::Message { id, .. })) => return Ok(id),
                Ok(Ok(status::Receipt::Queued(observed))) if observed == until => {}
                Ok(Ok(status::Receipt::QueueExpired(observed))) if observed == until => {
                    return Err(anyhow!("assignment expired before acceptance"));
                }
                _ => return Err(unconfirmed()),
            }
        } else {
            // A timeout during a write is ambiguous. Never retry it automatically.
            match timeout_at(deadline, rpc.send(request)).await {
                Ok(Ok(response)) if !queued_receipt(&response)? => return accepted_id(&response),
                Ok(Ok(response)) if queued => receipt_deadline = response.queued_until_ms,
                Ok(Err(error)) if !queued && no_eligible_worker(&error) => {}
                _ => return Err(unconfirmed()),
            }
        }
        sleep_until(deadline.min(Instant::now() + backoff)).await;
        if Instant::now() >= deadline {
            return Err(if queued {
                unconfirmed()
            } else {
                anyhow!(NO_ELIGIBLE_WORKER)
            });
        }
        // Heartbeats and sends append to the same Peer. Serialize them.
        if Instant::now() >= renew_at {
            timeout_at(deadline, watch::heartbeat(rpc, reference))
                .await
                .map_err(|_| unconfirmed())??;
            renew_at = Instant::now() + SENDER_HEARTBEAT;
        }
    }
}

/// True only for a durable queue receipt: no accepted message and a positive
/// `queued_until_ms`. Both fields together, neither field, or a non-positive
/// deadline are rejected and must not be retried as success.
fn queued_receipt(response: &SendResponse) -> Result<bool> {
    let queued = match response.queued_until_ms {
        Some(deadline) if deadline > 0 => true,
        Some(_) => return Err(unconfirmed()),
        None => false,
    };
    match (response.message.is_set(), queued) {
        (false, true) => Ok(true),
        (true, false) => Ok(false),
        _ => Err(unconfirmed()),
    }
}

async fn send_assignment(
    rpc: &PeerRpcClient,
    reference: &AttachmentRef,
    mut request: SendRequest,
    wait_for_worker_seconds: Option<u64>,
) -> Result<()> {
    request.attachment_ref = reference.clone().into();
    let id = match wait_for_worker_seconds.or(request.queue_for_seconds.map(u64::from)) {
        None => accepted_id(&rpc.send(&request).await.map_err(|_| unconfirmed())?)?,
        Some(seconds) => wait_for_role_worker(rpc, reference, &request, Duration::from_secs(seconds)).await?,
    };
    writeln!(std::io::stdout().lock(), "{}", id.as_str())?;
    Ok(())
}

fn accepted_id(response: &SendResponse) -> Result<MessageId> {
    ensure!(response.queued_until_ms.is_none(), unconfirmed());
    let id = response.message.message_id.as_deref().ok_or_else(unconfirmed)?;
    MessageId::new(id).map_err(|_| unconfirmed())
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
        Operation::Send {
            wait_for_worker_seconds,
            ..
        } => {
            let request = assignment.ok_or_else(|| anyhow!("missing assignment"))?;
            send_assignment(rpc, reference, request, wait_for_worker_seconds).await?;
        }
        Operation::ReviewCycle(options) => {
            cycle::run(
                rpc,
                reference,
                client,
                session,
                options,
                assignment.ok_or_else(unconfirmed)?,
            )
            .await?;
        }
        Operation::Run {
            acp_prefix,
            max_turns,
            review_project,
            review_team,
            review_on_demand,
        } => {
            let mut turn = AcpTurn::connect(client.clone(), &acp_prefix, session).await?;
            let review = match (review_project, review_team) {
                (None, None) => None,
                (Some(project), Some(team)) => Some((
                    InputRpcClient::new(client, config),
                    ReviewScope {
                        project: ProjectId {
                            value: opaque("review-project", project)?,
                        },
                        team: TeamId {
                            value: Some(opaque("review-team", team)?),
                        },
                    },
                    if review_on_demand {
                        ReviewPromptStrategy::OnDemand
                    } else {
                        ReviewPromptStrategy::BeforePrompt
                    },
                )),
                _ => return Err(anyhow!("review project and team must be paired")),
            };
            run_attached(rpc, reference, max_turns, async |id, prompt| {
                let review = review
                    .as_ref()
                    .map(|(input, scope, strategy)| (input, scope, *strategy));
                prompt_managed_turn(&mut turn, reference, id, prompt, review).await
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
        Operation::Status { key } => {
            let document = status::lookup(rpc, reference, key.as_str()).await?;
            writeln!(std::io::stdout().lock(), "{}", serde_json::to_string(&document)?)?;
        }
        Operation::AwaitReply {
            from,
            reply_to,
            acp_prefix,
        } => {
            let mut turn = AcpTurn::connect(client, &acp_prefix, session).await?;
            run_attached_reply(rpc, reference, reply_to, from, async |id, prompt| {
                turn.prompt(id, prompt).await
            })
            .await?;
        }
        Operation::RunPost {
            acp_prefix,
            from,
            handoff,
            broker_account,
            project,
            team,
            channel,
        } => {
            let tenant = config.account().tenant().as_str();
            let project = opaque("project", project)?;
            let team = opaque("team", team)?;
            let channel = opaque("channel", channel)?;
            let broker_account = opaque("broker-account", broker_account)?;
            ChannelScope::new(tenant, &project, &team, &channel)?;
            // Bind ACP before waiting for the handoff so a broken prefix cannot
            // leave a reserved turn stranded after registration starts.
            let mut turn = AcpTurn::connect(client.clone(), &acp_prefix, session).await?;
            let channels = ChannelRpcClient::new(client, config);
            let inventory = operations_reader::open().await?;
            let handoff_id = handoff.as_str().to_owned();
            let channels = &channels;
            run_attached_post(rpc, reference, handoff, from, &mut turn, |attempt| async move {
                run_post::emit_reservation(reference, &handoff_id, attempt, std::io::stdout().lock())?;
                let registration = run_post::await_registration().await?;
                let id = registration.operation_id.clone();
                let revision = registration.operation_revision;
                let request = run_post::post_request(project, team, channel, registration);
                channels
                    .prepare_registered_post(inventory, &broker_account, &id, revision, request)
                    .await
            })
            .await?;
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
    let interrupted = match &options.operation {
        Operation::AwaitReply { .. } => Err(anyhow!("reply delivery unconfirmed, check activity before retrying")),
        Operation::RunPost { .. } => Err(anyhow!("channel post unconfirmed")),
        _ if assignment.is_some() => Err(unconfirmed()),
        _ => Ok(()),
    };
    let outcome = tokio::select! {
        outcome = execute(&rpc, client.clone(), config, reference, &options.session, options.operation, assignment) => outcome,
        signal = tokio::signal::ctrl_c() => signal.map_err(anyhow::Error::from).and(interrupted),
    };
    let detach = rpc
        .detach(&DetachRequest {
            attachment_ref: reference.clone().into(),
        })
        .await;
    let drained = client.drain().await;
    detach.map_err(|_| anyhow!("cannot detach managed peer"))?;
    drained?;
    outcome
}

#[cfg(test)]
mod tests;
