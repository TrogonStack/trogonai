use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use bytes::Bytes;
use trogon_decider_nats::ensure_bucket;
use trogonai_proto::board::sign_in::state_v1::{BrowserSession, SignInTransaction};

use super::constants::{
    MAX_SESSION_LIFETIME, REPLACED_KEY_PREFIX, SESSIONS_BUCKET, TRANSACTION_LIFETIME, TRANSACTIONS_BUCKET,
};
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

    /// Retires `previous`, the session a browser presented at sign-in, in favour of a successor the caller has just
    /// created, and says whether the caller may hand that successor out.
    ///
    /// Several callbacks may present the same `previous` (one per tab). Exactly one may replace it, or the others
    /// would each hand out a successor while the earlier ones stay live with no cookie pointing at them. A
    /// `previous` that is no longer live is not enough to tell, since sign-in leaves the cookie of a logged-out
    /// session in place, so the winner leaves a create-only marker under a key derived from `previous`.
    ///
    /// The marker is written before `previous` is revoked, which covers every interleaving of two callbacks A and
    /// B. If both see `previous` live, both race to create the marker and only one succeeds; the loser is refused.
    /// If B sees `previous` dead, A has already revoked it, so A's marker, written earlier, is visible to B and B is
    /// refused; the only other reasons `previous` is dead are a logout, an expiry or a garbage cookie, none of which
    /// leave a marker, and then B proceeds. A caller never revokes any session but `previous`, so presenting
    /// someone else's id gains nothing beyond what holding that session already allows.
    ///
    /// Only a `previous` that is live gets a marker, and callers reach this only after a callback has been
    /// authenticated by the IdP, so unauthenticated traffic cannot write markers. Markers live in the sessions
    /// bucket and expire with its `max_age` like the sessions themselves.
    pub(crate) async fn replace(&self, previous: &SessionId) -> Result<Replacement, StoreError> {
        self.replace_with(previous, |observed| self.revoke_observed(previous, observed))
            .await
    }

    /// [`Self::replace`] with the revocation of `previous` supplied by the caller, so a failed revocation can be
    /// exercised.
    pub(crate) async fn replace_with<F, Fut>(&self, previous: &SessionId, revoke: F) -> Result<Replacement, StoreError>
    where
        F: FnOnce(Option<kv::Entry>) -> Fut,
        Fut: Future<Output = Result<Revocation, StoreError>>,
    {
        let observed = self.observe(previous).await?;
        if !observed
            .as_ref()
            .is_some_and(|entry| entry.operation == kv::Operation::Put)
        {
            if self.is_replaced(previous).await? {
                return Ok(Replacement::AlreadyReplaced);
            }
            return Ok(Replacement::Proceed);
        }
        let marker = match self.kv.create(replaced_key(previous), Bytes::new()).await {
            Ok(revision) => revision,
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                return Ok(Replacement::AlreadyReplaced);
            }
            Err(error) => return Err(unavailable(error)),
        };
        let revocation = match revoke(observed).await {
            Ok(revocation) => revocation,
            Err(error) => {
                // No successor is handed out, so the marker must not refuse the next sign-in with this cookie. If
                // the revocation applied despite the error, `previous` is gone with no successor issued, and a later
                // sign-in may proceed just the same.
                if let Err(release) = self
                    .kv
                    .purge_expect_revision(replaced_key(previous), Some(marker))
                    .await
                {
                    tracing::warn!(
                        error = %release,
                        "could not release a sign-in replacement marker; sign-ins presenting that session are \
                         refused until it expires"
                    );
                }
                return Err(error);
            }
        };
        match revocation {
            Revocation::Ended | Revocation::Absent => Ok(Replacement::Proceed),
            Revocation::Raced => {
                // Holding the marker means no other sign-in replaced `previous`, so a logout or an expiry ended it.
                // Release the marker so retrying with the same cookie is not refused for the bucket's whole
                // retention; if that fails the retry is refused until the marker expires.
                let _ = self.kv.purge(replaced_key(previous)).await;
                Ok(Replacement::Raced)
            }
        }
    }

    /// Whether a sign-in has already replaced `previous`.
    pub(crate) async fn is_replaced(&self, previous: &SessionId) -> Result<bool, StoreError> {
        let entry = self.kv.entry(replaced_key(previous)).await.map_err(unavailable)?;
        Ok(entry.is_some_and(|entry| entry.operation == kv::Operation::Put))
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

fn replaced_key(previous: &SessionId) -> String {
    format!("{REPLACED_KEY_PREFIX}{}", previous.storage_key())
}

/// What replacing the session a browser presented at sign-in came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Replacement {
    /// The caller is the one sign-in that replaced it, or there was nothing to replace.
    Proceed,
    /// Another sign-in already replaced it, so this one's successor would displace that one's.
    AlreadyReplaced,
    /// It was live when read and ended by someone else before this sign-in could end it.
    Raced,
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
