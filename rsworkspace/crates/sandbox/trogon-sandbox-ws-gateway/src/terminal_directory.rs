use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    LeaseId, ServiceAccountId, TenantId, TerminalError, TerminalId, TerminalOp, TerminalResponse,
};

use crate::constants::{DETACHED_TTL, MAX_PERSISTENT, TERMINAL_CLAIM_RENEW_INTERVAL, TERMINAL_CLEANUP_TIMEOUT};
use crate::terminal_claim::Claim;
use crate::terminal_close_state::TerminalCloseState;
use crate::terminal_history::TerminalHistory;
use crate::{DispatchError, EventSender, SandboxBackend, SessionRecord, TerminalSubscription};

pub(crate) struct TerminalContext<'a> {
    pub store: Option<async_nats::jetstream::kv::Store>,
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
pub(crate) struct TerminalDirectory {
    entries: Arc<Mutex<HashMap<TerminalId, Entry>>>,
    session_hash: String,
}

struct Entry {
    tenant: TenantId,
    account: ServiceAccountId,
    lease: LeaseId,
    history: watch::Receiver<TerminalHistory>,
    ownership: watch::Sender<Ownership>,
    held_until: Arc<AtomicU64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ownership {
    Writing,
    Detached(Instant),
    Closing(Instant),
}

struct Source {
    incoming: mpsc::Receiver<(String, serde_json::Value)>,
    stop: CancellationToken,
    claim: Option<Claim>,
    resume_from: Option<u64>,
    read_only: bool,
}

pub(crate) struct Writer(watch::Sender<Ownership>, Arc<AtomicU64>);

impl Writer {
    pub(crate) fn valid(&self) -> bool {
        !self.0.is_closed() && crate::session_record::now_secs().is_ok_and(|now| now < self.1.load(Ordering::Acquire))
    }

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
    pub(crate) fn for_session(mut self, hash: String) -> Self {
        self.session_hash = hash;
        self
    }

    pub(crate) async fn register(
        &self,
        ctx: &TerminalContext<'_>,
        id: TerminalId,
        lease: LeaseId,
        incoming: mpsc::Receiver<(String, serde_json::Value)>,
        stop: CancellationToken,
    ) -> Result<OpenTerminal, TerminalError> {
        let claim = match ctx.store.clone() {
            Some(store) => Some(Claim::create(store, ctx.session, &self.session_hash, &lease, &id).await?),
            None => None,
        };
        self.install(
            ctx,
            id,
            lease,
            Source {
                incoming,
                stop,
                claim,
                resume_from: None,
                read_only: false,
            },
        )
        .await
    }

    async fn install(
        &self,
        ctx: &TerminalContext<'_>,
        id: TerminalId,
        lease: LeaseId,
        source: Source,
    ) -> Result<OpenTerminal, TerminalError> {
        let Source {
            mut incoming,
            stop,
            mut claim,
            resume_from,
            read_only,
        } = source;
        let mut entries = self.entries.lock().await;
        if entries.contains_key(&id) {
            return Err(TerminalError::IdInUse);
        }
        if entries.len() >= MAX_PERSISTENT {
            return Err(TerminalError::TooManyTerminals {
                max: MAX_PERSISTENT as u32,
            });
        }
        let (history, reader) = watch::channel(TerminalHistory::recovered(resume_from));
        let expires = claim
            .as_ref()
            .map(Claim::expiry)
            .transpose()?
            .unwrap_or_else(|| Instant::now() + DETACHED_TTL);
        let held_until = Arc::new(AtomicU64::new(claim.as_ref().map_or(u64::MAX, Claim::held_until)));
        let (ownership, mut deadline) = watch::channel(Ownership::Detached(expires));
        let entry = Entry {
            tenant: ctx.session.tenant.clone(),
            account: ctx.session.service_account.clone(),
            lease: lease.clone(),
            history: reader,
            ownership,
            held_until: held_until.clone(),
        };
        let opened = entry.connect(ctx, &id, resume_from, read_only)?;
        entries.insert(id.clone(), entry);
        let directory = Arc::downgrade(&self.entries);
        let backend = ctx.backend.clone();
        let key = ctx.session.api_key.clone();
        tokio::spawn(async move {
            let mut renew = tokio::time::interval(TERMINAL_CLAIM_RENEW_INTERVAL);
            renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let state = *deadline.borrow_and_update();
                let expiry = match state {
                    Ownership::Detached(at) => Some(at),
                    Ownership::Closing(at) => Some(at),
                    Ownership::Writing => None,
                };
                tokio::select! {
                    biased;
                    changed = deadline.changed() => {
                        if changed.is_err() {
                            stop.cancel();
                            if let Some(claim) = claim {
                                claim.release().await;
                                return;
                            }
                            break;
                        }
                        renew.reset_immediately();
                    },
                    _ = renew.tick(), if claim.is_some() => {
                        if let Some(current) = claim.as_mut() {
                            let renewal =
                                tokio::time::timeout(TERMINAL_CLAIM_RENEW_INTERVAL, current.renew(expiry)).await;
                            if !matches!(renewal, Ok(Ok(()))) {
                                held_until.store(0, Ordering::Release);
                                stop.cancel();
                                if let Some(directory) = directory.upgrade() {
                                    directory.lock().await.remove(&id);
                                }
                                return;
                            }
                            held_until.store(current.held_until(), Ordering::Release);
                        }
                    },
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
            if let Some(claim) = claim
                && !claim.retire().await
            {
                return;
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
    ) -> Result<OpenTerminal, DispatchError> {
        if ctx.session.is_expired().unwrap_or(true) {
            return Err(TerminalError::NotFound.into());
        }
        {
            let entries = self.entries.lock().await;
            if let Some(entry) = entries.get(id) {
                if entry.lease != *lease
                    || entry.tenant != ctx.session.tenant
                    || entry.account != ctx.session.service_account
                {
                    return Err(TerminalError::NotFound.into());
                }
                return Ok(entry.connect(ctx, id, resume_from, read_only)?);
            }
            if entries.len() >= MAX_PERSISTENT {
                return Err(TerminalError::TooManyTerminals {
                    max: MAX_PERSISTENT as u32,
                }
                .into());
            }
        }
        let store = ctx.store.clone().ok_or(TerminalError::NotFound)?;
        let mut claim = Claim::acquire(store, ctx.session, lease, id).await?;
        let stop = CancellationToken::new();
        let cancel = stop.clone().drop_guard();
        let (events, incoming) = mpsc::channel(crate::constants::OUTBOUND_QUEUE_CAPACITY);
        let result = async {
            let _output = ctx.backend.subscribe_terminal(id.clone(), events, stop.clone()).await?;
            let response = ctx
                .backend
                .terminal(
                    &ctx.session.api_key,
                    lease,
                    id.clone(),
                    TerminalOp::Attach { resume_from },
                )
                .await?;
            match response {
                TerminalResponse::Opened { terminal_id } if terminal_id == *id => Ok(()),
                TerminalResponse::Failed(error) => Err(DispatchError::from(error)),
                TerminalResponse::Unsupported => Err(DispatchError::TerminalUnsupported),
                TerminalResponse::Denied(error) => Err(trogon_sandbox_client::ClientError::Denied(error).into()),
                _ => Err(TerminalError::NotFound.into()),
            }
        };
        let result = tokio::time::timeout(TERMINAL_CLEANUP_TIMEOUT, result)
            .await
            .unwrap_or_else(|_| Err(trogon_sandbox_client::ClientError::Timeout(TERMINAL_CLEANUP_TIMEOUT).into()));
        if let Err(error) = result {
            if matches!(
                error,
                DispatchError::Terminal(TerminalError::NotFound | TerminalError::Exited)
            ) {
                claim.retire().await;
            } else {
                claim.release().await;
            }
            return Err(error);
        }
        claim.authenticated(&self.session_hash);
        let terminal = self
            .install(
                ctx,
                id.clone(),
                lease.clone(),
                Source {
                    incoming,
                    stop,
                    claim: Some(claim),
                    resume_from,
                    read_only,
                },
            )
            .await?;
        cancel.disarm();
        Ok(terminal)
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
        if crate::session_record::now_secs().unwrap_or(u64::MAX) >= self.held_until.load(Ordering::Acquire)
            || self.history.borrow().ended()
            || ctx.session.is_expired().unwrap_or(true)
        {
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
                guard: Writer(self.ownership.clone(), self.held_until.clone()),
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
    let mut reset_seen = None;
    let (done, completion) = oneshot::channel();
    tokio::spawn(async move {
        let forward = async {
            loop {
                let batch = history.borrow_and_update().read(&mut cursor, &mut reset_seen);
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
