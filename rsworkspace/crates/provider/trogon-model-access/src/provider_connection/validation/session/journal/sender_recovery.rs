//! Write-once sealed sender recovery coordinates for one Ready attempt.

use async_nats::jetstream::Context;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::CommandId;
use trogon_sealing::{LeaseForOpen, LeaseForSeal};
use trogon_session_store::{SessionError, SessionKey};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::super::{GrantError, TenantAccount};
use super::shared::{JournalProfile, WriteOnceJournal};

use super::constants::{FILTER_SUFFIX, KIND, MAX_PLAINTEXT_BYTES, MESSAGE_DOMAIN, SENDER_RECOVERY_STREAM};

/// JetStream requires a literal first token on acknowledged streams.
pub fn sender_recovery_subjects(tenant: &TenantAccount) -> String {
    format!("{tenant}{FILTER_SUFFIX}")
}

/// A separate protected stream for sealed sender recovery records. Its key
/// authority must remain available across host and connector replacements.
pub struct SenderRecoveryJournal {
    inner: WriteOnceJournal,
}

impl SenderRecoveryJournal {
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
                    stream: SENDER_RECOVERY_STREAM,
                    kind: KIND,
                    suffix: FILTER_SUFFIX,
                    max_plaintext: MAX_PLAINTEXT_BYTES,
                },
                authority,
            )
            .await?,
        })
    }

    pub(in crate::provider_connection) fn belongs_to(&self, tenant: &TenantAccount) -> bool {
        self.inner.belongs_to(tenant)
    }

    fn location(&self, key: &SessionKey, attempt: &str) -> Result<(String, String), SessionError> {
        if attempt.is_empty() {
            return Err(SessionError::InvalidKey);
        }
        let attempt = hex::encode(Sha256::digest(attempt.as_bytes()));
        let session = hex::encode(Sha256::digest(key.subject().as_bytes()));
        let subject = format!(
            "{}.model_access.v1.sender_recovery.{session}.{attempt}",
            self.inner.tenant
        );
        let namespace = Uuid::new_v5(&Uuid::NAMESPACE_URL, MESSAGE_DOMAIN);
        let event = CommandId::derive(&namespace, subject.as_bytes()).event_id(0);
        Ok((subject, event.to_string()))
    }

    pub(in crate::provider_connection) async fn read(
        &self,
        key: &SessionKey,
        attempt: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, SessionError> {
        let (subject, message_id) = self.location(key, attempt)?;
        self.inner.read(&subject, &message_id).await
    }

    pub(in crate::provider_connection) async fn stage(
        &self,
        key: &SessionKey,
        attempt: &str,
        bytes: &[u8],
    ) -> Result<(), SessionError> {
        let (subject, message_id) = self.location(key, attempt)?;
        self.inner.stage(&subject, &message_id, bytes).await
    }
}
