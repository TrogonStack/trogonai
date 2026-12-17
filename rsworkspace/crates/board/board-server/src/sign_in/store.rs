use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use trogon_decider_nats::ensure_bucket;
use trogonai_proto::board::sign_in::state_v1::{BrowserSession, SignInTransaction};

use super::constants::{MAX_SESSION_LIFETIME, SESSIONS_BUCKET, TRANSACTION_LIFETIME, TRANSACTIONS_BUCKET};
use super::return_to::ReturnTo;
use super::secrets::{CodeVerifier, Nonce, OAuthState, SessionId};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sign-in store unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("system clock unavailable")]
    Clock,
    #[error("random source unavailable")]
    Random,
}

fn unavailable(error: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::Unavailable(Box::new(error))
}

pub(crate) fn now_ms() -> Result<u64, StoreError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| u64::try_from(now.as_millis()).ok())
        .ok_or(StoreError::Clock)
}

/// Refuses a bucket that already existed with a shorter retention than `lifetime`, which would drop records early.
fn require_retention(kv: &kv::Store, lifetime: Duration) -> anyhow::Result<()> {
    let max_age = kv.stream.cached_info().config.max_age;
    if !max_age.is_zero() && max_age < lifetime {
        anyhow::bail!(
            "bucket {} keeps records for {max_age:?}, shorter than the {lifetime:?} sign-in needs",
            kv.name
        );
    }
    Ok(())
}

/// True when direct gets may read from a follower that has not yet applied the latest write.
///
/// Sessions and sign-in transactions are revoked and consumed through a compare-and-delete on the last revision, and
/// read back right after. A replicated stream with direct gets enabled lets any replica answer those reads, so a
/// revoked session or a spent sign-in could still read as live for a moment on a different Board replica. Refusing
/// to start is explicit and costs nothing per request; forcing every read through the stream leader would instead
/// need a bypass of the shared bucket helper and a leader round trip on every request.
pub(crate) fn reads_may_be_stale(replicas: usize, allow_direct: bool) -> bool {
    replicas > 1 && allow_direct
}

/// Refuses a bucket whose direct reads could return a revoked session or a spent transaction as live.
fn require_consistent_reads(kv: &kv::Store) -> anyhow::Result<()> {
    let config = &kv.stream.cached_info().config;
    if reads_may_be_stale(config.num_replicas, config.allow_direct) {
        anyhow::bail!(
            "bucket {} has {} replicas with direct gets enabled, so a revoked sign-in record could still read as \
             live; recreate the bucket with a single replica or disable allow_direct on its stream",
            kv.name,
            config.num_replicas
        );
    }
    Ok(())
}

pub(crate) fn after(lifetime: Duration) -> Result<u64, StoreError> {
    let lifetime = u64::try_from(lifetime.as_millis()).map_err(|_| StoreError::Clock)?;
    now_ms()?.checked_add(lifetime).ok_or(StoreError::Clock)
}

/// The verified identity behind a browser session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    pub issuer: String,
    pub subject: String,
    pub caller_id: String,
    pub display_name: Option<String>,
    pub expires_at_ms: u64,
}

/// Browser sessions in a JetStream KV bucket, shared by every Board replica.
#[derive(Clone)]
pub struct BrowserSessions {
    kv: kv::Store,
    issuer: String,
    tenant: String,
}

impl BrowserSessions {
    pub async fn open(js: &jetstream::Context, issuer: &str, tenant: &str) -> anyhow::Result<Self> {
        let kv = ensure_bucket(
            js,
            kv::Config {
                bucket: SESSIONS_BUCKET.into(),
                history: 1,
                max_age: MAX_SESSION_LIFETIME,
                ..Default::default()
            },
        )
        .await?;
        require_retention(&kv, MAX_SESSION_LIFETIME)?;
        require_consistent_reads(&kv)?;
        Ok(Self {
            kv,
            issuer: issuer.to_owned(),
            tenant: tenant.to_owned(),
        })
    }

    /// Starts a session for an identity the callback has already verified.
    pub async fn create(&self, identity: &SessionIdentity) -> Result<SessionId, StoreError> {
        let id = SessionId::generate().map_err(|_| StoreError::Random)?;
        let record = BrowserSession {
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
            tenant: self.tenant.clone(),
            caller_id: identity.caller_id.clone(),
            display_name: identity.display_name.clone(),
            expires_at_ms: identity.expires_at_ms,
        };
        self.kv
            .create(id.storage_key(), record.encode_to_vec().into())
            .await
            .map_err(unavailable)?;
        Ok(id)
    }

    /// The live identity behind `id`, or `None` for an unknown, expired or foreign session.
    pub async fn resolve(&self, id: &SessionId) -> Result<Option<SessionIdentity>, StoreError> {
        let Some(bytes) = self.kv.get(id.storage_key()).await.map_err(unavailable)? else {
            return Ok(None);
        };
        let Ok(record) = BrowserSession::decode_from_slice(&bytes) else {
            tracing::warn!("discarding an undecodable browser session");
            return Ok(None);
        };
        if record.issuer != self.issuer || record.tenant != self.tenant {
            return Ok(None);
        }
        if record.expires_at_ms <= now_ms()? {
            let _ = self.revoke(id).await;
            return Ok(None);
        }
        Ok(Some(SessionIdentity {
            issuer: record.issuer,
            subject: record.subject,
            caller_id: record.caller_id,
            display_name: record.display_name,
            expires_at_ms: record.expires_at_ms,
        }))
    }

    pub(crate) async fn revoke(&self, id: &SessionId) -> Result<Revocation, StoreError> {
        let observed = self.observe(id).await?;
        self.revoke_observed(id, observed).await
    }

    /// What the store holds for `id` right now, to be handed to [`Self::revoke_observed`].
    pub(crate) async fn observe(&self, id: &SessionId) -> Result<Option<kv::Entry>, StoreError> {
        self.kv.entry(id.storage_key()).await.map_err(unavailable)
    }

    /// Ends the session `observed` showed. Split from [`Self::revoke`] so a caller that lost a race can be told so.
    pub(crate) async fn revoke_observed(
        &self,
        id: &SessionId,
        observed: Option<kv::Entry>,
    ) -> Result<Revocation, StoreError> {
        delete_live(&self.kv, &id.storage_key(), observed).await
    }
}

/// How a revocation found the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Revocation {
    /// This call ended a live session.
    Ended,
    /// There was no live session: unknown, expired or ended earlier.
    Absent,
    /// The session was live when read and another caller ended it before this one could.
    Raced,
}

/// Deletes `key` only while `entry` shows a value, so revoking an absent session leaves no tombstone behind.
async fn delete_live(kv: &kv::Store, key: &str, entry: Option<kv::Entry>) -> Result<Revocation, StoreError> {
    let Some(entry) = entry else {
        return Ok(Revocation::Absent);
    };
    if entry.operation != kv::Operation::Put {
        return Ok(Revocation::Absent);
    }
    match kv.delete_expect_revision(key, Some(entry.revision)).await {
        Ok(()) => Ok(Revocation::Ended),
        // Keys are digests of random ids and never reused, so a changed revision means another caller ended it.
        Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Ok(Revocation::Raced),
        Err(error) => Err(unavailable(error)),
    }
}

/// A sign-in that has left for the IdP and not come back yet.
#[derive(Debug, Clone)]
pub(crate) struct PendingSignIn {
    pub(crate) binding_digest: Vec<u8>,
    pub(crate) verifier: CodeVerifier,
    pub(crate) nonce: Nonce,
    pub(crate) return_to: ReturnTo,
    pub(crate) expires_at_ms: u64,
}

#[derive(Clone)]
pub(crate) struct Transactions {
    kv: kv::Store,
}

impl Transactions {
    pub(crate) async fn open(js: &jetstream::Context) -> anyhow::Result<Self> {
        let kv = ensure_bucket(
            js,
            kv::Config {
                bucket: TRANSACTIONS_BUCKET.into(),
                history: 1,
                max_age: TRANSACTION_LIFETIME,
                ..Default::default()
            },
        )
        .await?;
        require_retention(&kv, TRANSACTION_LIFETIME)?;
        require_consistent_reads(&kv)?;
        Ok(Self { kv })
    }

    pub(crate) async fn begin(&self, state: &OAuthState, pending: &PendingSignIn) -> Result<(), StoreError> {
        let record = SignInTransaction {
            browser_binding_digest: pending.binding_digest.clone(),
            code_verifier: pending.verifier.expose().to_owned(),
            nonce: pending.nonce.expose().to_owned(),
            return_to: pending.return_to.as_str().to_owned(),
            expires_at_ms: pending.expires_at_ms,
        };
        self.kv
            .create(state.storage_key(), record.encode_to_vec().into())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Consumes the transaction for `state`. Only the first caller gets it, so a replayed state finds nothing.
    pub(crate) async fn take(&self, state: &OAuthState) -> Result<Option<PendingSignIn>, StoreError> {
        let key = state.storage_key();
        let Some(entry) = self.kv.entry(key.as_str()).await.map_err(unavailable)? else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Ok(None);
        }
        match self.kv.delete_expect_revision(&key, Some(entry.revision)).await {
            Ok(()) => {}
            // Another callback took this state first.
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => return Ok(None),
            Err(error) => return Err(unavailable(error)),
        }
        let Ok(record) = SignInTransaction::decode_from_slice(&entry.value) else {
            return Ok(None);
        };
        let (Some(verifier), Some(nonce)) = (CodeVerifier::parse(&record.code_verifier), Nonce::parse(&record.nonce))
        else {
            return Ok(None);
        };
        if record.expires_at_ms <= now_ms()? {
            return Ok(None);
        }
        Ok(Some(PendingSignIn {
            binding_digest: record.browser_binding_digest,
            verifier,
            nonce,
            return_to: ReturnTo::parse_or_default(Some(&record.return_to)),
            expires_at_ms: record.expires_at_ms,
        }))
    }
}
