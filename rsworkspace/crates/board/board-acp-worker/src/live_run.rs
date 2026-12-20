use std::path::Path;

use agent_client_protocol::v1::schema::{ContentBlock, SessionNotification, SessionUpdate, ToolCallContent};
use board_client::BoardClient;
use board_client::tasks::{self, HeldTask};
use board_client::trogonai::board::v1::TaskLiveRun;
use tokio::sync::watch;
use tracing::warn;
use trogon_sandbox_contract::{LeaseId, TerminalId};
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::constants::LIVE_RUN_RPC_TIMEOUT;

pub(crate) struct LiveRun {
    session: String,
    sandbox_lease: Option<LeaseId>,
    updates: watch::Sender<TaskLiveRun>,
}

impl LiveRun {
    pub(crate) fn start(
        session: &str,
        cwd: &Path,
        agent: &str,
        sandbox_lease: Option<LeaseId>,
    ) -> (Self, watch::Receiver<TaskLiveRun>) {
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
                sandbox_lease,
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
                    ToolCallContent::Terminal(terminal) => {
                        let reference = terminal_reference(self.sandbox_lease.as_ref(), &terminal.terminal_id.0);
                        replace(&mut run.terminal, &reference)
                    }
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

fn terminal_reference(lease: Option<&LeaseId>, id: &str) -> String {
    // Only explicitly marked terminals belong to the WebSocket gateway.
    // A sandboxed agent cannot substitute another lease for its own.
    match (lease, id.strip_prefix("sandbox-terminal:")) {
        (Some(lease), Some(value)) => match TerminalId::new(value) {
            Ok(terminal) => format!("sandbox-terminal:{lease}:{terminal}"),
            Err(_) => "Invalid sandbox terminal".to_owned(),
        },
        _ => id.to_owned(),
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
    let initial = std::time::Duration::from_millis(250);
    let mut backoff = initial;
    loop {
        let snapshot = updates.borrow_and_update().clone();
        let write = tasks::record_live_run(board, board_id, task, session, snapshot);
        let retry = match tokio::time::timeout(LIVE_RUN_RPC_TIMEOUT, write).await {
            Ok(Ok(())) => false,
            Ok(Err(error)) => {
                warn!(task = %task.id, %error, "Could not record live-run metadata");
                tasks::retry_live_run_write(&error)
            }
            Err(_) => {
                warn!(task = %task.id, "Timed out recording live-run metadata");
                true
            }
        };
        tokio::select! {
            result = updates.changed() => {
                if result.is_err() {
                    break;
                }
                backoff = initial;
            }
            () = tokio::time::sleep(backoff), if retry => {
                backoff = (backoff * 2).min(LIVE_RUN_RPC_TIMEOUT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_terminal_references_use_the_granted_sandbox_lease() {
        let lease = LeaseId::new("owned");
        assert_eq!(terminal_reference(Some(&lease), "term-1"), "term-1");
        assert_eq!(
            terminal_reference(Some(&lease), "sandbox-terminal:term-1"),
            "sandbox-terminal:owned:term-1"
        );
        assert_eq!(
            terminal_reference(Some(&lease), "sandbox-terminal:other:term-1"),
            "Invalid sandbox terminal"
        );
        assert_eq!(
            terminal_reference(None, "sandbox-terminal:owned:term-1"),
            "sandbox-terminal:owned:term-1"
        );
    }
}
