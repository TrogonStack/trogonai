use std::time::Duration;

use async_nats::jetstream::kv;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use trogon_sandbox_contract::{LeaseId, ServiceAccountId, TenantId, TerminalError, TerminalId};

use crate::SessionRecord;
use crate::constants::DETACHED_TTL;
use crate::session_record::now_secs;

pub(crate) const RENEW: Duration = Duration::from_secs(2);
const HOLD: Duration = Duration::from_secs(8);

#[derive(Serialize, Deserialize)]
struct Binding {
    session_hash: String,
    tenant: TenantId,
    account: ServiceAccountId,
    lease: LeaseId,
    held_until: u64,
    expires_at: u64,
}

/// Only the owner of the current revision may renew, relinquish or retire the terminal.
pub(super) struct Claim {
    store: kv::Store,
    key: String,
    revision: u64,
    binding: Binding,
}

fn now() -> Result<u64, TerminalError> {
    now_secs().map_err(|_| TerminalError::NotFound)
}

impl Claim {
    pub async fn create(
        store: kv::Store,
        session: &SessionRecord,
        session_hash: &str,
        lease: &LeaseId,
        id: &TerminalId,
    ) -> Result<Self, TerminalError> {
        let now = now()?;
        let binding = Binding {
            session_hash: session_hash.to_owned(),
            tenant: session.tenant.clone(),
            account: session.service_account.clone(),
            lease: lease.clone(),
            held_until: now + HOLD.as_secs(),
            expires_at: now + DETACHED_TTL.as_secs(),
        };
        let key = id.to_string();
        let bytes = serde_json::to_vec(&binding).map_err(|_| TerminalError::NotFound)?;
        let revision = store
            .create(&key, bytes.into())
            .await
            .map_err(|_| TerminalError::IdInUse)?;
        Ok(Self {
            store,
            key,
            revision,
            binding,
        })
    }

    pub async fn acquire(
        store: kv::Store,
        session: &SessionRecord,
        lease: &LeaseId,
        id: &TerminalId,
    ) -> Result<Self, TerminalError> {
        let key = id.to_string();
        let entry = store
            .entry(&key)
            .await
            .map_err(|_| TerminalError::NotFound)?
            .ok_or(TerminalError::NotFound)?;
        let binding: Binding = serde_json::from_slice(&entry.value).map_err(|_| TerminalError::NotFound)?;
        let now = now()?;
        if binding.tenant != session.tenant
            || binding.account != session.service_account
            || binding.lease != *lease
            || binding.expires_at <= now
        {
            return Err(TerminalError::NotFound);
        }
        if binding.held_until > now {
            return Err(TerminalError::IdInUse);
        }
        let mut claim = Self {
            store,
            key,
            revision: entry.revision,
            binding,
        };
        claim.binding.held_until = now + HOLD.as_secs();
        claim.save().await?;
        Ok(claim)
    }

    async fn save(&mut self) -> Result<(), TerminalError> {
        let bytes = serde_json::to_vec(&self.binding).map_err(|_| TerminalError::NotFound)?;
        self.revision = self
            .store
            .update(&self.key, bytes.into(), self.revision)
            .await
            .map_err(|_| TerminalError::IdInUse)?;
        Ok(())
    }

    pub fn expiry(&self) -> Result<Instant, TerminalError> {
        let remaining = self.binding.expires_at.saturating_sub(now()?);
        if remaining == 0 {
            return Err(TerminalError::NotFound);
        }
        Ok(Instant::now() + Duration::from_secs(remaining).min(DETACHED_TTL))
    }

    pub fn authenticated(&mut self, session_hash: &str) {
        self.binding.session_hash = session_hash.to_owned();
    }

    pub fn held_until(&self) -> u64 {
        self.binding.held_until
    }

    pub async fn renew(&mut self, detached: Option<Instant>) -> Result<(), TerminalError> {
        let now = now()?;
        self.binding.held_until = now + HOLD.as_secs();
        self.binding.expires_at = now
            + detached
                .map_or(DETACHED_TTL, |at| at.saturating_duration_since(Instant::now()))
                .as_secs();
        self.save().await
    }

    pub async fn release(mut self) {
        self.binding.held_until = 0;
        let _ = self.save().await;
    }

    pub async fn retire(self) -> bool {
        self.store
            .delete_expect_revision(&self.key, Some(self.revision))
            .await
            .is_ok()
    }
}

/// An abrupt stop loses the in-process detach timer. A surviving or restarted gateway
/// may close an abandoned PTY only after retiring its unchanged, expired revision.
pub(crate) fn reap_abandoned(state: &crate::AppState, stop: tokio_util::sync::CancellationToken) {
    use futures::StreamExt;
    let Some(store) = state.sessions.terminal_bucket() else {
        return;
    };
    let backend = state.backend.clone();
    let sessions = state.sessions.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let sweep = async {
            loop {
                interval.tick().await;
                let Ok(keys) = store.keys().await else { continue };
                keys.for_each_concurrent(16, |key| async {
                    let Ok(key) = key else { return };
                    let Ok(Some(entry)) = store.entry(key.clone()).await else {
                        return;
                    };
                    let Ok(binding) = serde_json::from_slice::<Binding>(&entry.value) else {
                        return;
                    };
                    let Ok(now) = now() else { return };
                    if now < binding.expires_at || now < binding.held_until {
                        return;
                    }
                    let Ok(id) = TerminalId::new(&key) else { return };
                    let Ok(Some(session)) = sessions.lookup(&binding.session_hash).await else {
                        return;
                    };
                    if session.tenant != binding.tenant
                        || session.service_account != binding.account
                        || session.is_expired().unwrap_or(true)
                    {
                        return;
                    }
                    if store.delete_expect_revision(&key, Some(entry.revision)).await.is_err() {
                        return;
                    }
                    let close = backend.terminal(
                        &session.api_key,
                        &binding.lease,
                        id,
                        trogon_sandbox_contract::TerminalOp::Close,
                    );
                    let _ = tokio::time::timeout(crate::constants::TERMINAL_CLEANUP_TIMEOUT, close).await;
                })
                .await;
            }
        };
        tokio::select! { () = stop.cancelled() => {}, () = sweep => {} }
    });
}
