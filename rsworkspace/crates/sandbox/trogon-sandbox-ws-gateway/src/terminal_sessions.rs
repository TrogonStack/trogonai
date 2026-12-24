use std::collections::HashMap;

use trogon_sandbox_contract::{TerminalId, TerminalOp};

use crate::ToolContext;
use crate::constants::TERMINAL_CLEANUP_TIMEOUT;
use crate::terminal_close_state::TerminalCloseState;
use crate::terminal_directory::{Access, OpenTerminal};

/// The terminals one socket may observe or control.
#[derive(Default)]
pub struct TerminalSessions {
    open: HashMap<TerminalId, OpenTerminal>,
}

impl TerminalSessions {
    pub(crate) fn len(&self) -> usize {
        self.open.len()
    }

    pub(crate) fn has_persistent(&self) -> bool {
        self.open.values().any(|open| !matches!(open.access, Access::Socket))
    }

    pub(crate) fn contains(&self, id: &TerminalId) -> bool {
        self.open.contains_key(id)
    }

    pub(crate) fn insert(&mut self, terminal_id: TerminalId, terminal: OpenTerminal) {
        self.open.insert(terminal_id, terminal);
    }

    pub(crate) fn get(&self, terminal_id: &TerminalId) -> Option<&OpenTerminal> {
        self.open
            .get(terminal_id)
            .filter(|open| open.close_state == TerminalCloseState::Open)
    }

    pub(crate) fn get_mut(&mut self, terminal_id: &TerminalId) -> Option<&mut OpenTerminal> {
        self.open.get_mut(terminal_id)
    }

    pub(crate) fn remove(&mut self, terminal_id: &TerminalId) -> Option<OpenTerminal> {
        self.open.remove(terminal_id)
    }

    /// Closes socket-bound terminals and retries interrupted closes. Best effort and bounded: the socket is already gone, and the
    /// worker also ends terminals when the lease is released.
    pub(crate) async fn close_all(&mut self, ctx: &ToolContext) {
        for (terminal_id, open) in self.open.drain() {
            open.stop.cancel();
            if matches!(&open.access,Access::Writer{guard} if !guard.valid())
                || open.close_state == TerminalCloseState::BackendClosed
                || (!matches!(open.access, Access::Socket) && open.close_state == TerminalCloseState::Open)
            {
                continue;
            }
            let close = ctx
                .backend
                .terminal(ctx.api_key(), &open.lease_id, terminal_id, TerminalOp::Close);
            let _ = tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, close).await;
        }
    }
}
