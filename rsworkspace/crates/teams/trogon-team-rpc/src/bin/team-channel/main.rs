#[path = "../common/report.rs"]
mod report;

use anyhow::{Result, anyhow, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Map, Value};
use std::io::Read;
use std::num::NonZeroU64;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequesterConfig, PeerTenant,
};
use trogon_team::ChannelScope;
use trogon_team_rpc::{ChannelRpcClient, authenticated_worker};
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, ChannelPostCapacity, JoinChannelRequest, LeaveChannelRequest, ListChannelsRequest,
    ListChannelsResponse, PostToChannelRequest, ProjectId, ReadChannelRequest, ReadChannelResponse, TeamId,
};

/// Participate in a public Team channel as an enrolled Agent without replacing its connector.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    #[arg(long)]
    caller: String,
    #[arg(long)]
    connection: String,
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
        (_, None) => Err(anyhow!("--channel is required")),
        (_, Some(channel)) => {
            ChannelScope::new(&options.tenant, &options.project, &options.team, channel)?;
            Ok(())
        }
    }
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
    Post {
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        reply_to: Option<String>,
        #[arg(long)]
        mention: Vec<String>,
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

fn summaries(response: ListChannelsResponse, size: u32, after: Option<&str>) -> Result<Value> {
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
    let channels = response
        .channels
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
    if let Some(next) = response.next_after_channel_id {
        page.insert("next_after_channel_id".into(), next.into());
    }
    Ok(Value::Object(page))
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
        Operation::Post {
            revision,
            request_id,
            reply_to,
            mention,
        } => {
            let text = read_text(std::io::stdin().lock())?;
            let response = rpc
                .post_to_channel(&PostToChannelRequest {
                    project_id,
                    team_id,
                    channel_id,
                    expected_revision: Some(revision.get()),
                    request_id: Some(request_id),
                    text: Some(text),
                    reply_to,
                    mentions: mention,
                })
                .await?;
            return Ok(Value::Object(Map::from_iter([
                ("revision".into(), response.revision.into()),
                ("message_id".into(), response.message_id.into()),
            ])));
        }
    };
    Ok(Value::Object(Map::from_iter([("revision".into(), revision.into())])))
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    require_channel_unless_list(&options)?;
    let config = PeerRequesterConfig::new(
        PeerAccount::TenantAccount {
            tenant: PeerTenant::new(options.tenant.clone())?,
        },
        PeerCaller::new(options.caller.clone())?,
        PeerConnectionId::new(options.connection.clone())?,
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
