use std::collections::BTreeMap;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::{
    fs::{MetadataExt, OpenOptionsExt},
    process::ExitStatusExt,
};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use connectrpc::ErrorCode;
#[cfg(unix)]
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use serde::Deserialize;
use tokio::process::{Child, Command};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};

use crate::{BoardClient, trogonai::board::v1alpha1 as api};
use api::change_task_request::Action;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileTask {
    key: Option<String>,
    text: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    needs: Vec<FileNeed>,
    #[serde(rename = "for")]
    assignee: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FileNeed {
    Task(String),
    Local(LocalRef),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalRef {
    key: String,
}

fn parse_plan(json: &[u8]) -> Result<Vec<api::PlanTask>> {
    let file: Vec<FileTask> = serde_json::from_slice(json)?;
    Ok(file
        .into_iter()
        .map(|task| api::PlanTask {
            key: task.key,
            text: task.text,
            labels: task.labels.into_iter().collect(),
            assignee: task.assignee,
            needs: task
                .needs
                .into_iter()
                .map(|need| api::PlanNeed {
                    reference: Some(match need {
                        FileNeed::Task(id) => api::plan_need::Reference::TaskId(id),
                        FileNeed::Local(local) => api::plan_need::Reference::Key(local.key),
                    }),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })
        .collect())
}

pub async fn create_plan(
    client: &BoardClient,
    board: &str,
    channel: &str,
    key: &str,
    json: &[u8],
) -> Result<Vec<String>> {
    let tasks = parse_plan(json)?;
    let request = api::CreatePlanRequest {
        board_id: board.into(),
        channel: channel.into(),
        idempotency_key: key.into(),
        tasks,
        ..Default::default()
    };
    Ok(client.create_plan(request).await?.into_owned().task_ids)
}

pub enum RunTarget {
    Task(String),
    Ready {
        channel: String,
        labels: BTreeMap<String, String>,
        wait_ms: u64,
    },
}

async fn change(
    client: &BoardClient,
    board: &str,
    task: &str,
    key: Option<String>,
    action: Action,
) -> Result<api::WriteResponse> {
    let req = api::ChangeTaskRequest {
        board_id: board.into(),
        task_id: task.into(),
        idempotency_key: key,
        action: Some(action),
        ..Default::default()
    };
    Ok(client.change_task(req).await?.into_owned())
}

async fn claim(
    client: &BoardClient,
    board: &str,
    target: RunTarget,
    lease_ms: u64,
    key: &str,
) -> Result<Option<HeldTask>> {
    let (task_id, thread_id, lease) = match target {
        RunTarget::Task(id) => {
            let response = change(
                client,
                board,
                &id,
                Some(key.into()),
                Action::Claim(
                    api::Claim {
                        lease_ms,
                        ..Default::default()
                    }
                    .into(),
                ),
            )
            .await?;
            (response.task_id, response.thread_id, response.lease)
        }
        RunTarget::Ready {
            channel,
            labels,
            wait_ms,
        } => {
            let req = api::ClaimNextRequest {
                board_id: board.into(),
                channel,
                labels: labels.into_iter().collect(),
                lease_ms,
                wait_ms,
                idempotency_key: Some(key.into()),
                ..Default::default()
            };
            let response = client.claim_next(req).await?.into_owned();
            let Some(task) = response.claimed.into_option() else {
                return Ok(None);
            };
            (task.task_id, task.thread_id, response.lease)
        }
    };
    Ok(Some(HeldTask {
        id: task_id.context("claim response missing task ID")?,
        thread_id,
        lease: lease.into_option().context("claim response missing lease")?,
        lease_ms,
        key: key.into(),
        live_run: Default::default(),
    }))
}

async fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(id) = child.id() {
        let _ = killpg(Pid::from_raw(id as i32), Signal::SIGKILL);
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

#[cfg(unix)]
async fn interrupted() -> Result<i32> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = term.recv() => Ok(143),
        _ = interrupt.recv() => Ok(130),
    }
}
#[cfg(not(unix))]
async fn interrupted() -> Result<i32> {
    tokio::signal::ctrl_c().await?;
    Ok(130)
}

fn clock_ms() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?)
}

fn worker_command(program: &str, args: &[String], id: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_remove("BOARD_TOKEN")
        .env("BOARD_TASK", id)
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command
}

pub async fn run(
    client: &BoardClient,
    board: &str,
    target: RunTarget,
    lease_ms: u64,
    key: &str,
    result: Option<&str>,
    argv: &[String],
) -> Result<i32> {
    run_with_outputs(client, board, target, lease_ms, key, result, None, argv).await
}

pub struct RunOutputs<'a> {
    pub issue: &'a str,
    pub paths: &'a [std::path::PathBuf],
}

impl RunOutputs<'_> {
    async fn publish(&self, client: &BoardClient, board: &str, id: &str, epoch: u64) -> Result<()> {
        let mut outputs = Vec::new();
        let mut remaining = 256 * 1024;
        for path in self.paths {
            let kind = match path.extension().and_then(|e| e.to_str()) {
                Some("md" | "markdown") => api::IssueArtifactKind::Generic,
                Some("html" | "htm") => api::IssueArtifactKind::EmbeddedHtml,
                _ => bail!("task artifact outputs must be Markdown or HTML files"),
            };
            let name = path
                .file_name()
                .and_then(|v| v.to_str())
                .context("output needs a UTF-8 filename")?;
            let mut open = std::fs::OpenOptions::new();
            open.read(true);
            #[cfg(unix)]
            {
                open.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                open.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
            }
            let file = open.open(path).with_context(|| format!("read worker output {name}"))?;
            let metadata = file.metadata()?;
            ensure!(
                metadata.is_file() && !metadata.file_type().is_symlink(),
                "worker output must be a regular file"
            );
            #[cfg(unix)]
            {
                ensure!(metadata.nlink() == 1, "worker output must be a single-link file");
            }
            let mut body = String::new();
            file.take(remaining as u64 + 1).read_to_string(&mut body)?;
            ensure!(body.len() <= remaining, "worker outputs exceed 256 KiB");
            remaining -= body.len();
            outputs.push(api::TaskArtifactOutput {
                name: name.into(),
                body,
                kind: kind.into(),
                ..Default::default()
            });
        }
        client
            .complete_task_with_artifacts(api::CompleteTaskWithArtifactsRequest {
                board_id: board.into(),
                issue_id: self.issue.into(),
                task_id: id.into(),
                epoch,
                outputs,
                ..Default::default()
            })
            .await?;
        Ok(())
    }
}

/// A task this worker claimed, with the lease it must present to change it.
pub struct HeldTask {
    pub id: String,
    pub thread_id: String,
    pub lease: api::Lease,
    lease_ms: u64,
    key: String,
    live_run: tokio::sync::Mutex<Option<LiveRunWrite>>,
}

impl HeldTask {
    pub fn epoch(&self) -> u64 {
        self.lease.epoch
    }

    /// Check that `state` still shows this claim, and return when it expires.
    pub fn live_until(&self, state: &api::Thread) -> Result<u64> {
        let now = clock_ms()?;
        let live = state
            .task
            .as_option()
            .and_then(|task| task.lease.as_option())
            .filter(|live| live.holder == self.lease.holder && live.epoch == self.epoch() && live.expires_at_ms > now)
            .context("claim no longer held")?;
        Ok(live.expires_at_ms)
    }
}

/// Claim a task and read its thread. `None` when a [`RunTarget::Ready`]
/// wait found nothing ready.
pub async fn claim_task(
    client: &BoardClient,
    board: &str,
    target: RunTarget,
    lease_ms: u64,
    key: &str,
) -> Result<Option<(HeldTask, api::Thread)>> {
    ensure!(
        lease_ms >= 3 && !key.trim().is_empty(),
        "positive lease and idempotency key required"
    );
    let Some(task) = claim(client, board, target, lease_ms, key).await? else {
        return Ok(None);
    };
    let state = client
        .get_thread(api::GetThreadRequest {
            board_id: board.into(),
            thread_id: task.thread_id.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    ensure!(
        state.thread_id == task.thread_id
            && state
                .task
                .as_option()
                .is_some_and(|current| current.id == task.id && current.thread_id == task.thread_id),
        "claim response does not match the task discussion"
    );
    Ok(Some((task, state)))
}

/// Run `work` while renewing `task`'s lease, which expires at
/// `expires_at_ms` (see [`HeldTask::live_until`]), every third of its length.
/// `None` means `stop` fired first. An error means the lease was lost or
/// expired. Either way `work` has been dropped: release the task after a
/// stop, and treat it as abandoned after an error.
pub async fn hold<T>(
    client: &BoardClient,
    board: &str,
    task: &HeldTask,
    expires_at_ms: u64,
    work: impl Future<Output = T>,
    stop: impl Future<Output = ()>,
) -> Result<Option<T>> {
    let mut deadline_ms = expires_at_ms;
    let epoch = task.epoch();
    let lease_ms = task.lease_ms;
    let period = Duration::from_millis((lease_ms / 3).max(1));
    tokio::pin!(work);
    tokio::pin!(stop);
    loop {
        let remaining = deadline_ms.saturating_sub(clock_ms()?);
        if remaining == 0 {
            bail!("task lease expired");
        }
        let delay = period.min(Duration::from_millis((remaining / 3).max(1)));
        tokio::select! {
            done = &mut work => return Ok(Some(done)),
            () = &mut stop => return Ok(None),
            _ = tokio::time::sleep(delay) => {
                let renew = api::Renew { epoch, lease_ms, ..Default::default() };
                let request = change(client, board, &task.id, None, Action::Renew(renew.into()));
                let left = deadline_ms.saturating_sub(clock_ms()?);
                match tokio::time::timeout(Duration::from_millis(left), request).await {
                    Ok(Ok(write)) => match write.lease.into_option() {
                        Some(next) if next.epoch == epoch && next.holder == task.lease.holder => {
                            deadline_ms = next.expires_at_ms;
                        }
                        _ => bail!("task renewal did not return the held lease"),
                    },
                    Ok(Err(error)) => return Err(error.context("lost task lease")),
                    Err(_) => bail!("task renewal did not finish before expiry"),
                }
            }
        }
    }
}

/// Post `text` as a reply on the task's thread.
pub async fn reply(client: &BoardClient, board: &str, task: &HeldTask, text: &str) -> Result<()> {
    let reply = api::Reply {
        message_id: crate::new_message_id(),
        content: api::Content {
            markdown: text.into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let req = api::WriteMessageRequest {
        board_id: board.into(),
        thread_id: task.thread_id.clone(),
        idempotency_key: Some(format!("{}.result", task.key)),
        action: Some(api::write_message_request::Action::Reply(reply.into())),
        ..Default::default()
    };
    client.write_message(req).await?;
    Ok(())
}

/// Record the agent session the claim's work runs in, so a later claim of
/// the same task can resume it. Only the live claim may record one.
pub async fn record_session(client: &BoardClient, board: &str, task: &HeldTask, session: &str) -> Result<()> {
    let record = api::RecordSession {
        epoch: task.epoch(),
        session: session.into(),
        ..Default::default()
    };
    settle(client, board, task, "session", Action::RecordSession(record.into())).await
}

struct LiveRunWrite {
    action: Action,
    key: String,
    needs_receipt: bool,
}

/// A timeout or transport failure may hide an accepted write. A rejected
/// command needs a new snapshot, lease or deployment before it can succeed.
pub fn retry_live_run_write(error: &anyhow::Error) -> bool {
    !matches!(
        error.downcast_ref::<connectrpc::ConnectError>().map(|e| e.code),
        Some(
            ErrorCode::FailedPrecondition
                | ErrorCode::InvalidArgument
                | ErrorCode::NotFound
                | ErrorCode::AlreadyExists
                | ErrorCode::PermissionDenied
                | ErrorCode::Unauthenticated
                | ErrorCode::Unimplemented
        )
    )
}

impl LiveRunWrite {
    async fn send(&mut self, client: &BoardClient, board: &str, task: &HeldTask) -> Result<()> {
        // An access denial on a retry says nothing about the first attempt.
        // Keep the fence set across dropped futures until Board confirms the key.
        let unresolved = std::mem::replace(&mut self.needs_receipt, true);
        let result = settle(client, board, task, &self.key, self.action.clone()).await;
        self.needs_receipt = result
            .as_ref()
            .is_err_and(|error| unresolved || retry_live_run_write(error));
        result
    }
}

async fn change_live_run(client: &BoardClient, board: &str, task: &HeldTask, action: Action) -> Result<()> {
    let mut last = task.live_run.lock().await;
    if let Some(previous) = last.as_mut() {
        if previous.action == action {
            return previous.send(client, board, task).await;
        }
        // A timeout drops the client future, but the server may still append.
        // Establish the old key's receipt before allowing a newer snapshot
        // through, so any delayed copy replays that receipt.
        if previous.needs_receipt {
            previous.send(client, board, task).await?;
        }
    }
    let write = last.insert(LiveRunWrite {
        action,
        key: format!("live-run-{}", ulid::Ulid::generate()),
        needs_receipt: false,
    });
    write.send(client, board, task).await
}

pub async fn record_live_run(
    client: &BoardClient,
    board: &str,
    task: &HeldTask,
    session: &str,
    live_run: api::TaskLiveRun,
) -> Result<()> {
    let record = api::RecordLiveRun {
        epoch: task.epoch(),
        session: session.into(),
        live_run: buffa::MessageField::some(live_run),
        ..Default::default()
    };
    change_live_run(client, board, task, Action::RecordLiveRun(record.into())).await
}

pub async fn clear_live_run(client: &BoardClient, board: &str, task: &HeldTask, session: &str) -> Result<()> {
    let clear = api::ClearLiveRun {
        epoch: task.epoch(),
        session: session.into(),
        ..Default::default()
    };
    change_live_run(client, board, task, Action::ClearLiveRun(clear.into())).await
}

/// Send `action` for the claim, under the claim's key plus `suffix`.
async fn settle(client: &BoardClient, board: &str, task: &HeldTask, suffix: &str, action: Action) -> Result<()> {
    let key = format!("{}.{suffix}", task.key);
    change(client, board, &task.id, Some(key), action).await?;
    Ok(())
}

fn lease_epoch(task: &HeldTask) -> api::LeaseEpoch {
    api::LeaseEpoch {
        epoch: task.epoch(),
        ..Default::default()
    }
}

pub async fn complete(client: &BoardClient, board: &str, task: &HeldTask) -> Result<()> {
    settle(
        client,
        board,
        task,
        "complete",
        Action::Complete(lease_epoch(task).into()),
    )
    .await
}

/// Publish the answer and complete its claim in a single thread append.
pub async fn complete_with_reply(client: &BoardClient, board: &str, task: &HeldTask, text: &str) -> Result<()> {
    let result = api::CompleteWithReply {
        epoch: task.epoch(),
        markdown: text.into(),
        ..Default::default()
    };
    settle(
        client,
        board,
        task,
        "complete",
        Action::CompleteWithReply(result.into()),
    )
    .await
}

pub async fn fail(client: &BoardClient, board: &str, task: &HeldTask, reason: String) -> Result<()> {
    let fail = api::Fail {
        epoch: task.epoch(),
        reason,
        ..Default::default()
    };
    settle(client, board, task, "failed", Action::Fail(fail.into())).await
}

pub async fn release(client: &BoardClient, board: &str, task: &HeldTask) -> Result<()> {
    settle(
        client,
        board,
        task,
        "released",
        Action::Release(lease_epoch(task).into()),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_with_outputs(
    client: &BoardClient,
    board: &str,
    target: RunTarget,
    lease_ms: u64,
    key: &str,
    result: Option<&str>,
    outputs: Option<RunOutputs<'_>>,
    argv: &[String],
) -> Result<i32> {
    let (program, args) = argv.split_first().context("task run requires a command")?;
    let (task, state) = claim_task(client, board, target, lease_ms, key)
        .await?
        .context("no ready task")?;
    let epoch = task.epoch();
    if let Some(outputs) = &outputs {
        ensure!(
            !outputs.paths.is_empty() && outputs.paths.len() <= 8,
            "choose one to eight worker outputs"
        );
        if state
            .task
            .as_option()
            .is_some_and(|task| task.state == "completed" && task.attempts == epoch)
        {
            outputs.publish(client, board, &task.id, epoch).await?;
            return Ok(0);
        }
    }
    let expires_at_ms = task.live_until(&state)?;
    let mut child = match worker_command(program, args, &task.id).spawn() {
        Ok(child) => child,
        Err(error) => {
            fail(client, board, &task, "could not start command".into()).await?;
            return Err(error.into());
        }
    };
    let mut signal = None;
    let stopped = async { signal = Some(interrupted().await) };
    let held = hold(client, board, &task, expires_at_ms, child.wait(), stopped).await;
    let status = match held {
        Ok(Some(exited)) => exited?,
        Ok(None) => {
            stop(&mut child).await;
            release(client, board, &task).await?;
            return signal.context("task run stopped without a signal")?;
        }
        Err(error) => {
            stop(&mut child).await;
            return Err(error);
        }
    };
    #[cfg(unix)]
    let code = status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
    #[cfg(not(unix))]
    let code = status.code().unwrap_or(1);
    if code == 0 {
        if let Some(text) = result {
            reply(client, board, &task, text).await?;
        }
        if let Some(outputs) = outputs {
            outputs.publish(client, board, &task.id, epoch).await?;
            return Ok(0);
        }
        complete(client, board, &task).await?;
    } else {
        fail(client, board, &task, format!("command exited with status {code}")).await?;
    }
    Ok(code)
}

#[cfg(test)]
mod tests;
