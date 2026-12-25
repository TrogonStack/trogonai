//! Answers the Agent Vault's request to bind an environment secret into a
//! running lease.
//!
//! The vault asks on [`SANDBOX_BIND_SUBJECT`] with a secret reference, the
//! version of the secret to bind, a variable name, a session id and an
//! idempotency key. It never sends a value.
//! The proxy of the lease that owns the session answers: it reads the value
//! through a [`SecretValueSource`], adds a masked binding to the registry it
//! serves from ([`RuntimeBindings`]), and replies with its lease id. The
//! sandbox gets the sentinel ([`RuntimeBindings::environment`]) and the value
//! never leaves the proxy.
//!
//! # Who answers
//!
//! Every lease has its own proxy, and each subscribes to the subject without a
//! queue group, because only the proxy of the session in the request holds the
//! registry to change. A proxy that is not that session stays silent, so the
//! owner's reply is the only one. A request no proxy owns gets no reply and the
//! vault's adapter reads that as the lease being unavailable. A request that
//! cannot be decoded is answered by every proxy with a failure, which is still
//! one answer to the requester.
//!
//! # Failures
//!
//! The reply names one of the vault's failure reasons: `SecretUnavailable`
//! when the source cannot supply the value, and `LeaseUnavailable` for a
//! request the lease cannot take. Neither carries a value, a sentinel or the
//! store's own error text. The value is read into a zeroizing type
//! ([`RealValue`]) and is never logged.

use std::sync::Arc;

use async_trait::async_trait;
use buffa::Message as _;
use bytes::Bytes;
use futures_util::StreamExt as _;
use tokio::task::JoinHandle;
use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_protocol::RealValue;
use trogonai_proto::agent_vault::SandboxBindReplyCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;
use trogonai_proto::agent_vault::types_v1alpha1::VaultUseFailureReason;

use crate::runtime_binding::{RuntimeBindError, RuntimeBindings};

mod store_source;
pub use store_source::CredentialStoreSource;

/// The subject the vault's sandbox binding adapter requests on.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the subject and validation bounds are this protocol module's API"
    )
)]
pub const SANDBOX_BIND_SUBJECT: &str = "agent_vault.processor.sandbox_binding.Bind";

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the subject and validation bounds are this protocol module's API"
    )
)]
const SECRET_REF_MAX_LEN: usize = 256;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the subject and validation bounds are this protocol module's API"
    )
)]
const VARIABLE_NAME_MAX_LEN: usize = 256;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the subject and validation bounds are this protocol module's API"
    )
)]
const SESSION_ID_MAX_LEN: usize = 128;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the subject and validation bounds are this protocol module's API"
    )
)]
const IDEMPOTENCY_KEY_MAX_LEN: usize = 256;

/// Why a [`SecretValueSource`] gave no value. Neither case carries the
/// store's own message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SecretSourceError {
    #[error("the secret has no readable value")]
    NotFound,
    #[error("the secret store is unavailable")]
    Unavailable,
}

/// Reads one exact version of the value a secret reference names. Never log what it returns.
#[async_trait]
pub trait SecretValueSource: Send + Sync {
    async fn resolve(&self, secret_ref: &str, secret_version: u32) -> Result<RealValue, SecretSourceError>;
}

/// The session a proxy answers for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindTarget {
    session_id: String,
    lease_id: LeaseId,
}

impl BindTarget {
    pub fn new(session_id: impl Into<String>, lease_id: LeaseId) -> Self {
        Self {
            session_id: session_id.into(),
            lease_id,
        }
    }
}

/// Answers sandbox bind requests for one lease.
pub struct VaultBindingResponder<S> {
    bindings: Arc<RuntimeBindings>,
    source: S,
    target: BindTarget,
}

impl<S: SecretValueSource + 'static> VaultBindingResponder<S> {
    pub fn new(bindings: Arc<RuntimeBindings>, source: S, target: BindTarget) -> Self {
        Self {
            bindings,
            source,
            target,
        }
    }

    /// Subscribes on [`SANDBOX_BIND_SUBJECT`] and answers each request on its
    /// own task. The subscription is registered with the server before this
    /// returns. Abort the handle to stop.
    pub async fn start(self: Arc<Self>, client: async_nats::Client) -> Result<JoinHandle<()>, async_nats::Error> {
        let mut subscription = client.subscribe(SANDBOX_BIND_SUBJECT).await?;
        client.flush().await?;
        Ok(tokio::spawn(async move {
            while let Some(message) = subscription.next().await {
                let Some(reply_to) = message.reply.clone() else {
                    continue;
                };
                let responder = Arc::clone(&self);
                let client = client.clone();
                tokio::spawn(async move {
                    if let Some(reply) = responder.handle(&message.payload).await
                        && let Err(error) = client.publish(reply_to, Bytes::from(reply)).await
                    {
                        tracing::warn!(%error, "sandbox bind reply was not published");
                    }
                });
            }
        }))
    }

    /// The reply for one request, or `None` when the request is for another
    /// session and this proxy stays silent.
    pub async fn handle(&self, payload: &[u8]) -> Option<Vec<u8>> {
        let Ok(request) = proto::SandboxBindRequest::decode_from_slice(payload) else {
            return Some(failed(
                VaultUseFailureReason::VAULT_USE_FAILURE_REASON_LEASE_UNAVAILABLE,
            ));
        };
        if request.session_id != self.target.session_id {
            return None;
        }
        Some(match self.bind(&request).await {
            Ok(()) => bound(&self.target.lease_id),
            Err(reason) => failed(reason),
        })
    }

    async fn bind(&self, request: &proto::SandboxBindRequest) -> Result<(), VaultUseFailureReason> {
        let lease_unavailable = VaultUseFailureReason::VAULT_USE_FAILURE_REASON_LEASE_UNAVAILABLE;
        if !fits(&request.secret_ref, SECRET_REF_MAX_LEN)
            || !fits(&request.variable_name, VARIABLE_NAME_MAX_LEN)
            || !fits(&request.session_id, SESSION_ID_MAX_LEN)
            || !fits(&request.idempotency_key, IDEMPOTENCY_KEY_MAX_LEN)
            || request.secret_version == 0
        {
            return Err(lease_unavailable);
        }
        let key = request.idempotency_key.as_str();
        let (variable, secret) = (request.variable_name.as_str(), request.secret_ref.as_str());
        let refused = |error: RuntimeBindError| {
            tracing::warn!(variable, %error, "sandbox bind refused");
            lease_unavailable
        };
        if self
            .bindings
            .existing(key, variable, secret)
            .map_err(refused)?
            .is_some()
        {
            return Ok(());
        }
        let value = self
            .source
            .resolve(secret, request.secret_version)
            .await
            .map_err(|error| {
                tracing::warn!(variable, %error, "sandbox bind could not read the secret");
                VaultUseFailureReason::VAULT_USE_FAILURE_REASON_SECRET_UNAVAILABLE
            })?;
        self.bindings.bind(key, variable, secret, value).map_err(refused)?;
        tracing::info!(variable, lease = %self.target.lease_id.as_str(), "secret bound into the running lease");
        Ok(())
    }
}

fn fits(field: &str, max_len: usize) -> bool {
    !field.is_empty() && field.len() <= max_len
}

fn bound(lease_id: &LeaseId) -> Vec<u8> {
    proto::SandboxBindReply {
        outcome: Some(SandboxBindReplyCase::Bound(Box::new(proto::SandboxBound {
            lease_id: lease_id.as_str().to_owned(),
        }))),
    }
    .encode_to_vec()
}

fn failed(reason: VaultUseFailureReason) -> Vec<u8> {
    proto::SandboxBindReply {
        outcome: Some(SandboxBindReplyCase::Failed(Box::new(proto::SandboxBindFailed {
            reason: reason.into(),
        }))),
    }
    .encode_to_vec()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod runtime_environment_tests;
