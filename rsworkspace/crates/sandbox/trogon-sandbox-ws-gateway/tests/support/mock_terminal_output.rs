use std::sync::atomic::Ordering;

use serde_json::json;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_ws_gateway::EventSender;

use super::{MockSandboxBackend, TerminalCall, TerminalFault, locked};

pub(super) struct TerminalOutput {
    pub(super) tx: EventSender,
    pub(super) stop: CancellationToken,
    pub(super) completed: oneshot::Sender<()>,
}

impl MockSandboxBackend {
    pub fn burst_terminal_output_on_close(&self) {
        self.terminal_close_burst.store(true, Ordering::SeqCst);
    }

    pub fn terminal_queue_capacity(&self, terminal_id: &str) -> Option<usize> {
        locked(&self.terminal_outputs)
            .get(terminal_id)
            .map(|output| output.tx.max_capacity())
    }

    pub(super) fn release_terminal_exit_after_burst(&self, terminal_id: &str) -> bool {
        let Some(TerminalOutput { tx, stop, completed }) = locked(&self.terminal_outputs).remove(terminal_id) else {
            return false;
        };
        let count = tx.max_capacity();
        for sequence in 1..=count {
            if tx
                .try_send((
                    terminal_id.to_owned(),
                    json!({"type":"data","seq":sequence,"data":"eA=="}),
                ))
                .is_err()
            {
                return false;
            }
        }
        let id = terminal_id.to_owned();
        tokio::spawn(async move {
            if !stop.is_cancelled()
                && tx
                    .send((id, json!({"type":"exit","seq":count + 1,"exit_code":0})))
                    .await
                    .is_ok()
            {
                let _ = completed.send(());
            }
        });
        true
    }

    pub fn stop_terminal_output(&self, terminal_id: &str) -> bool {
        locked(&self.terminal_outputs).remove(terminal_id).is_some()
    }

    pub fn hold_terminal_exit(&self) {
        self.terminal_exit_held.store(true, Ordering::SeqCst);
    }

    pub fn release_terminal_exit(&self, terminal_id: &str) -> bool {
        let Some(TerminalOutput { tx, stop, completed }) = locked(&self.terminal_outputs).remove(terminal_id) else {
            return false;
        };
        if stop.is_cancelled()
            || tx
                .try_send((terminal_id.to_string(), json!({"type":"exit","seq":1,"exit_code":0})))
                .is_err()
        {
            return false;
        }
        completed.send(()).is_ok()
    }
    pub fn set_terminal_unsupported(&self, unsupported: bool) {
        self.terminal_unsupported.store(unsupported, Ordering::SeqCst);
    }

    pub fn set_terminal_fault(&self, fault: Option<TerminalFault>) {
        *locked(&self.terminal_fault) = fault;
    }

    pub fn fail_terminal_subscription(&self, message: &str) {
        *locked(&self.terminal_subscribe_error) = Some(message.to_string());
    }

    pub fn terminal_ops(&self) -> Vec<TerminalCall> {
        locked(&self.terminal_ops).clone()
    }

    pub fn terminal_subscriptions(&self) -> Vec<String> {
        locked(&self.terminal_subscriptions).clone()
    }
}
