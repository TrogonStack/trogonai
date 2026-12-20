use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{LeaseId, ServiceAccountId, TenantId, TerminalError, TerminalId, TerminalOp};

use crate::constants::TERMINAL_CLEANUP_TIMEOUT;
use crate::terminal_close_state::TerminalCloseState;
use crate::terminal_history::TerminalHistory;
use crate::terminal_sessions::OpenTerminal;
use crate::{EventSender, TerminalSubscription, ToolContext};

const DETACHED_TTL: Duration = Duration::from_secs(300);
const MAX_PERSISTENT: usize = 1024;

#[derive(Clone, Default)]
pub(crate) struct TerminalDirectory(Arc<Mutex<HashMap<TerminalId, Entry>>>);

struct Entry {
    tenant: TenantId,
    account: ServiceAccountId,
    lease: LeaseId,
    history: watch::Receiver<TerminalHistory>,
    detached: Arc<watch::Sender<Option<Instant>>>,
}

pub(crate) struct Writer(Arc<watch::Sender<Option<Instant>>>);

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.send_replace(Some(Instant::now() + DETACHED_TTL));
    }
}

impl TerminalDirectory {
    pub(crate) async fn register(
        &self,
        ctx: &ToolContext,
        id: TerminalId,
        lease: LeaseId,
        mut incoming: mpsc::Receiver<(String, serde_json::Value)>,
        stop: CancellationToken,
    ) -> Result<OpenTerminal, TerminalError> {
        let mut entries = self.0.lock().await;
        if entries.len() >= MAX_PERSISTENT {
            return Err(TerminalError::TooManyTerminals {
                max: MAX_PERSISTENT as u32,
            });
        }
        let (history, reader) = watch::channel(TerminalHistory::default());
        let (detached, mut deadline) = watch::channel(None);
        let entry = Entry {
            tenant: ctx.tenant(),
            account: ctx.session.service_account.clone(),
            lease: lease.clone(),
            history: reader,
            detached: Arc::new(detached),
        };
        let opened = entry.connect(ctx, &id, None)?;
        entries.insert(id.clone(), entry);
        let directory = Arc::downgrade(&self.0);
        let backend = ctx.backend.clone();
        let key = ctx.api_key().to_owned();
        tokio::spawn(async move {
            loop {
                let expiry = *deadline.borrow_and_update();
                tokio::select! {
                    biased;
                    changed = deadline.changed() => if changed.is_err() { break },
                    () = tokio::time::sleep_until(expiry.unwrap_or_else(Instant::now)), if expiry.is_some() => {
                        if let Some(directory) = directory.upgrade() {
                            let mut entries = directory.lock().await;
                            if *deadline.borrow() != expiry {
                                continue;
                            }
                            entries.remove(&id);
                        }
                        break;
                    }
                    event = incoming.recv() => {
                        let Some((_, frame)) = event else { break };
                        let exited = frame["type"] == "exit";
                        history.send_modify(|window| window.push(frame));
                        if exited { break; }
                    }
                }
            }
            stop.cancel();
            if let Some(directory) = directory.upgrade() {
                directory.lock().await.remove(&id);
            }
            if !history.borrow().ended() {
                let close = backend.terminal(&key, &lease, id, TerminalOp::Close);
                let _ = tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, close).await;
            }
        });
        Ok(opened)
    }

    pub(crate) async fn attach(
        &self,
        ctx: &ToolContext,
        id: &TerminalId,
        lease: &LeaseId,
        resume_from: Option<u64>,
    ) -> Result<OpenTerminal, TerminalError> {
        let entries = self.0.lock().await;
        let entry = entries
            .get(id)
            .filter(|entry| {
                entry.lease == *lease
                    && entry.tenant == ctx.session.tenant
                    && entry.account == ctx.session.service_account
            })
            .ok_or(TerminalError::NotFound)?;
        entry.connect(ctx, id, resume_from)
    }
}

impl Entry {
    fn connect(
        &self,
        ctx: &ToolContext,
        id: &TerminalId,
        resume_from: Option<u64>,
    ) -> Result<OpenTerminal, TerminalError> {
        if self.history.borrow().ended() || ctx.session.is_expired().unwrap_or(true) {
            return Err(TerminalError::NotFound);
        }
        if Arc::strong_count(&self.detached) > 1 {
            return Err(TerminalError::IdInUse);
        }
        if self
            .detached
            .borrow()
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            return Err(TerminalError::NotFound);
        }
        if resume_from.is_some_and(|seq| seq >= self.history.borrow().next()) {
            return Err(TerminalError::InvalidRequest {
                reason: "terminal cursor is ahead of output".into(),
            });
        }
        self.detached.send_replace(None);
        let stop = CancellationToken::new();
        let output = relay(
            self.history.clone(),
            id.as_str().to_owned(),
            resume_from,
            ctx.events.clone(),
            stop.clone(),
        );
        Ok(OpenTerminal {
            lease_id: self.lease.clone(),
            writer: Some(Writer(self.detached.clone())),
            stop,
            output,
            close_state: TerminalCloseState::Open,
        })
    }
}

fn relay(
    mut history: watch::Receiver<TerminalHistory>,
    id: String,
    resume_from: Option<u64>,
    events: EventSender,
    stop: CancellationToken,
) -> TerminalSubscription {
    let mut cursor = history.borrow().start(resume_from);
    let (done, completion) = oneshot::channel();
    tokio::spawn(async move {
        let forward = async {
            loop {
                let batch = history.borrow_and_update().read(&mut cursor);
                for frame in batch {
                    let ended = frame["type"] == "exit";
                    if events.send((id.clone(), frame)).await.is_err() {
                        return;
                    }
                    if ended {
                        let _ = done.send(());
                        return;
                    }
                }
                if history.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => {},
            () = forward => {},
        }
    });
    TerminalSubscription::new(completion)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn fresh_attachment_replays_retained_output_without_a_spurious_reset() {
        let mut history = TerminalHistory::default();
        for seq in 0..66 {
            history.push(json!({"type":"data", "seq":seq,"data":"eA=="}));
        }
        let (tx, mut rx) = mpsc::channel(128);
        let (_updates, reader) = watch::channel(history);
        let stop = CancellationToken::new();
        let _relay = relay(reader, "term".into(), None, tx, stop.clone());
        let first = rx.recv().await.map(|(_, frame)| frame);
        stop.cancel();
        assert_eq!(first, Some(json!({"type":"data","seq":2,"data":"eA=="})));
    }
}
