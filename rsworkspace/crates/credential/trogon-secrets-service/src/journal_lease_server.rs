//! Core NATS transport for managed provider journal leases in one platform
//! tenant and one boot-pinned journal store.

use std::{sync::Arc, time::Duration};

use async_nats::{Client, Message, Subscriber};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use futures::{StreamExt, stream::FuturesUnordered};
use nkeys::XKey;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::journal_generation::JournalGenerationError as RegistryError;
use trogon_key_custody::journal_generation::JournalGenerationRegistry;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};
use trogon_nats::DottedNatsToken;
use trogon_sealing::SealingUnits;
use trogonai_proto::sealing::v1::SealingLeaseRefusal as Refusal;

use crate::AdmissionLimit;
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::journal_generation_custody::JournalGenerationCustody;
use crate::journal_generation_custody::JournalGenerationCustodyError as CustodyError;
use crate::journal_lease_access::JournalLeaseOperation as Grant;
use crate::journal_lease_access::{JournalLeaseGrants, JournalLeaseScope, LiveJournalLease};
use crate::journal_lease_wire::{JournalLeaseOperation as Request, JournalLeaseWire, encode_refusal};

mod constants;

#[cfg(test)]
mod tests;

use constants::{CALL_LIMIT, queue};

#[derive(Debug, thiserror::Error)]
pub enum JournalLeaseServerError {
    #[error("Journal custody, registry, and lease permissions must belong to the same tenant and store")]
    Tenant,
    #[error("Journal lease wire descriptors are unavailable")]
    Descriptor,
    #[error("Journal lease service needs its private curve key")]
    Key,
    #[error("could not join the Journal lease queue")]
    Subscribe(#[from] async_nats::client::SubscribeError),
    #[error("could not confirm Journal lease subscription")]
    Flush(#[from] async_nats::client::FlushError),
    #[error("Journal lease subscription ended before shutdown")]
    SubscriptionEnded,
}

/// A ready subscription for one tenant and one boot-pinned journal store. The
/// deployment must restrict each publisher to its own subject and its own reply
/// inbox for that store.
///
/// Production callers must supply custody built with
/// [`JournalGenerationCustody::new`](crate::journal_generation_custody::JournalGenerationCustody::new),
/// which always requires a real [`trogon_key_custody::journal_invalidation::JournalInvalidationPublisher`].
pub struct JournalLeaseServer<K, M> {
    client: Client,
    subscription: Subscriber,
    issuer: JournalLeaseIssuer<K, M>,
    limit: AdmissionLimit,
}

struct JournalLeaseIssuer<K, M> {
    custody: JournalGenerationCustody<K, M>,
    registry: JournalGenerationRegistry,
    grants: Arc<JournalLeaseGrants>,
    wire: JournalLeaseWire,
    key: XKey,
}

impl<C, H, T, V, M> JournalLeaseServer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
{
    pub async fn bind(
        client: Client,
        custody: JournalGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
        registry: JournalGenerationRegistry,
        grants: Arc<JournalLeaseGrants>,
        key: XKey,
        limit: AdmissionLimit,
    ) -> Result<Self, JournalLeaseServerError> {
        let store = grants.store();
        if custody.tenant().as_str() != grants.tenant().as_str()
            || custody.journal() != store
            || registry.journal() != store
        {
            return Err(JournalLeaseServerError::Tenant);
        }
        // Fail before joining the queue if boot supplied a public-only key.
        key.seal(&[], &XKey::new()).map_err(|_| JournalLeaseServerError::Key)?;
        let wire = JournalLeaseWire::new(store).map_err(|_| JournalLeaseServerError::Descriptor)?;
        let subject = format!(
            "{}.sealing.v1.lease.service.*.{}.*",
            grants.tenant(),
            wire.store().as_str()
        );
        let issuer = JournalLeaseIssuer {
            custody,
            registry,
            grants,
            wire,
            key,
        };
        let subscription = client.queue_subscribe(subject, queue(store).to_owned()).await?;
        client.flush().await?;
        Ok(Self {
            client,
            subscription,
            issuer,
            limit,
        })
    }

    /// Closing the server drops every outstanding request. A debit whose
    /// acknowledgement was lost is never retried or returned to the budget.
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), JournalLeaseServerError> {
        let mut calls = FuturesUnordered::new();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                Some(_) = calls.next(), if !calls.is_empty() => {}
                request = self.subscription.next() => {
                    let request = request.ok_or(JournalLeaseServerError::SubscriptionEnded)?;
                    if calls.len() >= self.limit.get() {
                        // Dropping overload before dispatch avoids unbounded reply work.
                        continue;
                    }
                    calls.push(timeout(CALL_LIMIT, self.issuer.respond(&self.client, request)));
                }
            }
        }
    }
}

fn scoped_inbox(reply: &str, tenant: &str, principal: &str, store: JournalStore) -> bool {
    let suffix = match store {
        JournalStore::PrimaryCompletions => "journal-primary-lease",
        JournalStore::SenderRecoveries => "journal-sender-lease",
    };
    let prefix = format!("_INBOX.{tenant}.service.{principal}.{suffix}.");
    reply
        .strip_prefix(&prefix)
        .is_some_and(|suffix| DottedNatsToken::new(suffix).is_ok())
}

impl<C, H, T, V, M> JournalLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
{
    async fn respond(&self, client: &Client, message: Message) {
        let Some(reply) = message.reply else { return };
        let Ok(scope) = JournalLeaseScope::parse(message.subject.as_str()) else {
            return;
        };
        if scope.tenant() != self.grants.tenant()
            || scope.store() != self.grants.store()
            || !scoped_inbox(
                reply.as_str(),
                scope.tenant().as_str(),
                scope.principal().id().as_str(),
                scope.store(),
            )
        {
            return;
        }
        let deadline = std::time::Instant::now() + CALL_LIMIT;
        let Ok(lease) = self.grants.retain(&scope, deadline) else {
            if let Ok(payload) = encode_refusal(Refusal::NotGranted) {
                let _ = client.publish(reply, payload.into()).await;
            }
            return;
        };
        tokio::select! {
            biased;
            () = lease.withdrawn() => {}
            () = async {
                let payload = match self.issue(&lease, &message.payload).await {
                    Ok(bytes) => bytes,
                    Err(reason) => {
                        let Ok(bytes) = encode_refusal(reason) else { return };
                        bytes
                    }
                };
                if lease.require_live().is_ok() {
                    let _ = client.publish(reply, payload.into()).await;
                }
            } => {}
        }
    }

    async fn issue(&self, lease: &LiveJournalLease, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        let request = self
            .wire
            .decode_request(bytes, self.custody.series())
            .map_err(|_| Refusal::NotGranted)?;
        let revision = lease.issuer_invalidation_revision();
        let recipient = request.requester_xkey();
        let lifetime = grant_lifetime()?;
        lease.require_live().map_err(|_| Refusal::NotGranted)?;
        match (lease.scope().operation(), request.operation()) {
            (Grant::Seal, Request::Seal) => {
                let units = SealingUnits::new(1).map_err(|_| Refusal::NotGranted)?;
                let receipt = self
                    .custody
                    .lease_for_seal(&self.registry, units)
                    .await
                    .map_err(refusal)?;
                self.wire
                    .encode_seal_reply(&self.key, recipient, &receipt, lifetime, revision)
            }
            (Grant::Open, Request::Open { key_ref, wraps }) => {
                let receipt = self
                    .custody
                    .lease_for_open(&self.registry, key_ref, wraps)
                    .await
                    .map_err(refusal)?;
                self.wire
                    .encode_open_reply(&self.key, recipient, &receipt, lifetime, revision)
            }
            _ => return Err(Refusal::NotGranted),
        }
        .map_err(|_| Refusal::IntegrityFailure)
    }
}

// The holder counts from send time. This issuer unwraps afresh for each call,
// so its own 60 second bound always ends after the holder's deadline.
fn grant_lifetime() -> Result<Duration, Refusal> {
    let mut bytes = [0; 4];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Refusal::ProviderUnavailable)?;
    let jitter = (u64::from(u32::from_be_bytes(bytes)) * 6_001) >> 32;
    Ok(Duration::from_millis(54_000 + jitter))
}

fn refusal(error: CustodyError) -> Refusal {
    match error {
        CustodyError::Series | CustodyError::Units => Refusal::NotGranted,
        CustodyError::Denied | CustodyError::MandatoryKeyUseDenied => Refusal::KeyUseDenied,
        CustodyError::Invalid => Refusal::IntegrityFailure,
        CustodyError::Registry(RegistryError::Units) => Refusal::NotGranted,
        CustodyError::Registry(
            RegistryError::Missing
            | RegistryError::Tombstone
            | RegistryError::Configuration
            | RegistryError::StreamChanged
            | RegistryError::Series,
        ) => Refusal::SeriesNotReady,
        CustodyError::Registry(RegistryError::Corrupt | RegistryError::Wraps) => Refusal::IntegrityFailure,
        CustodyError::Registry(RegistryError::Custody(inner)) => inner
            .downcast::<CustodyError>()
            .map_or(Refusal::ProviderUnavailable, |error| refusal(*error)),
        CustodyError::Registry(_)
        | CustodyError::Unavailable
        | CustodyError::Prepare(_)
        | CustodyError::Open(_)
        | CustodyError::Invalidation(_) => Refusal::ProviderUnavailable,
    }
}
