use std::sync::atomic::Ordering;

use serde_json::json;

use super::{MockSandboxBackend, TerminalCall, TerminalFault, locked};

impl MockSandboxBackend {
    pub(super) fn subscribe_output(
        &self,
        terminal_id: &trogon_sandbox_contract::TerminalId,
        tx: trogon_sandbox_ws_gateway::EventSender,
        stop: tokio_util::sync::CancellationToken,
        completed: tokio::sync::oneshot::Sender<()>,
    ) -> u64 {
        let mut outputs = locked(&self.terminal_outputs);
        let next = outputs.get(terminal_id.as_str()).map_or(1, |(_, _, _, next)| *next);
        outputs.insert(terminal_id.as_str().to_string(), (tx, stop, completed, next));
        next
    }

    pub fn burst_terminal_output_on_close(&self) {
        self.terminal_close_burst.store(true, Ordering::SeqCst);
    }

    pub fn terminal_queue_capacity(&self, terminal_id: &str) -> Option<usize> {
        locked(&self.terminal_outputs)
            .get(terminal_id)
            .map(|(tx, _, _, _)| tx.max_capacity())
    }

    pub(super) fn release_terminal_exit_after_burst(&self, terminal_id: &str) -> bool {
        let Some((tx, stop, completed, next_seq)) = locked(&self.terminal_outputs).remove(terminal_id) else {
            return false;
        };
        let count = tx.max_capacity() as u64;
        for sequence in next_seq..next_seq + count {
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
                    .send((id, json!({"type":"exit","seq":next_seq + count,"exit_code":0})))
                    .await
                    .is_ok()
            {
                let _ = completed.send(());
            }
        });
        true
    }

    pub fn emit_terminal_data(&self, terminal_id: &str) -> bool {
        let mut outputs = locked(&self.terminal_outputs);
        let Some((tx, stop, _, next_seq)) = outputs.get_mut(terminal_id) else {
            return false;
        };
        let event = json!({"type":"data","seq":*next_seq,"data":"eA=="});
        if stop.is_cancelled() || tx.try_send((terminal_id.to_owned(), event)).is_err() {
            return false;
        }
        *next_seq += 1;
        true
    }

    pub fn stop_terminal_output(&self, terminal_id: &str) -> bool {
        locked(&self.terminal_outputs).remove(terminal_id).is_some()
    }

    pub fn hold_terminal_exit(&self) {
        self.terminal_exit_held.store(true, Ordering::SeqCst);
    }

    pub fn release_terminal_exit(&self, terminal_id: &str) -> bool {
        let Some((tx, stop, completed, next_seq)) = locked(&self.terminal_outputs).remove(terminal_id) else {
            return false;
        };
        if stop.is_cancelled()
            || tx
                .try_send((
                    terminal_id.to_string(),
                    json!({"type":"exit","seq":next_seq,"exit_code":0}),
                ))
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
