use std::path::Path;

use agent_client_protocol::v1::schema::{ContentBlock, SessionNotification, SessionUpdate, ToolCallContent};
use board_client::BoardClient;
use board_client::tasks::{self, HeldTask};
use board_client::trogonai::board::v1::TaskLiveRun;
use tokio::sync::watch;
use tracing::warn;
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::constants::LIVE_RUN_RPC_TIMEOUT;

pub(crate) struct LiveRun {
    session: String,
    updates: watch::Sender<TaskLiveRun>,
}

impl LiveRun {
    pub(crate) fn start(session: &str, cwd: &Path, agent: &str) -> (Self, watch::Receiver<TaskLiveRun>) {
        let (updates, receiver) = watch::channel(TaskLiveRun {
            checkout: cwd.display().to_string(),
            machine: SystemEnv.var("HOSTNAME").unwrap_or_default(),
            agent: agent.to_owned(),
            liveness: "running".into(),
            ..Default::default()
        });
        (
            Self {
                session: session.to_owned(),
                updates,
            },
            receiver,
        )
    }

    pub(crate) fn observe(&self, notification: &SessionNotification) {
        if self.session != *notification.session_id.0 {
            return;
        }
        let content = match &notification.update {
            SessionUpdate::ToolCall(call) => &call.content,
            SessionUpdate::ToolCallUpdate(update) => {
                let Some(content) = &update.fields.content else { return };
                content
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::ResourceLink(link) = &chunk.content {
                    self.updates.send_if_modified(|run| replace(&mut run.result, &link.uri));
                }
                return;
            }
            _ => return,
        };
        self.updates.send_if_modified(|run| {
            let mut changed = false;
            for item in content {
                changed |= match item {
                    ToolCallContent::Terminal(terminal) => replace(&mut run.terminal, &terminal.terminal_id.0),
                    ToolCallContent::Diff(diff) => replace(&mut run.diff, &diff.path.to_string_lossy()),
                    ToolCallContent::Content(block) => match &block.content {
                        ContentBlock::ResourceLink(link) => replace(&mut run.result, &link.uri),
                        _ => false,
                    },
                    _ => false,
                };
            }
            changed
        });
    }
}

fn replace(field: &mut String, value: &str) -> bool {
    if value.trim().is_empty() || field == value {
        return false;
    }
    value.clone_into(field);
    true
}

// A slow Board write must not hold up ACP callbacks or lease renewal. Only
// the latest complete snapshot matters when several updates arrive together.
pub(crate) async fn publish(
    board: &BoardClient,
    board_id: &str,
    task: &HeldTask,
    session: &str,
    mut updates: watch::Receiver<TaskLiveRun>,
) {
    loop {
        let snapshot = updates.borrow_and_update().clone();
        let write = tasks::record_live_run(board, board_id, task, session, snapshot);
        match tokio::time::timeout(LIVE_RUN_RPC_TIMEOUT, write).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!(task = %task.id, %error, "Could not record live-run metadata"),
            Err(_) => warn!(task = %task.id, "Timed out recording live-run metadata"),
        }
        if updates.changed().await.is_err() {
            break;
        }
    }
}
