use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{LeaseId, ServiceAccountId, TenantId, TerminalError, TerminalId, TerminalOp};

use crate::constants::{DETACHED_TTL, MAX_PERSISTENT, TERMINAL_CLEANUP_TIMEOUT};
use crate::terminal_close_state::TerminalCloseState;
use crate::terminal_history::TerminalHistory;
use crate::{EventSender, SandboxBackend, SessionRecord, TerminalSubscription};

pub(crate) struct TerminalContext<'a> {
    pub session: &'a SessionRecord,
    pub backend: &'a Arc<dyn SandboxBackend>,
    pub events: &'a EventSender,
}

pub(crate) enum Access {
    Socket,
    Writer { guard: Writer },
    Viewer,
}

/// An attachment owned by this socket.
pub(crate) struct OpenTerminal {
    pub lease_id: LeaseId,
    pub access: Access,
    pub stop: CancellationToken,
    pub output: TerminalSubscription,
    pub close_state: TerminalCloseState,
}

#[derive(Clone, Default)]
pub(crate) struct TerminalDirectory(Arc<Mutex<HashMap<TerminalId, Entry>>>);

struct Entry {
    tenant: TenantId,
    account: ServiceAccountId,
    lease: LeaseId,
    history: watch::Receiver<TerminalHistory>,
    ownership: watch::Sender<Ownership>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ownership {
    Writing,
    Detached(Instant),
    Closing(Instant),
}

pub(crate) struct Writer(watch::Sender<Ownership>);

impl Writer {
    pub(crate) fn closing(&self) {
        self.0
            .send_replace(Ownership::Closing(Instant::now() + TERMINAL_CLEANUP_TIMEOUT));
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.send_modify(|state| {
            if *state == Ownership::Writing {
                *state = Ownership::Detached(Instant::now() + DETACHED_TTL);
            }
        });
    }
}

impl TerminalDirectory {
    pub(crate) async fn register(
        &self,
        ctx: &TerminalContext<'_>,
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
        let (ownership, mut deadline) = watch::channel(Ownership::Writing);
        let entry = Entry {
            tenant: ctx.session.tenant.clone(),
            account: ctx.session.service_account.clone(),
            lease: lease.clone(),
            history: reader,
            ownership,
        };
        let opened = entry.stream(
            ctx,
            &id,
            None,
            Access::Writer {
                guard: Writer(entry.ownership.clone()),
            },
        );
        entries.insert(id.clone(), entry);
        let directory = Arc::downgrade(&self.0);
        let backend = ctx.backend.clone();
        let key = ctx.session.api_key.clone();
        tokio::spawn(async move {
            loop {
                let state = *deadline.borrow_and_update();
                let expiry = match state {
                    Ownership::Detached(at) => Some(at),
                    Ownership::Closing(at) => Some(at),
                    Ownership::Writing => None,
                };
                tokio::select! {
                    biased;
                    changed = deadline.changed() => if changed.is_err() { break },
                    () = tokio::time::sleep_until(expiry.unwrap_or_else(Instant::now)), if expiry.is_some() => {
                        if let Some(directory) = directory.upgrade() {
                            let mut entries = directory.lock().await;
                            if *deadline.borrow() != state {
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
            if !history.borrow().ended() && !matches!(*deadline.borrow(), Ownership::Closing(_)) {
                let close = backend.terminal(&key, &lease, id, TerminalOp::Close);
                let _ = tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, close).await;
            }
        });
        Ok(opened)
    }

    pub(crate) async fn attach(
        &self,
        ctx: &TerminalContext<'_>,
        id: &TerminalId,
        lease: &LeaseId,
        resume_from: Option<u64>,
        read_only: bool,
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
        entry.connect(ctx, id, resume_from, read_only)
    }
}

impl Entry {
    fn connect(
        &self,
        ctx: &TerminalContext<'_>,
        id: &TerminalId,
        resume_from: Option<u64>,
        read_only: bool,
    ) -> Result<OpenTerminal, TerminalError> {
        if self.history.borrow().ended() || ctx.session.is_expired().unwrap_or(true) {
            return Err(TerminalError::NotFound);
        }
        match *self.ownership.borrow() {
            Ownership::Writing if !read_only => return Err(TerminalError::IdInUse),
            Ownership::Closing(_) => return Err(TerminalError::NotFound),
            Ownership::Detached(at) if at <= Instant::now() => return Err(TerminalError::NotFound),
            _ => {}
        }
        if resume_from.is_some_and(|seq| seq >= self.history.borrow().next()) {
            return Err(TerminalError::InvalidRequest {
                reason: "terminal cursor is ahead of output".into(),
            });
        }
        let access = if read_only {
            Access::Viewer
        } else {
            self.ownership.send_replace(Ownership::Writing);
            Access::Writer {
                guard: Writer(self.ownership.clone()),
            }
        };
        Ok(self.stream(ctx, id, resume_from, access))
    }

    fn stream(
        &self,
        ctx: &TerminalContext<'_>,
        id: &TerminalId,
        resume_from: Option<u64>,
        access: Access,
    ) -> OpenTerminal {
        let stop = CancellationToken::new();
        let output = relay(
            self.history.clone(),
            id.as_str().to_owned(),
            resume_from,
            ctx.events.clone(),
            matches!(access, Access::Viewer),
            stop.clone(),
        );
        OpenTerminal {
            lease_id: self.lease.clone(),
            access,
            stop,
            output,
            close_state: TerminalCloseState::Open,
        }
    }
}

fn relay(
    mut history: watch::Receiver<TerminalHistory>,
    id: String,
    resume_from: Option<u64>,
    events: EventSender,
    viewer: bool,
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
                    // Expiry can stop the worker subscription before its exit arrives.
                    // Finish viewers only. Writers need a real exit to confirm close.
                    if viewer {
                        let exit = trogon_sandbox_contract::TerminalOutput::Exit {
                            seq: cursor,
                            exit_code: None,
                        };
                        if let Ok(frame) = serde_json::to_value(exit)
                            && events.send((id, frame)).await.is_ok()
                        {
                            let _ = done.send(());
                        }
                    }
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
mod tests;
