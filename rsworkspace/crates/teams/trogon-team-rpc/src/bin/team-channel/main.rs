mod constants;
#[path = "../common/operations_reader.rs"]
mod operations_reader;
mod post_digests;
#[path = "../common/report.rs"]
mod report;

use anyhow::{Result, anyhow, ensure};
use clap::{Parser, Subcommand};
use constants::{DIRECTORY_LIMIT, PAGE_SIZE};
use serde_json::{Map, Value};
use std::io::{Read, Write};
use std::num::NonZeroU64;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequesterConfig, PeerTenant,
};
use trogon_team::{CHANNEL_HISTORY_LIMIT, ChannelScope};
use trogon_team_rpc::{ChannelRpcClient, authenticated_worker};
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, ChannelPostCapacity, ChannelSummary, JoinChannelRequest, LeaveChannelRequest,
    ListChannelsRequest, ListChannelsResponse, PostToChannelRequest, PostToChannelResponse, ProjectId,
    ReadChannelRequest, ReadChannelResponse, TeamId,
};

/// Participate in a public Team channel as an enrolled Agent without replacing its connector.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    /// Required for every verb except `post-digests`.
    #[arg(long)]
    caller: Option<String>,
    /// Required for every verb except `post-digests`.
    #[arg(long)]
    connection: Option<String>,
    #[arg(long)]
    project: String,
    #[arg(long)]
    team: String,
    /// Required for every verb except `list`.
    #[arg(long)]
    channel: Option<String>,
    #[command(subcommand)]
    operation: Operation,
}

fn require_channel_unless_list(options: &Options) -> Result<()> {
    match (&options.operation, &options.channel) {
        (Operation::List { after_channel_id, .. }, None) => {
            if let Some(after) = after_channel_id {
                ChannelScope::new(&options.tenant, &options.project, &options.team, after)?;
            }
            Ok(())
        }
        (Operation::List { .. }, Some(_)) => Err(anyhow!("list uses the whole team, omit --channel")),
        (Operation::PostDigests(_), Some(channel)) => {
            ensure!(
                options.caller.is_none() && options.connection.is_none(),
                "post-digests omits --caller and --connection"
            );
            ChannelScope::new(&options.tenant, &options.project, &options.team, channel)?;
            Ok(())
        }
        (_, None) => Err(anyhow!("--channel is required")),
        (Operation::RotatePreflight { successor, .. }, Some(channel)) => {
            ChannelScope::new(&options.tenant, &options.project, &options.team, channel)?;
            ChannelScope::new(&options.tenant, &options.project, &options.team, successor)?;
            ensure!(channel != successor, "successor must differ from --channel");
            Ok(())
        }
        (_, Some(channel)) => {
            ChannelScope::new(&options.tenant, &options.project, &options.team, channel)?;
            Ok(())
        }
    }
}

fn require_broker(options: &Options) -> Result<(String, String)> {
    ensure!(
        !matches!(options.operation, Operation::PostDigests(_)),
        "post-digests never opens a broker connection"
    );
    Ok((
        options.caller.clone().ok_or_else(|| anyhow!("--caller is required"))?,
        options
            .connection
            .clone()
            .ok_or_else(|| anyhow!("--connection is required"))?,
    ))
}

#[derive(Subcommand)]
enum Operation {
    /// Discover channels for this Project and Team without message bodies.
    List {
        #[arg(long, default_value = "128", value_parser = clap::value_parser!(u32).range(1..=128))]
        page_size: u32,
        /// Resume after the last channel returned on the previous page.
        #[arg(long)]
        after_channel_id: Option<String>,
    },
    /// Read membership, current revision and unread posts without acknowledging them.
    Read {
        #[arg(long, default_value = "32", value_parser = clap::value_parser!(u32).range(1..=128))]
        limit: u32,
        /// Exclusive revision for the next unread page. Omitting this starts from the durable cursor.
        #[arg(long)]
        after_revision: Option<u64>,
    },
    Join {
        #[arg(long)]
        revision: NonZeroU64,
    },
    Leave {
        #[arg(long)]
        revision: NonZeroU64,
    },
    /// Advance only this Agent's cursor through a displayed post.
    MarkRead {
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        cursor: NonZeroU64,
    },
    /// Publish UTF-8 text from standard input. Keep every argument and byte identical on retry.
    Post(PostArgs),
    /// Request one-use approval for a previously registered channel post.
    ApprovedPost {
        #[command(flatten)]
        post: PostArgs,
        /// Exact reserved tool operation identity (64 lowercase hex).
        #[arg(long, value_parser = operation_id)]
        operation_id: String,
        #[arg(long)]
        operation_revision: NonZeroU64,
        #[arg(long, value_parser = nonempty_broker_account)]
        broker_account: String,
    },
    /// Print digests for the same post bytes as `approved-post`. Never connects.
    PostDigests(PostArgs),
    /// Read-only same-team rotation checks. Never creates, archives, joins, leaves or posts.
    ///
    /// Check directory metadata only. A Console administrator must still create the
    /// successor and archive the source at the approved revision.
    RotatePreflight {
        /// Explicit successor channel ID on the same Project and Team. Must not already exist.
        #[arg(long)]
        successor: String,
        /// Exact source revision from `read`. Refuse when the live tip differs.
        #[arg(long)]
        revision: NonZeroU64,
    },
}

fn read_text(input: impl Read) -> Result<String> {
    let mut text = String::new();
    input
        .take(2049)
        .read_to_string(&mut text)
        .map_err(|_| anyhow!("cannot read UTF-8 post"))?;
    ensure!(!text.trim().is_empty() && text.len() <= 2048, "invalid post size");
    Ok(text)
}

fn operation_id(value: &str) -> std::result::Result<String, String> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(value.to_owned())
    } else {
        Err(String::from("operation-id must be 64 lowercase hex characters"))
    }
}

fn nonempty_broker_account(value: &str) -> std::result::Result<String, String> {
    if value.trim().is_empty() || value.trim() != value {
        Err(String::from("broker-account must be nonempty"))
    } else {
        Ok(value.to_owned())
    }
}

#[derive(clap::Args)]
struct PostArgs {
    #[arg(long)]
    revision: NonZeroU64,
    #[arg(long)]
    request_id: String,
    #[arg(long)]
    reply_to: Option<String>,
    #[arg(long)]
    mention: Vec<String>,
}

impl PostArgs {
    fn request(self, project: String, team: String, channel_id: Option<String>) -> Result<PostToChannelRequest> {
        trogon_team::IdempotencyKey::new(&self.request_id)?;
        Ok(PostToChannelRequest {
            project_id: ProjectId { value: project }.into(),
            team_id: TeamId { value: Some(team) }.into(),
            channel_id,
            expected_revision: Some(self.revision.get()),
            request_id: Some(self.request_id),
            text: Some(read_text(std::io::stdin().lock())?),
            reply_to: self.reply_to,
            mentions: self.mention,
        })
    }
}

fn post_receipt(response: PostToChannelResponse) -> Result<Value> {
    let revision = response
        .revision
        .filter(|revision| *revision > 0)
        .ok_or_else(|| anyhow!("missing post receipt"))?;
    let message_id = response
        .message_id
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("missing post receipt"))?;
    Ok(Value::Object(Map::from_iter([
        ("revision".into(), revision.into()),
        ("message_id".into(), message_id.into()),
    ])))
}

fn channel_post_capacity(response: &ReadChannelResponse) -> Result<Option<&'static str>> {
    let Some(value) = response.post_capacity.as_ref() else {
        return Ok(None);
    };
    let capacity = value.as_known().ok_or_else(|| anyhow!("invalid channel metadata"))?;
    let label = match capacity {
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE => "available",
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW => "low",
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED => "exhausted",
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_UNSPECIFIED => {
            return Err(anyhow!("invalid channel metadata"));
        }
    };
    ensure!(
        response.joined == Some(true) && response.archived == Some(false),
        "invalid channel metadata"
    );
    Ok(Some(label))
}

fn page(response: ReadChannelResponse) -> Result<Value> {
    let capacity = channel_post_capacity(&response)?;
    let posts = response
        .posts
        .into_iter()
        .map(|post| {
            Value::Object(Map::from_iter([
                ("revision".into(), post.revision.into()),
                ("message_id".into(), post.message_id.into()),
                ("sender".into(), post.sender.into()),
                ("text".into(), post.text.into()),
                ("reply_to".into(), post.reply_to.into()),
                ("mentions".into(), post.mentions.into()),
            ]))
        })
        .collect();
    let mut page = Map::from_iter([
        ("revision".into(), response.revision.into()),
        ("joined".into(), response.joined.into()),
        ("archived".into(), response.archived.into()),
        ("cursor".into(), response.cursor.into()),
        ("posts".into(), Value::Array(posts)),
    ]);
    if let Some(capacity) = capacity {
        page.insert("post_capacity".into(), capacity.into());
    }
    Ok(Value::Object(page))
}

fn validate_channel_page(
    response: ListChannelsResponse,
    size: u32,
    after: Option<&str>,
) -> Result<(Vec<ChannelSummary>, Option<String>)> {
    let limit = usize::try_from(size)?;
    ensure!(response.channels.len() <= limit, "oversized channel page");
    let mut previous = after;
    for channel in &response.channels {
        let id = channel
            .channel_id
            .as_deref()
            .ok_or_else(|| anyhow!("missing channel ID"))?;
        ensure!(
            !id.is_empty() && previous.is_none_or(|cursor| cursor < id),
            "unordered channel page"
        );
        previous = Some(id);
    }
    if let Some(next) = response.next_after_channel_id.as_deref() {
        ensure!(
            response.channels.len() == limit && previous == Some(next),
            "invalid channel continuation"
        );
    }
    Ok((response.channels, response.next_after_channel_id))
}

fn summaries(response: ListChannelsResponse, size: u32, after: Option<&str>) -> Result<Value> {
    let (channels, next) = validate_channel_page(response, size, after)?;
    let channels = channels
        .into_iter()
        .map(|channel| {
            Value::Object(Map::from_iter([
                ("channel_id".into(), channel.channel_id.into()),
                ("revision".into(), channel.revision.into()),
                ("joined".into(), channel.joined.into()),
                ("archived".into(), channel.archived.into()),
            ]))
        })
        .collect();
    let mut page = Map::from_iter([("channels".into(), Value::Array(channels))]);
    if let Some(next) = next {
        page.insert("next_after_channel_id".into(), next.into());
    }
    Ok(Value::Object(page))
}

// Inspect directory metadata only. A name in the directory cannot prove that a
// previous create was ours, even when its revision is still one.
fn rotate_preflight_report(
    source: &ChannelSummary,
    successor_id: &str,
    expected: NonZeroU64,
    successor_present: bool,
    discovered: usize,
) -> Result<Value> {
    let id = source
        .channel_id
        .as_deref()
        .ok_or_else(|| anyhow!("missing source ID"))?;
    ensure!(id != successor_id, "successor must differ from --channel");
    let revision = source.revision.ok_or_else(|| anyhow!("missing source revision"))?;
    let archived = source.archived.ok_or_else(|| anyhow!("missing archive status"))?;
    let limit = CHANNEL_HISTORY_LIMIT.get();
    ensure!((1..=limit).contains(&revision), "invalid source revision");
    let mut blockers = Vec::new();
    if revision != expected.get() {
        blockers.push("stale_revision");
    }
    if archived {
        blockers.push("source_archived");
    }
    if revision == limit {
        blockers.push("history_exhausted");
    }
    if successor_present {
        blockers.push("successor_exists");
    }
    if discovered >= DIRECTORY_LIMIT {
        blockers.push("directory_full");
    }
    Ok(Value::Object(Map::from_iter([
        ("source".into(), id.into()),
        ("successor".into(), successor_id.into()),
        ("revision".into(), revision.into()),
        ("expected_revision".into(), expected.get().into()),
        ("history_slots_remaining".into(), (limit - revision).into()),
        ("ready".into(), blockers.is_empty().into()),
        ("blockers".into(), blockers.into()),
    ])))
}

async fn rotation_preflight(
    rpc: &ChannelRpcClient,
    mut request: ListChannelsRequest,
    source_id: &str,
    successor: &str,
    expected: NonZeroU64,
) -> Result<Value> {
    let mut source = None;
    let mut successor_present = false;
    let mut discovered = 0;
    loop {
        let response = rpc.list_channels(&request).await?;
        let (channels, next) = validate_channel_page(response, PAGE_SIZE, request.after_channel_id.as_deref())?;
        discovered += channels.len();
        for channel in channels {
            if channel.channel_id.as_deref() == Some(source_id) {
                source = Some(channel);
            } else if channel.channel_id.as_deref() == Some(successor) {
                successor_present = true;
            }
        }
        if next.is_none() {
            let source = source.ok_or_else(|| anyhow!("source channel absent from directory"))?;
            return rotate_preflight_report(&source, successor, expected, successor_present, discovered);
        }
        ensure!(discovered < DIRECTORY_LIMIT, "incomplete channel discovery");
        request.after_channel_id = next;
    }
}

async fn execute(rpc: &ChannelRpcClient, options: Options) -> Result<Value> {
    let project_id = ProjectId {
        value: options.project.clone(),
    }
    .into();
    let team_id = TeamId {
        value: Some(options.team.clone()),
    }
    .into();
    let channel_id = options.channel;
    let revision = match options.operation {
        Operation::List {
            page_size,
            after_channel_id,
        } => {
            let response = rpc
                .list_channels(&ListChannelsRequest {
                    project_id,
                    team_id,
                    page_size: Some(page_size),
                    after_channel_id: after_channel_id.clone(),
                })
                .await?;
            return summaries(response, page_size, after_channel_id.as_deref());
        }
        Operation::Read { limit, after_revision } => {
            let response = rpc
                .read_channel(&ReadChannelRequest {
                    project_id,
                    team_id,
                    channel_id,
                    limit: Some(limit),
                    after_revision,
                })
                .await?;
            return page(response);
        }
        Operation::Join { revision } => {
            rpc.join_channel(&JoinChannelRequest {
                project_id,
                team_id,
                channel_id,
                expected_revision: Some(revision.get()),
            })
            .await?
            .revision
        }
        Operation::Leave { revision } => {
            rpc.leave_channel(&LeaveChannelRequest {
                project_id,
                team_id,
                channel_id,
                expected_revision: Some(revision.get()),
            })
            .await?
            .revision
        }
        Operation::MarkRead { revision, cursor } => {
            rpc.advance_reader_cursor(&AdvanceReaderCursorRequest {
                project_id,
                team_id,
                channel_id,
                expected_revision: Some(revision.get()),
                cursor: Some(cursor.get()),
            })
            .await?
            .revision
        }
        Operation::Post(post) => {
            let request = post.request(options.project, options.team, channel_id)?;
            let response = rpc.post_to_channel(&request).await?;
            return Ok(Value::Object(Map::from_iter([
                ("revision".into(), response.revision.into()),
                ("message_id".into(), response.message_id.into()),
            ])));
        }
        Operation::ApprovedPost {
            post,
            operation_id,
            operation_revision,
            broker_account,
        } => {
            let request = post.request(options.project, options.team, channel_id)?;
            let response = rpc
                .post_after_approval(
                    operations_reader::open().await?,
                    &broker_account,
                    &operation_id,
                    operation_revision,
                    request,
                )
                .await?;
            return post_receipt(response);
        }
        Operation::PostDigests(_) => {
            return Err(anyhow!("post-digests never opens a broker connection"));
        }
        Operation::RotatePreflight { successor, revision } => {
            let source_id = channel_id.as_deref().ok_or_else(|| anyhow!("--channel is required"))?;
            return rotation_preflight(
                rpc,
                ListChannelsRequest {
                    project_id,
                    team_id,
                    page_size: Some(PAGE_SIZE),
                    after_channel_id: None,
                },
                source_id,
                &successor,
                revision,
            )
            .await;
        }
    };
    Ok(Value::Object(Map::from_iter([("revision".into(), revision.into())])))
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    require_channel_unless_list(&options)?;
    if let Operation::PostDigests(post) = options.operation {
        let request = post.request(options.project, options.team, options.channel)?;
        writeln!(std::io::stdout().lock(), "{}", post_digests::report(&request))?;
        return Ok(());
    }
    let (caller, connection) = require_broker(&options)?;
    let config = PeerRequesterConfig::new(
        PeerAccount::TenantAccount {
            tenant: PeerTenant::new(options.tenant.clone())?,
        },
        PeerCaller::new(caller)?,
        PeerConnectionId::new(connection)?,
        PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
    );
    let client = authenticated_worker(&config).await?;
    let rpc = ChannelRpcClient::new(client.clone(), config);
    let result = execute(&rpc, options).await;
    report::report(
        result,
        client.drain().await.map_err(Into::into),
        std::io::stdout().lock(),
    )
}

#[cfg(test)]
mod tests;
