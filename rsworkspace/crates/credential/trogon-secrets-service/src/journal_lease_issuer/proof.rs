//! Keep proof and serving in one task so dropping the issuer stops both.
use super::{JournalIssuerError, PROOF_TIMEOUT};
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::journal_generation_custody::JournalGenerationCustody;
use trogon_key_custody::journal_generation::{
    JournalGeneration, JournalGenerationCustody as CustodyPort, JournalGenerationRegistry,
};
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};

use trogon_key_custody::journal_generation::RetainedJournalHistory;

pub(super) async fn prove<C, H, T, V, M, R>(
    custody: &JournalGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
    history: &R,
    registry: &JournalGenerationRegistry,
    pinned: &JournalGeneration,
) -> Result<(), JournalIssuerError>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
    R: RetainedJournalHistory,
{
    tokio::time::timeout(PROOF_TIMEOUT, async {
        if history.series() != custody.series() {
            return Err(JournalIssuerError::Scope);
        }
        let oldest = history
            .oldest_retained()
            .await
            .map_err(|err| JournalIssuerError::Backend(Box::new(err)))?;
        if let Some((reference, wraps)) = oldest {
            if reference.series_id() != custody.series()
                || reference.generation().get() > pinned.key_ref().generation().get()
            {
                return Err(JournalIssuerError::Scope);
            }
            if &reference != pinned.key_ref() {
                drop(custody.lease_for_open(registry, &reference, &wraps).await?);
            } else if &wraps != pinned.wraps() {
                return Err(JournalIssuerError::Withdrawn);
            }
        }
        CustodyPort::verify(custody, pinned.key_ref(), pinned.wraps()).await?;
        let current = registry.current(custody.series()).await?;
        if current.key_ref() != pinned.key_ref() || current.wraps() != pinned.wraps() {
            return Err(JournalIssuerError::Withdrawn);
        }
        Ok(())
    })
    .await
    .map_err(|_| JournalIssuerError::Timeout)?
}
