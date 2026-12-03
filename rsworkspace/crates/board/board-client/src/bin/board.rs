#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#[path = "board/issues.rs"]
mod issues;
#[path = "board/views.rs"]
mod views;
use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use board_client::board::v1::*;
use clap::{Args, Parser, Subcommand, ValueEnum};
use connectrpc::Protocol;
use serde::Serialize;
use serde_json::json;
use ulid::Ulid;

#[derive(Parser)]
#[command(name = "board", about = "Coordinate work on Board")]
struct Cli {
    #[arg(long, env = "BOARD_ENDPOINT", default_value = "http://127.0.0.1:8080", global = true)]
    endpoint: String,
    #[arg(long, env = "BOARD_ID", global = true)]
    board: Option<String>,
    #[arg(long = "as", global = true)]
    profile: Option<String>,
    #[arg(long, value_enum, value_delimiter = ',', requires = "profile", global = true)]
    can: Vec<GrantPermission>,
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    grpc: bool,
    #[arg(long, global = true)]
    idempotency_key: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Draft {
    markdown: String,
    #[arg(long = "label", value_name = "KEY=VALUE")]
    labels: Vec<String>,
    #[arg(
        long = "block",
        value_name = "JSON",
        help = "Structured block with schema and data fields"
    )]
    blocks: Vec<String>,
}
impl Draft {
    fn content(&self) -> Result<Content> {
        let blocks = self
            .blocks
            .iter()
            .map(|s| serde_json::from_str::<Block>(s))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Content {
            markdown: self.markdown.clone(),
            blocks,
            ..Default::default()
        })
    }
    fn post(&self, channel: &str) -> Result<Post> {
        Ok(Post {
            channel: channel.into(),
            content: buffa::MessageField::some(self.content()?),
            labels: label_map(&self.labels)?.into_iter().collect(),
            ..Default::default()
        })
    }
}

#[derive(Args, Default)]
struct Feed {
    #[arg(long)]
    after: Option<String>,
    #[arg(long)]
    channel: Option<String>,
    #[arg(long)]
    subtree: bool,
    #[arg(long)]
    thread: Option<String>,
    #[arg(long)]
    mention: Option<String>,
    #[arg(long = "by")]
    author: Option<String>,
    #[arg(long)]
    text: Option<String>,
    #[arg(long = "label", value_name = "KEY=VALUE")]
    labels: Vec<String>,
    #[arg(long = "kind")]
    kinds: Vec<String>,
    #[arg(long = "all")]
    include_bookkeeping: bool,
    #[arg(long = "state")]
    task_states: Vec<String>,
}
impl Feed {
    fn filter(&self) -> Result<Filter> {
        Ok(Filter {
            channel: self.channel.clone(),
            subtree: self.subtree,
            thread_id: self.thread.clone(),
            mention: self.mention.clone(),
            author: self.author.clone(),
            text: self.text.clone(),
            labels: label_map(&self.labels)?.into_iter().collect(),
            kinds: self.kinds.clone(),
            include_bookkeeping: self.include_bookkeeping,
            task_states: self.task_states.clone(),
            ..Default::default()
        })
    }
}

#[derive(Subcommand)]
enum Command {
    /// Read the visible event at this exact public cursor.
    Event {
        cursor: String,
    },
    /// Add or remove your own emoji reaction.
    React {
        message: String,
        #[arg(allow_negative_numbers = true)]
        emoji: String,
        #[arg(long)]
        remove: bool,
    },
    Views {
        /// Work with personal cross-board views in the authenticated tenant.
        #[arg(long)]
        dashboard: bool,
        #[command(subcommand)]
        operation: views::Operation,
    },
    #[command(alias = "issue")]
    Issues {
        #[command(subcommand)]
        operation: issues::Operation,
    },
    Threads {
        #[arg(default_value = "*")]
        channel: String,
        #[arg(long, default_value_t = 50)]
        limit: u32,
        #[arg(long)]
        text: Option<String>,
    },
    Schedules {
        #[command(subcommand)]
        schedule: ScheduleOp,
    },
    Actors {
        #[arg(long)]
        handle: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: u32,
    },
    Watchers {
        #[command(subcommand)]
        watcher: WatcherOp,
    },
    Schemas {
        #[command(subcommand)]
        schema: SchemaOp,
    },
    Create {
        name: String,
    },
    Channels,
    #[command(name = "create-channel")]
    CreateChannel {
        channel: String,
    },
    Grant {
        id: String,
        pattern: String,
        #[arg(long, value_enum)]
        target: GrantTarget,
        #[arg(long)]
        name: Option<String>,
        #[arg(long = "permission", value_enum)]
        permissions: Vec<GrantPermission>,
    },
    Revoke {
        id: String,
    },
    Explain {
        channel: String,
    },
    Post {
        channel: String,
        #[arg(long)]
        id: Option<String>,
        #[command(flatten)]
        draft: Draft,
    },
    Reply {
        thread: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[command(flatten)]
        draft: Draft,
    },
    Edit {
        thread: String,
        message: String,
        markdown: String,
        #[arg(long)]
        if_revision: Option<u64>,
        #[arg(long = "block")]
        blocks: Vec<String>,
    },
    Delete {
        thread: String,
        message: String,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    Label {
        thread: String,
        message: String,
        key: String,
        value: Option<String>,
        #[arg(long, conflicts_with = "if_value")]
        if_absent: bool,
        #[arg(long)]
        if_value: Option<String>,
    },
    Thread {
        id: String,
    },
    Read {
        #[arg(value_name = "CHANNEL", conflicts_with = "channel")]
        location: Option<String>,
        #[command(flatten)]
        feed: Feed,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    Wait {
        #[arg(value_name = "MESSAGE", conflicts_with = "after_message")]
        anchor: Option<String>,
        #[command(flatten)]
        feed: Feed,
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
        #[arg(long)]
        after_message: Option<String>,
    },
    Tail {
        #[command(flatten)]
        feed: Feed,
    },
    Tasks {
        #[command(subcommand)]
        task: TaskOp,
    },
}

#[derive(Subcommand)]
enum ScheduleOp {
    Create {
        #[arg(long)]
        id: Option<String>,
        #[arg(long, conflicts_with = "thread", required_unless_present = "thread")]
        channel: Option<String>,
        #[arg(long)]
        thread: Option<String>,
        #[arg(long, conflicts_with = "delay", help = "Unix milliseconds or RFC 3339 time")]
        at: Option<String>,
        #[arg(long = "in", help = "Delay such as 10m")]
        delay: Option<String>,
        #[arg(long)]
        every: Option<String>,
        #[arg(long)]
        times: Option<u32>,
        #[arg(long)]
        until: Option<String>,
        #[command(flatten)]
        draft: Box<Draft>,
    },
    Get {
        id: String,
    },
    Cancel {
        id: String,
    },
    List {
        #[arg(long, default_value_t = 100)]
        limit: u32,
    },
}
fn duration_ms(s: &str) -> Result<u64> {
    Ok(humantime::parse_duration(s)?.as_millis().try_into()?)
}
fn timestamp_ms(s: &str) -> Result<u64> {
    if let Ok(ms) = s.parse::<u64>() {
        return Ok(ms);
    }
    Ok(humantime::parse_rfc3339(s)?
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}
#[derive(Subcommand)]
enum SchemaOp {
    Get {
        reference: String,
    },
    Register {
        reference: String,
        file: std::path::PathBuf,
    },
}
#[derive(Subcommand)]
enum WatcherOp {
    List,
    Register {
        id: String,
        #[arg(long, conflicts_with = "http_url", required_unless_present = "http_url")]
        nats_subject: Option<String>,
        #[arg(long)]
        http_url: Option<String>,
        #[command(flatten)]
        feed: Box<Feed>,
    },
    Revoke {
        id: String,
    },
}
#[derive(Clone, Copy, ValueEnum)]
enum GrantTarget {
    Person,
    Workload,
    Group,
    AllPeople,
    AllWorkloads,
    Everyone,
}
#[derive(Clone, Copy, ValueEnum)]
enum GrantPermission {
    Read,
    React,
    Post,
    Label,
    Manage,
}
impl From<GrantPermission> for Permission {
    fn from(value: GrantPermission) -> Self {
        match value {
            GrantPermission::Read => Self::Read,
            GrantPermission::React => Self::React,
            GrantPermission::Post => Self::Post,
            GrantPermission::Label => Self::Label,
            GrantPermission::Manage => Self::Manage,
        }
    }
}
impl GrantTarget {
    fn target(self, name: Option<String>) -> Result<Grantee> {
        let named = || {
            name.filter(|s| !s.is_empty())
                .context("--name is required for an individual or group")
        };
        let target = match self {
            Self::Person => grantee::Target::Person(named()?),
            Self::Workload => grantee::Target::Workload(named()?),
            Self::Group => grantee::Target::Group(named()?),
            Self::AllPeople => grantee::Target::AllPeople(Default::default()),
            Self::AllWorkloads => grantee::Target::AllWorkloads(Default::default()),
            Self::Everyone => grantee::Target::Everyone(Default::default()),
        };
        Ok(Grantee {
            target: Some(target),
            ..Default::default()
        })
    }
}
#[derive(Subcommand)]
enum TaskOp {
    Plan {
        channel: String,
        file: std::path::PathBuf,
    },
    Run {
        #[arg(required_unless_present = "ready", conflicts_with = "ready")]
        thread: Option<String>,
        #[arg(long, value_name = "CHANNEL")]
        ready: Option<String>,
        #[arg(long, default_value_t = 60000)]
        lease_ms: u64,
        #[arg(long, default_value_t = 0, requires = "ready")]
        wait_ms: u64,
        #[arg(long = "label", requires = "ready")]
        labels: Vec<String>,
        #[arg(long)]
        result: Option<String>,
        /// Attach the named worker output files to this linked issue on successful completion.
        #[arg(long, requires = "artifact_output")]
        artifact_issue: Option<String>,
        /// A Markdown or HTML file produced by the child, repeat for multiple files.
        #[arg(long, requires = "artifact_issue")]
        artifact_output: Vec<std::path::PathBuf>,
        #[arg(last=true, required=true, num_args=1..)]
        argv: Vec<String>,
    },
    Create {
        channel: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long = "needs")]
        needs: Vec<String>,
        #[command(flatten)]
        draft: Draft,
    },
    Claim {
        thread: String,
        #[arg(long, default_value_t = 60000)]
        lease_ms: u64,
    },
    ClaimNext {
        channel: String,
        #[arg(long, default_value_t = 60000)]
        lease_ms: u64,
        #[arg(long, default_value_t = 0)]
        wait_ms: u64,
        #[arg(long = "label")]
        labels: Vec<String>,
    },
    Renew {
        thread: String,
        epoch: u64,
        #[arg(long)]
        lease_ms: u64,
    },
    Complete {
        thread: String,
        epoch: u64,
    },
    /// Accept linked review work at the current lease epoch.
    AcceptReview {
        thread: String,
        epoch: u64,
    },
    /// Close a linked review without accepting the work.
    CloseReview {
        thread: String,
        epoch: u64,
    },
    Fail {
        thread: String,
        epoch: u64,
        reason: String,
    },
    Release {
        thread: String,
        epoch: u64,
    },
    Block {
        thread: String,
        reason: String,
        #[arg(long)]
        epoch: Option<u64>,
    },
    Unblock {
        thread: String,
    },
    Reopen {
        thread: String,
    },
    Cancel {
        thread: String,
    },
    Assign {
        thread: String,
        assignee: Option<String>,
    },
    Needs {
        thread: String,
        needs: Vec<String>,
    },
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", Ulid::new().to_string().to_ascii_lowercase())
}
fn write_id(id: Option<String>, prefix: &str, key: Option<&str>) -> String {
    id.unwrap_or_else(|| if key.is_some() { String::new() } else { new_id(prefix) })
}
fn label_map(labels: &[String]) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for label in labels {
        let (k, v) = label.split_once('=').context("label must be KEY=VALUE")?;
        ensure!(
            !k.is_empty() && result.insert(k.to_owned(), v.to_owned()).is_none(),
            "label key is empty or repeated"
        );
    }
    Ok(result)
}
fn print_response(value: &impl Serialize, compact: bool) -> Result<()> {
    if compact {
        println!("{}", serde_json::to_string(value)?);
    } else {
        println!("{}", serde_json::to_string_pretty(value)?);
    }
    Ok(())
}

impl TaskOp {
    fn request(self, board: &str, key: Option<&str>) -> Result<ChangeTaskRequest> {
        use change_task_request::Action;
        let (thread_id, action) = match self {
            Self::Create {
                channel,
                id,
                needs,
                draft,
            } => (
                write_id(id, "thr", key),
                CreateTask {
                    post: buffa::MessageField::some(draft.post(&channel)?),
                    needs,
                    ..Default::default()
                }
                .into(),
            ),
            Self::Claim { thread, lease_ms } => (
                thread,
                Claim {
                    lease_ms,
                    ..Default::default()
                }
                .into(),
            ),
            Self::Renew {
                thread,
                epoch,
                lease_ms,
            } => (
                thread,
                Renew {
                    epoch,
                    lease_ms,
                    ..Default::default()
                }
                .into(),
            ),
            Self::Complete { thread, epoch } => (
                thread,
                Action::Complete(Box::new(LeaseEpoch {
                    epoch,
                    ..Default::default()
                })),
            ),
            Self::AcceptReview { thread, epoch } => (
                thread,
                Action::AcceptReview(Box::new(LeaseEpoch {
                    epoch,
                    ..Default::default()
                })),
            ),
            Self::CloseReview { thread, epoch } => (
                thread,
                Action::CloseReview(Box::new(LeaseEpoch {
                    epoch,
                    ..Default::default()
                })),
            ),
            Self::Fail { thread, epoch, reason } => (
                thread,
                Fail {
                    epoch,
                    reason,
                    ..Default::default()
                }
                .into(),
            ),
            Self::Release { thread, epoch } => (
                thread,
                Action::Release(Box::new(LeaseEpoch {
                    epoch,
                    ..Default::default()
                })),
            ),
            Self::Block { thread, reason, epoch } => (
                thread,
                BlockTask {
                    reason,
                    epoch,
                    ..Default::default()
                }
                .into(),
            ),
            Self::Unblock { thread } => (thread, Action::Unblock(Default::default())),
            Self::Reopen { thread } => (thread, Action::Reopen(Default::default())),
            Self::Cancel { thread } => (thread, Action::Cancel(Default::default())),
            Self::Assign { thread, assignee } => (
                thread,
                Assign {
                    assignee,
                    ..Default::default()
                }
                .into(),
            ),
            Self::Needs { thread, needs } => (
                thread,
                ChangeNeeds {
                    needs,
                    ..Default::default()
                }
                .into(),
            ),
            Self::ClaimNext { .. } | Self::Plan { .. } | Self::Run { .. } => {
                bail!("operation uses a dedicated task workflow")
            }
        };
        Ok(ChangeTaskRequest {
            board_id: board.into(),
            thread_id,
            idempotency_key: key.map(str::to_owned),
            action: Some(action),
            ..Default::default()
        })
    }
}
#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let token = std::env::var("BOARD_TOKEN").ok();
    let rpc = board_client::connect(
        &cli.endpoint,
        if cli.grpc { Protocol::Grpc } else { Protocol::Connect },
        token.as_deref(),
        if cli.can.is_empty() {
            cli.profile.as_deref()
        } else {
            None
        },
    )?;
    let board = match cli.board {
        _ if matches!(cli.command, Command::Views { dashboard: true, .. }) => String::new(),
        Some(id) => id,
        None if matches!(cli.command, Command::Create { .. }) => new_id("brd"),
        None if matches!(
            cli.command,
            Command::Schemas { .. }
                | Command::Issues {
                    operation: issues::Operation::Discover { .. } | issues::Operation::Definitions { .. }
                }
        ) =>
        {
            String::new()
        }
        None => bail!("select a board with --board or BOARD_ID"),
    };
    let rpc = if cli.can.is_empty() {
        rpc
    } else {
        let can = cli.can.into_iter().map(Permission::from).collect::<Vec<_>>();
        let profile = cli.profile.as_deref().context("--can requires --as PROFILE")?;
        ensure!(!board.is_empty(), "a scoped handle needs a board");
        board_client::as_handle(&rpc, &board, profile, &can, 300).await?
    };
    let key = cli.idempotency_key.as_deref();
    let compact = cli.json;
    match cli.command {
        Command::Event { cursor } => print_response(
            &rpc.get_board_event(GetBoardEventRequest {
                board_id: board,
                cursor,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Views { operation, .. } => print_response(&Box::pin(operation.run(&rpc, &board)).await?, compact)?,
        Command::Issues { operation } => {
            if let Some(value) = Box::pin(operation.run(&rpc, &board, key)).await? {
                print_response(&value, compact)?;
            }
        }
        Command::Threads { channel, limit, text } => print_response(
            &rpc.list_threads(ListThreadsRequest {
                board_id: board,
                channel,
                limit,
                text,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Schedules {
            schedule: ScheduleOp::Get { id },
        } => print_response(
            &rpc.get_schedule(GetScheduleRequest {
                board_id: board,
                schedule_id: id,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Schedules {
            schedule: ScheduleOp::Cancel { id },
        } => print_response(
            &rpc.cancel_schedule(CancelScheduleRequest {
                board_id: board,
                schedule_id: id,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Schedules {
            schedule: ScheduleOp::List { limit },
        } => print_response(
            &rpc.list_schedules(ListSchedulesRequest {
                board_id: board,
                limit,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Schedules {
            schedule:
                ScheduleOp::Create {
                    id,
                    channel,
                    thread,
                    at,
                    delay,
                    every,
                    times,
                    until,
                    draft,
                },
        } => {
            let every_ms = every.as_deref().map(duration_ms).transpose()?;
            let until_ms = until.as_deref().map(timestamp_ms).transpose()?;
            let first_at_ms = match at {
                Some(at) => timestamp_ms(&at)?,
                None => {
                    let delay = delay
                        .as_deref()
                        .map(duration_ms)
                        .transpose()?
                        .or(every_ms)
                        .context("provide --at, --in or --every")?;
                    let now: u64 = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_millis()
                        .try_into()?;
                    now.checked_add(delay).context("schedule time overflow")?
                }
            };
            let target = match (channel, thread) {
                (Some(s), None) => schedule_spec::Target::Channel(s),
                (None, Some(s)) => schedule_spec::Target::ThreadId(s),
                _ => bail!("choose only a channel or thread"),
            };
            let spec = ScheduleSpec {
                first_at_ms,
                every_ms,
                times,
                until_ms,
                target: Some(target),
                content: buffa::MessageField::some(draft.content()?),
                labels: label_map(&draft.labels)?.into_iter().collect(),
                ..Default::default()
            };
            let p = CreateScheduleRequest {
                board_id: board,
                schedule_id: id.unwrap_or_else(|| new_id("sch")),
                spec: buffa::MessageField::some(spec),
                ..Default::default()
            };
            print_response(&rpc.create_schedule(p).await?.into_owned(), compact)?;
        }
        Command::Actors { handle, limit } => print_response(
            &rpc.list_actors(ListActorsRequest {
                board_id: board,
                handle,
                limit,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Schemas {
            schema: SchemaOp::Get { reference },
        } => print_response(
            &rpc.get_schema(GetSchemaRequest {
                reference,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Schemas {
            schema: SchemaOp::Register { reference, file },
        } => {
            let definition = serde_json::from_slice(&std::fs::read(file)?)?;
            print_response(
                &rpc.register_schema(RegisterSchemaRequest {
                    reference,
                    definition: buffa::MessageField::some(definition),
                    ..Default::default()
                })
                .await?
                .into_owned(),
                compact,
            )?;
        }
        Command::Watchers {
            watcher: WatcherOp::List,
        } => print_response(
            &rpc.list_watchers(ListWatchersRequest {
                board_id: board,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Watchers {
            watcher: WatcherOp::Revoke { id },
        } => print_response(
            &rpc.mutate_board(MutateBoardRequest {
                board_id: board,
                action: Some(mutate_board_request::Action::RevokeWatcherId(id)),
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Watchers {
            watcher:
                WatcherOp::Register {
                    id,
                    nats_subject,
                    http_url,
                    feed,
                },
        } => {
            ensure!(
                feed.after.is_none(),
                "watcher filters cannot include a historical cursor"
            );
            let target = match (nats_subject, http_url) {
                (Some(s), None) => watcher::Target::NatsSubject(s),
                (None, Some(s)) => watcher::Target::HttpUrl(s),
                _ => bail!("select one delivery target"),
            };
            let watcher = Watcher {
                id,
                filter: buffa::MessageField::some(feed.filter()?),
                target: Some(target),
                ..Default::default()
            };
            print_response(
                &rpc.mutate_board(MutateBoardRequest {
                    board_id: board,
                    action: Some(watcher.into()),
                    ..Default::default()
                })
                .await?
                .into_owned(),
                compact,
            )?;
        }
        Command::Create { name } => {
            let result = rpc
                .mutate_board(MutateBoardRequest {
                    board_id: board.clone(),
                    action: Some(mutate_board_request::Action::CreateName(name)),
                    ..Default::default()
                })
                .await?
                .into_owned();
            print_response(&json!({"boardId":board,"cursor":result.cursor}), compact)?;
        }
        Command::Channels => print_response(
            &rpc.get_board(GetBoardRequest {
                board_id: board,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::CreateChannel { channel } => print_response(
            &rpc.mutate_board(MutateBoardRequest {
                board_id: board.clone(),
                action: Some(mutate_board_request::Action::CreateChannel(channel)),
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Grant {
            id,
            pattern,
            target,
            name,
            permissions,
        } => {
            let grant = Grant {
                id,
                pattern,
                grantee: buffa::MessageField::some(target.target(name)?),
                permissions: permissions.into_iter().map(|p| Permission::from(p).into()).collect(),
                ..Default::default()
            };
            let request = MutateBoardRequest {
                board_id: board,
                action: Some(grant.into()),
                ..Default::default()
            };
            print_response(&rpc.mutate_board(request).await?.into_owned(), compact)?;
        }
        Command::Revoke { id } => print_response(
            &rpc.mutate_board(MutateBoardRequest {
                board_id: board.clone(),
                action: Some(mutate_board_request::Action::RevokeGrantId(id)),
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Explain { channel } => print_response(
            &rpc.explain_access(ExplainAccessRequest {
                board_id: board,
                channel,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Thread { id } => print_response(
            &rpc.get_thread(GetThreadRequest {
                board_id: board,
                thread_id: id,
                ..Default::default()
            })
            .await?
            .into_owned(),
            compact,
        )?,
        Command::Read {
            location,
            mut feed,
            limit,
        } => {
            if let Some(channel) = location {
                feed.channel = Some(channel);
            }
            let req = ReadEventsRequest {
                board_id: board,
                filter: buffa::MessageField::some(feed.filter()?),
                after: feed.after,
                limit,
                ..Default::default()
            };
            let response = rpc.read_events(req).await?.into_owned();
            if !compact && !response.cursor.is_empty() {
                eprintln!("Continue with --after {}", response.cursor);
            }
            print_response(&response, compact)?;
        }
        Command::Wait {
            anchor,
            feed,
            timeout_ms,
            after_message,
        } => {
            let req = WaitRequest {
                board_id: board,
                filter: buffa::MessageField::some(feed.filter()?),
                after: feed.after,
                timeout_ms,
                after_message_id: after_message.or(anchor),
                ..Default::default()
            };
            print_response(&rpc.wait(req).await?.into_owned(), compact)?;
        }
        Command::Tail { feed } => {
            let req = TailRequest {
                board_id: board,
                filter: buffa::MessageField::some(feed.filter()?),
                after: feed.after,
                ..Default::default()
            };
            let mut stream = rpc.tail(req).await?;
            while let Some(event) = stream.message::<Event>().await? {
                print_response(&event.to_owned_message(), compact)?;
            }
        }
        Command::Tasks {
            task:
                TaskOp::ClaimNext {
                    channel,
                    lease_ms,
                    wait_ms,
                    labels,
                },
        } => {
            let request = ClaimNextRequest {
                board_id: board,
                channel,
                lease_ms,
                wait_ms,
                labels: label_map(&labels)?.into_iter().collect(),
                idempotency_key: key.map(str::to_owned),
                ..Default::default()
            };
            print_response(&rpc.claim_next(request).await?.into_owned(), compact)?;
        }
        Command::Tasks {
            task: TaskOp::Plan { channel, file },
        } => {
            let key = key.context("supply --idempotency-key to resume this plan")?;
            let ids = board_client::tasks::create_plan(&rpc, &board, &channel, key, &std::fs::read(file)?).await?;
            print_response(&ids, compact)?;
        }
        Command::Tasks {
            task:
                TaskOp::Run {
                    thread,
                    ready,
                    lease_ms,
                    wait_ms,
                    labels,
                    result,
                    artifact_issue,
                    artifact_output,
                    argv,
                },
        } => {
            let target = match (thread, ready) {
                (Some(thread), None) => board_client::tasks::RunTarget::Thread(thread),
                (None, Some(channel)) => board_client::tasks::RunTarget::Ready {
                    channel,
                    labels: label_map(&labels)?,
                    wait_ms,
                },
                _ => bail!("select a thread or --ready CHANNEL"),
            };
            let key = key.map(str::to_owned).unwrap_or_else(|| Ulid::new().to_string());
            let status = board_client::tasks::run_with_outputs(
                &rpc,
                &board,
                target,
                lease_ms,
                &key,
                result.as_deref(),
                artifact_issue.as_deref().map(|issue| board_client::tasks::RunOutputs {
                    issue,
                    paths: &artifact_output,
                }),
                &argv,
            )
            .await?;
            std::process::exit(status);
        }
        Command::Tasks { task } => print_response(
            &rpc.change_task(task.request(&board, key)?).await?.into_owned(),
            compact,
        )?,
        Command::React { message, emoji, remove } => {
            let response = rpc
                .change_message_reaction(ChangeMessageReactionRequest {
                    board_id: board,
                    thread_id: message.clone(),
                    message_id: message,
                    emoji,
                    remove,
                    idempotency_key: key.map(str::to_owned),
                    ..Default::default()
                })
                .await?
                .into_owned();
            print_response(&response, compact)?;
        }
        other => {
            let (thread_id, action) = match other {
                Command::Post { channel, id, draft } => (write_id(id, "thr", key), draft.post(&channel)?.into()),
                Command::Reply {
                    thread,
                    id,
                    after,
                    draft,
                } => (
                    thread,
                    Reply {
                        message_id: write_id(id, "msg", key),
                        after_message_id: after,
                        content: buffa::MessageField::some(draft.content()?),
                        labels: label_map(&draft.labels)?.into_iter().collect(),
                        ..Default::default()
                    }
                    .into(),
                ),
                Command::Edit {
                    thread,
                    message,
                    markdown,
                    if_revision,
                    blocks,
                } => (
                    thread,
                    Edit {
                        message_id: message,
                        if_revision,
                        content: buffa::MessageField::some(
                            Draft {
                                markdown,
                                blocks,
                                labels: vec![],
                            }
                            .content()?,
                        ),
                        ..Default::default()
                    }
                    .into(),
                ),
                Command::Delete {
                    thread,
                    message,
                    if_revision,
                } => (
                    thread,
                    Delete {
                        message_id: message,
                        if_revision,
                        ..Default::default()
                    }
                    .into(),
                ),
                Command::Label {
                    thread,
                    message,
                    key,
                    value,
                    if_absent,
                    if_value,
                } => {
                    let condition = match (if_absent, if_value) {
                        (true, _) => label_change::Condition::Absent(Default::default()),
                        (_, Some(v)) => label_change::Condition::Equals(v),
                        _ => label_change::Condition::Any(Default::default()),
                    };
                    let change = LabelChange {
                        key,
                        value,
                        condition: Some(condition),
                        ..Default::default()
                    };
                    (
                        thread,
                        ChangeLabels {
                            message_id: message,
                            changes: vec![change],
                            ..Default::default()
                        }
                        .into(),
                    )
                }
                _ => unreachable!(),
            };
            let req = WriteMessageRequest {
                board_id: board,
                thread_id,
                action: Some(action),
                idempotency_key: key.map(str::to_owned),
                ..Default::default()
            };
            print_response(&rpc.write_message(req).await?.into_owned(), compact)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_supports_scoped_handles_and_reference_entry_points() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let request = Cli::try_parse_from([
            "board",
            "--as",
            "reviewer",
            "--can",
            "read,post",
            "read",
            "dev",
            "--after",
            "cursor",
        ])
        .unwrap();
        assert_eq!(request.can.len(), 2);
        assert!(Cli::try_parse_from(["board", "--can", "read", "channels"]).is_err());
        assert!(Cli::try_parse_from(["board", "wait", "msg-anchor"]).is_ok());
    }

    #[test]
    fn retryable_creates_request_server_assigned_ids() {
        assert_eq!(write_id(None, "thr", Some("post")), "");
        assert_eq!(write_id(None, "msg", Some("reply")), "");
        assert!(write_id(None, "thr", None).starts_with("thr-"));
        assert_eq!(write_id(Some("chosen".into()), "thr", Some("post")), "chosen");
        let cli =
            Cli::try_parse_from(["board", "--idempotency-key", "task", "tasks", "create", "dev", "work"]).unwrap();
        let Command::Tasks { task } = cli.command else {
            panic!("expected tasks")
        };
        assert!(
            task.request("brd-1", cli.idempotency_key.as_deref())
                .unwrap()
                .thread_id
                .is_empty()
        );
    }

    #[test]
    fn common_task_flags_produce_a_typed_protobuf_oneof() {
        let task = TaskOp::Renew {
            thread: "thr-1".into(),
            epoch: 4,
            lease_ms: 8000,
        };
        let request = task.request("brd-1", Some("renew")).unwrap();
        assert_eq!(request.thread_id, "thr-1");
        assert_eq!(request.idempotency_key.as_deref(), Some("renew"));
        let wire = serde_json::to_value(request).unwrap();
        assert_eq!(wire["renew"]["epoch"], "4");
        assert_eq!(wire["renew"]["leaseMs"], "8000");
    }

    #[test]
    fn stream_filters_preserve_channel_and_labels() {
        let feed = Feed {
            channel: Some("dev".into()),
            labels: vec!["team=core".into()],
            ..Default::default()
        };
        let filter = feed.filter().unwrap();
        assert_eq!(filter.labels.get("team").unwrap(), "core");
        assert_eq!(filter.channel.as_deref(), Some("dev"));
    }
}
