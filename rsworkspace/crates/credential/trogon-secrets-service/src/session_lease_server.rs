//! Core NATS transport for Session event leases in one platform tenant scope.

use std::{sync::Arc, time::Duration};

use async_nats::{Client, Message, Subscriber};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use futures::{StreamExt, stream::FuturesUnordered};
use nkeys::XKey;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::session_generation::SessionGenerationError as RegistryError;
use trogon_key_custody::session_generation::SessionGenerationRegistry;
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};
use trogon_nats::DottedNatsToken;
use trogon_sealing::SealingUnits;
use trogonai_proto::sealing::v1::SealingLeaseRefusal as Refusal;

use crate::AdmissionLimit;
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::session_generation_custody::SessionGenerationCustody;
use crate::session_generation_custody::SessionGenerationCustodyError as CustodyError;
use crate::session_lease_access::SessionLeaseOperation as Grant;
use crate::session_lease_access::{LiveSessionLease, SessionLeaseGrants, SessionLeaseScope};
use crate::session_lease_wire::{SessionLeaseOperation as Request, SessionLeaseWire, encode_refusal};

#[cfg(test)]
mod tests;

const CALL_LIMIT: Duration = Duration::from_secs(5);
const QUEUE: &str = "session-event-leases";

#[derive(Debug, thiserror::Error)]
pub enum SessionLeaseServerError {
    #[error("Session custody and lease permissions must belong to the same tenant")]
    Tenant,
    #[error("Session lease wire descriptors are unavailable")]
    Descriptor,
    #[error("Session lease service needs its private curve key")]
    Key,
    #[error("could not join the Session lease queue")]
    Subscribe(#[from] async_nats::client::SubscribeError),
    #[error("could not confirm Session lease subscription")]
    Flush(#[from] async_nats::client::FlushError),
    #[error("Session lease subscription ended before shutdown")]
    SubscriptionEnded,
}

/// A ready subscription for one tenant. The deployment must restrict each
/// publisher to its own subject and its own reply inbox.
///
/// Production callers must supply custody built with
/// [`SessionGenerationCustody::new`](crate::session_generation_custody::SessionGenerationCustody::new),
/// which always requires a real [`crate::SessionInvalidationPublisher`].
pub struct SessionLeaseServer<K, M> {
    client: Client,
    subscription: Subscriber,
    issuer: SessionLeaseIssuer<K, M>,
    limit: AdmissionLimit,
}

struct SessionLeaseIssuer<K, M> {
    custody: SessionGenerationCustody<K, M>,
    registry: SessionGenerationRegistry,
    grants: Arc<SessionLeaseGrants>,
    wire: SessionLeaseWire,
    key: XKey,
}

impl<C, H, T, V, M> SessionLeaseServer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
{
    pub async fn bind(
        client: Client,
        custody: SessionGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
        registry: SessionGenerationRegistry,
        grants: Arc<SessionLeaseGrants>,
        key: XKey,
        limit: AdmissionLimit,
    ) -> Result<Self, SessionLeaseServerError> {
        if custody.tenant().as_str() != grants.tenant().as_str() {
            return Err(SessionLeaseServerError::Tenant);
        }
        // Fail before joining the queue if boot supplied a public-only key.
        key.seal(&[], &XKey::new()).map_err(|_| SessionLeaseServerError::Key)?;
        let wire = SessionLeaseWire::new().map_err(|_| SessionLeaseServerError::Descriptor)?;
        let subject = format!("{}.sealing.v1.lease.service.*.SESSION_EVENTS.*", grants.tenant());
        let issuer = SessionLeaseIssuer {
            custody,
            registry,
            grants,
            wire,
            key,
        };
        let subscription = client.queue_subscribe(subject, QUEUE.to_owned()).await?;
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
    pub async fn run(mut self, shutdown: CancellationToken) -> Result<(), SessionLeaseServerError> {
        let mut calls = FuturesUnordered::new();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                Some(_) = calls.next(), if !calls.is_empty() => {}
                request = self.subscription.next() => {
                    let request = request.ok_or(SessionLeaseServerError::SubscriptionEnded)?;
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

fn scoped_inbox(reply: &str, tenant: &str, principal: &str) -> bool {
    let prefix = format!("_INBOX.{tenant}.service.{principal}.session-lease.");
    reply
        .strip_prefix(&prefix)
        .is_some_and(|suffix| DottedNatsToken::new(suffix).is_ok())
}

impl<C, H, T, V, M> SessionLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
{
    async fn respond(&self, client: &Client, message: Message) {
        let Some(reply) = message.reply else { return };
        let Ok(scope) = SessionLeaseScope::parse(message.subject.as_str()) else {
            return;
        };
        if scope.tenant() != self.grants.tenant()
            || !scoped_inbox(reply.as_str(), scope.tenant().as_str(), scope.principal().id().as_str())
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

    async fn issue(&self, lease: &LiveSessionLease, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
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
        CustodyError::Series => Refusal::NotGranted,
        CustodyError::Denied | CustodyError::MandatoryKeyUseDenied => Refusal::KeyUseDenied,
        CustodyError::Invalid => Refusal::IntegrityFailure,
        CustodyError::Registry(
            RegistryError::Missing
            | RegistryError::Tombstone
            | RegistryError::Configuration
            | RegistryError::StreamChanged,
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
