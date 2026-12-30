//! Write-once sealed commands for a pending generation. Only an authorized
//! Session append establishes a completed turn.

mod constants;
mod retained;
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod sender_recovery;
mod shared;

pub use constants::SENDER_RECOVERY_STREAM;
pub use retained::{
    DEFAULT_MAX_PREFIX_SCAN as JOURNAL_DEFAULT_MAX_PREFIX_SCAN, OldestRetainedJournalGeneration,
    OldestRetainedJournalGenerationError, OldestRetainedJournalGenerationReader, oldest_retained_journal_generation,
    primary_completion_series, sender_recovery_series,
};
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use sender_recovery::{SenderRecoveryJournal, sender_recovery_subjects};

use async_nats::jetstream::Context;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::EventId;
use trogon_sealing::{LeaseForOpen, LeaseForSeal};
use trogon_session_store::{MAX_SESSION_FACT_PLAINTEXT_BYTES, SessionError, SessionKey};
use uuid::Uuid;
use zeroize::Zeroizing;

use self::shared::{JournalProfile, WriteOnceJournal};
use super::constants::{
    COMPLETION_FILTER_SUFFIX as FILTER_SUFFIX, COMPLETION_KIND as KIND, PRIMARY_COMPLETIONS_STREAM,
};
use super::{GrantError, TenantAccount};

/// JetStream requires a literal first token on acknowledged streams.
pub fn primary_completion_subjects(tenant: &TenantAccount) -> String {
    format!("{tenant}{FILTER_SUFFIX}")
}

/// A separate protected stream for encrypted completion commands. Its key
/// authority must remain available across host replacements.
pub struct PrimaryCompletionJournal {
    inner: WriteOnceJournal,
}

pub(super) struct Scope {
    pub key: SessionKey,
    pub invocation: Uuid,
    pub event: EventId,
}

impl PrimaryCompletionJournal {
    /// Bind to an existing stream. Never replace lost history during startup.
    pub async fn open(
        context: &Context,
        tenant: TenantAccount,
        authority: std::sync::Arc<impl LeaseForSeal + LeaseForOpen>,
    ) -> Result<Self, GrantError> {
        Ok(Self {
            inner: WriteOnceJournal::open(
                context,
                tenant,
                JournalProfile {
                    stream: PRIMARY_COMPLETIONS_STREAM,
                    kind: KIND,
                    suffix: FILTER_SUFFIX,
                    max_plaintext: MAX_SESSION_FACT_PLAINTEXT_BYTES,
                },
                authority,
            )
            .await?,
        })
    }

    pub(super) fn belongs_to(&self, tenant: &TenantAccount) -> bool {
        self.inner.belongs_to(tenant)
    }

    pub(super) async fn current(&self) -> Result<(), SessionError> {
        self.inner.current().await
    }

    fn subject(&self, scope: &Scope) -> String {
        let session = hex::encode(Sha256::digest(scope.key.subject().as_bytes()));
        format!(
            "{}.model_access.v1.primary_completion.{session}.{}",
            self.inner.tenant, scope.invocation
        )
    }

    pub(super) async fn read(&self, scope: &Scope) -> Result<Option<Zeroizing<Vec<u8>>>, SessionError> {
        let subject = self.subject(scope);
        let message_id = scope.event.to_string();
        self.inner.read(&subject, &message_id).await
    }

    pub(super) async fn stage(&self, scope: &Scope, command: &[u8]) -> Result<(), SessionError> {
        let subject = self.subject(scope);
        let message_id = scope.event.to_string();
        self.inner.stage(&subject, &message_id, command).await
    }
}
