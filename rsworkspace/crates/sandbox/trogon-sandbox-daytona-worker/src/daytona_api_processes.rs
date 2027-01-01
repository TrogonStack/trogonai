use std::time::Duration;

use reqwest::Method;
use serde::Deserialize;

use crate::safe_id::safe_id;
use crate::{DaytonaApi, DaytonaApiError, ExecuteReply, ExecuteRequest};

const WAIT_MS: u64 = 30_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    id: String,
    state: String,
    exit_code: Option<i32>,
    logs: Option<LogPage>,
    #[serde(default)]
    truncated_head: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exit {
    reason: String,
    exit_code: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogPage {
    frames: Vec<Frame>,
    eof: bool,
    next_cursor: String,
    truncated_head: bool,
}

#[derive(Deserialize)]
struct Frame {
    channel: String,
    data: String,
}

fn missing_exit() -> DaytonaApiError {
    DaytonaApiError::Transport("toolbox process did not report an exit code".to_owned())
}

fn incomplete_logs() -> DaytonaApiError {
    DaytonaApiError::Transport("incomplete toolbox process logs".to_owned())
}

impl DaytonaApi {
    pub(crate) async fn run_process(
        &self,
        id: &str,
        request: &ExecuteRequest,
        deadline: Duration,
    ) -> Result<ExecuteReply, DaytonaApiError> {
        let call = self
            .toolbox(Method::POST, id, "processes")
            .await?
            .timeout(deadline)
            .query(&[("waitMs", WAIT_MS.to_string()), ("logs", "text".to_owned())])
            .json(request);
        let process: Process = Self::parse(&Self::send(call).await?)?;
        safe_id(&process.id, "process id")?;
        if process.truncated_head {
            return Err(incomplete_logs());
        }
        let (exit_code, logs) = if process.state == "terminal" {
            (process.exit_code.ok_or_else(missing_exit)?, process.logs)
        } else {
            (self.wait_for_exit(id, &process.id, deadline).await?, None)
        };
        let result = self.process_output(id, &process.id, logs).await?;
        Ok(ExecuteReply { exit_code, result })
    }

    async fn wait_for_exit(&self, id: &str, process: &str, deadline: Duration) -> Result<i32, DaytonaApiError> {
        let path = format!("processes/{process}");
        loop {
            let wait = self
                .toolbox(Method::GET, id, &format!("{path}/wait"))
                .await?
                .timeout(deadline)
                .query(&[("timeoutMs", WAIT_MS)]);
            let exit: Exit = Self::parse(&Self::send(wait).await?)?;
            if exit.reason != "timed_out" || exit.exit_code.is_some() {
                return exit.exit_code.ok_or_else(missing_exit);
            }
            // A wait timeout and a process stopped by its own deadline share a reason.
            let read = self.toolbox(Method::GET, id, &path).await?;
            let latest: Process = Self::parse(&Self::send(read).await?)?;
            if latest.id != process {
                return Err(missing_exit());
            }
            if latest.state == "terminal" {
                return latest.exit_code.ok_or_else(missing_exit);
            }
        }
    }

    async fn process_output(
        &self,
        id: &str,
        process: &str,
        inline: Option<LogPage>,
    ) -> Result<String, DaytonaApiError> {
        let mut result = String::new();
        let mut cursor = String::new();
        let mut page = inline;
        loop {
            let logs = if let Some(logs) = page.take() {
                logs
            } else {
                let mut call = self
                    .toolbox(Method::GET, id, &format!("processes/{process}/logs"))
                    .await?
                    .query(&[("encoding", "text")]);
                if !cursor.is_empty() {
                    call = call.query(&[("cursor", &cursor)]);
                }
                Self::parse(&Self::send(call).await?)?
            };
            if logs.truncated_head {
                return Err(incomplete_logs());
            }
            for frame in logs.frames {
                if matches!(frame.channel.as_str(), "stdout" | "stderr" | "pty") {
                    result.push_str(&frame.data);
                }
            }
            if logs.eof {
                return Ok(result);
            }
            if logs.next_cursor.is_empty() || logs.next_cursor == cursor {
                return Err(incomplete_logs());
            }
            cursor = logs.next_cursor;
        }
    }
}
