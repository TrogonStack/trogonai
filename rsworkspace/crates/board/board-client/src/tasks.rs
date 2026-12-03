use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tokio::process::{Child, Command};

use crate::{BoardClient, board::v1 as api};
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
    Thread(String),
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
                        FileNeed::Thread(id) => api::plan_need::Reference::ThreadId(id),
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
    Ok(client.create_plan(request).await?.into_owned().thread_ids)
}

pub enum RunTarget {
    Thread(String),
    Ready {
        channel: String,
        labels: BTreeMap<String, String>,
        wait_ms: u64,
    },
}

async fn change(
    client: &BoardClient,
    board: &str,
    thread: &str,
    key: Option<String>,
    action: Action,
) -> Result<api::WriteResponse> {
    let req = api::ChangeTaskRequest {
        board_id: board.into(),
        thread_id: thread.into(),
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
) -> Result<(String, api::Lease)> {
    match target {
        RunTarget::Thread(id) => {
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
            Ok((
                id,
                response.lease.into_option().context("claim response missing lease")?,
            ))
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
            let task = response.claimed.into_option().context("no ready task")?;
            Ok((
                task.thread_id,
                response.lease.into_option().context("claim response missing lease")?,
            ))
        }
    }
}

async fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(id) = child.id() {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        let _ = killpg(Pid::from_raw(id as i32), Signal::SIGKILL);
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

#[cfg(unix)]
async fn interrupted() -> Result<i32> {
    use tokio::signal::unix::{SignalKind, signal};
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
        use std::io::Read;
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
                use std::os::unix::fs::OpenOptionsExt;
                open.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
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
                use std::os::unix::fs::MetadataExt;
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
    ensure!(
        lease_ms >= 3 && !key.trim().is_empty(),
        "positive lease and idempotency key required"
    );
    let (id, lease) = claim(client, board, target, lease_ms, key).await?;
    let epoch = lease.epoch;
    let state = client
        .get_thread(api::GetThreadRequest {
            board_id: board.into(),
            thread_id: id.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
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
            outputs.publish(client, board, &id, epoch).await?;
            return Ok(0);
        }
    }
    let live = state
        .task
        .as_option()
        .and_then(|task| task.lease.as_option())
        .context("claim no longer held")?;
    ensure!(
        live.holder == lease.holder && live.epoch == epoch && live.expires_at_ms > clock_ms()?,
        "claim no longer held"
    );
    let mut child = match worker_command(program, args, &id).spawn() {
        Ok(child) => child,
        Err(error) => {
            change(
                client,
                board,
                &id,
                Some(format!("{key}.failed")),
                Action::Fail(
                    api::Fail {
                        epoch,
                        reason: "could not start command".into(),
                        ..Default::default()
                    }
                    .into(),
                ),
            )
            .await?;
            return Err(error.into());
        }
    };
    let signals = interrupted();
    tokio::pin!(signals);
    let period = Duration::from_millis((lease_ms / 3).max(1));
    let mut deadline_ms = live.expires_at_ms;
    let code = loop {
        let remaining = deadline_ms.saturating_sub(clock_ms()?);
        if remaining == 0 {
            stop(&mut child).await;
            bail!("task lease expired");
        }
        let delay = period.min(Duration::from_millis((remaining / 3).max(1)));
        tokio::select! {
            exited = child.wait() => {
                let status = exited?;
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    break status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
                }
                #[cfg(not(unix))]
                break status.code().unwrap_or(1);
            }
            signal = &mut signals => {
                stop(&mut child).await;
                let release = api::LeaseEpoch { epoch, ..Default::default() };
                change(client, board, &id, Some(format!("{key}.released")), Action::Release(release.into())).await?;
                return signal;
            }
            _ = tokio::time::sleep(delay) => {
                let renew = api::Renew { epoch, lease_ms, ..Default::default() };
                let request = change(client, board, &id, None, Action::Renew(renew.into()));
                let remaining = deadline_ms.saturating_sub(clock_ms()?);
                let renewed = tokio::time::timeout(Duration::from_millis(remaining), request).await;
                match renewed {
                    Ok(Ok(write)) => match write.lease.into_option() {
                        Some(next) if next.epoch == epoch && next.holder == lease.holder => {
                            deadline_ms = next.expires_at_ms;
                        }
                        _ => {
                            stop(&mut child).await;
                            bail!("task renewal did not return the held lease");
                        }
                    }
                    Ok(Err(error)) => {
                        stop(&mut child).await;
                        return Err(error.context("lost task lease"));
                    }
                    Err(_) => {
                        stop(&mut child).await;
                        bail!("task renewal did not finish before expiry");
                    }
                }
            }
        }
    };
    if code == 0 {
        if let Some(text) = result {
            let message_id = format!("msg-{}", ulid::Ulid::new().to_string().to_lowercase());
            let reply = api::Reply {
                message_id,
                content: api::Content {
                    markdown: text.into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            };
            let req = api::WriteMessageRequest {
                board_id: board.into(),
                thread_id: id.clone(),
                idempotency_key: Some(format!("{key}.result")),
                action: Some(api::write_message_request::Action::Reply(reply.into())),
                ..Default::default()
            };
            client.write_message(req).await?;
        }
        if let Some(outputs) = outputs {
            outputs.publish(client, board, &id, epoch).await?;
            return Ok(0);
        }
        change(
            client,
            board,
            &id,
            Some(format!("{key}.complete")),
            Action::Complete(
                api::LeaseEpoch {
                    epoch,
                    ..Default::default()
                }
                .into(),
            ),
        )
        .await?;
    } else {
        change(
            client,
            board,
            &id,
            Some(format!("{key}.failed")),
            Action::Fail(
                api::Fail {
                    epoch,
                    reason: format!("command exited with status {code}"),
                    ..Default::default()
                }
                .into(),
            ),
        )
        .await?;
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_receives_task_id_and_explicitly_removes_parent_bearer() {
        let command = worker_command("worker", &[], "thread");
        let env = command
            .as_std()
            .get_envs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert!(matches!(env.get(std::ffi::OsStr::new("BOARD_TOKEN")), Some(None)));
        assert!(matches!(env.get(std::ffi::OsStr::new("BOARD_TASK")),Some(Some(id)) if *id=="thread"));
    }
    #[test]
    fn plan_parser_rejects_unknown_fields_including_nested_references() {
        assert!(parse_plan(br#"[{"text":"ship","need":[]}]"#).is_err());
        assert!(parse_plan(br#"[{"text":"ship","needs":[{"key":"work","typo":true}]}]"#).is_err());
        let rows = parse_plan(
            br#"[{"key":"work","text":"write"},{"text":"review","needs":[{"key":"work"}],"for":"reviewer"}]"#,
        )
        .unwrap();
        assert_eq!(rows[1].assignee.as_deref(), Some("reviewer"));
    }
}
